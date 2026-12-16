use super::super::memory::{self, LocalMemory, Swizzle, psm};
use super::GpuGs;
use super::types::*;
use std::sync::atomic::Ordering;

impl GpuGs {
    /// next draw makes them again, from `mem`, at the current scale and MSAA.
    pub(super) fn drop_targets(&mut self, mem: &LocalMemory) {
        self.flush();
        let all_rts: Vec<RtKey> = self.rts.keys().copied().collect();
        for key in all_rts {
            self.flush_rt_blits(mem, key);
        }
        let dirty: Vec<RtKey> = self.rts.iter().filter(|(_, rt)| rt.gpu_dirty).map(|(&k, _)| k).collect();
        self.gen_clock += 1;
        for key in dirty {
            self.readback_rt_to_mem(mem, key);
            // Textures decoded from these pages are stale now.
            let (g, pages) = (self.gen_clock, self.rts[&key].pages);
            for_each_page(pages, |p| self.page_gen[p] = g);
        }
        self.rts.clear();
        self.depths.clear();
        self.date_reproj_bgs.clear();
        self.present_ring = [None, None, None];
        self.last_rt = None;
        self.last_tex = None;
        self.last_vu1_tex = None;
        self.fast_draw = None;
        self.has_valid_feedback_snap = false;
    }

    /// If an upcoming upload overlaps a dirty GPU RT with a different layout
    /// (format/base/width), read back the RT into `mem` before the upload writes
    /// into `mem` so unaffected pixels are preserved.
    pub fn sync_mismatched_rt_before_upload(
        &mut self,
        mem: &LocalMemory,
        pages: (u32, u32),
        rect: (u32, u32, u32, u32, u32, u32, u32),
    ) {
        let (up_psm, dbp, dbw, _, _, _, _) = rect;
        let dirty: Vec<RtKey> = self
            .rts
            .iter()
            .filter(|&(k, rt)| {
                rt.gpu_dirty
                    && pages_overlap(rt.pages, pages)
                    && !(up_psm == k.psm && dbp == k.fbp * 32 && dbw == k.fbw)
            })
            .map(|(&k, _)| k)
            .collect();
        if !dirty.is_empty() {
            self.flush();
            for key in dirty {
                self.flush_rt_blits(mem, key);
                self.readback_rt_to_mem(mem, key);
            }
        }
    }

    /// Bumps VRAM page generation counters and queues updates for any overlapping
    /// GPU render targets after a host-to-local upload or local-to-local copy into
    /// `mem`.
    ///
    /// Does NOT flush pending draws when only cached textures' VRAM pages are
    /// overwritten: each queued draw holds its own bound `wgpu::BindGroup`, and
    /// `ensure_texture` retires in-flight textures into a recycle pool instead of
    /// mutating them in place.
    pub fn notify_mem_write(
        &mut self,
        mem: &LocalMemory,
        pages: (u32, u32),
        rect: Option<(u32, u32, u32, u32, u32, u32, u32)>,
    ) {
        self.fast_draw = None;
        let overlapping: Vec<RtKey> =
            self.rts.iter().filter(|(_, rt)| pages_overlap(rt.pages, pages)).map(|(&k, _)| k).collect();
        if !overlapping.is_empty()
            && self
                .pending
                .iter()
                .any(|d| overlapping.contains(&d.rt) || matches!(d.tex, TexSource::Rt(rk) if overlapping.contains(&rk)))
        {
            self.flush();
        }
        self.gen_clock += 1;
        let g = self.gen_clock;
        for_each_page(pages, |p| self.page_gen[p] = g);

        // Queue updates for any existing render targets whose pages overlap the upload.
        // Adjacent strips (e.g. title screen's 8x 640x32 background strips) coalesce
        // into a single blit flushed lazily on next draw/sample/display/readback.
        for key in overlapping {
            if let Some((up_psm, dbp, dbw, x0, y0, w, h)) = rect
                && up_psm == key.psm
                && dbp == key.fbp * 32
                && dbw == key.fbw
                && w > 0
                && h > 0
            {
                self.ensure_rt_height(mem, key, y0 + h);
                self.queue_rt_blit(key, x0, y0, w, h);
                let rt_pages = self.rts[&key].pages;
                let g = self.max_page_gen(rt_pages);
                self.rts.get_mut(&key).unwrap().cpu_gen = g;
            } else if let Some(rt) = self.rts.get(&key) {
                let (w, h, rt_pages) = (rt.width, rt.height, rt.pages);
                self.queue_rt_blit(key, 0, 0, w, h);
                let g = self.max_page_gen(rt_pages);
                self.rts.get_mut(&key).unwrap().cpu_gen = g;
            }
        }
    }

    /// Reads back any `gpu_dirty` render targets overlapping `pages` into `mem`.
    pub fn sync_to_mem(&mut self, mem: &LocalMemory, pages: (u32, u32)) -> bool {
        let dirty: Vec<RtKey> =
            self.rts.iter().filter(|(_, rt)| rt.gpu_dirty && pages_overlap(rt.pages, pages)).map(|(&k, _)| k).collect();
        if dirty.is_empty() {
            return false;
        }
        self.flush();
        self.gen_clock += 1;
        for key in dirty {
            self.flush_rt_blits(mem, key);
            self.readback_rt_to_mem(mem, key);
            if let Some(rt_pages) = self.rts.get(&key).map(|rt| rt.pages) {
                let g = self.gen_clock;
                for_each_page(rt_pages, |p| self.page_gen[p] = g);
                if let Some(rt) = self.rts.get_mut(&key) {
                    rt.cpu_gen = g;
                }
            }
        }
        true
    }

    /// Reads back every `gpu_dirty` render target into `mem` (used by `Tab` GS memory view).
    pub fn sync_all_to_mem(&mut self, mem: &LocalMemory) {
        self.sync_to_mem(mem, (0, memory::PAGES));
    }

    pub(super) fn ensure_rt(&mut self, mem: &LocalMemory, key: RtKey, need_h: u32) {
        if !self.rts.contains_key(&key) {
            let width = key.fbw * 64;
            let height = need_h;
            let pages = memory::pages(key.psm, key.fbp * 32, key.fbw, width, height);
            let mut rt = self.create_rt(width, height, pages);
            rt.cpu_gen = self.max_page_gen(pages);
            rt.pending_blits.push([0, 0, width, height]);
            self.rts.insert(key, rt);
            return;
        }
        self.ensure_rt_height(mem, key, need_h);
        // If LocalMemory pages were updated after our last sync (e.g. direct upload), refresh.
        let (pages, cpu_gen, width, height) = {
            let rt = &self.rts[&key];
            (rt.pages, rt.cpu_gen, rt.width, rt.height)
        };
        let cur_gen = self.max_page_gen(pages);
        if cur_gen != cpu_gen {
            self.queue_rt_blit(key, 0, 0, width, height);
            if let Some(rt) = self.rts.get_mut(&key) {
                rt.cpu_gen = cur_gen;
            }
        }
    }

    pub(super) fn ensure_rt_height(&mut self, mem: &LocalMemory, key: RtKey, need_h: u32) {
        let Some(old) = self.rts.get(&key) else { return };
        if old.height >= need_h {
            return;
        }
        self.flush();
        self.flush_rt_blits(mem, key);
        let old = self.rts.remove(&key).unwrap();
        let new_h = need_h;
        let pages = memory::pages(key.psm, key.fbp * 32, key.fbw, old.width, new_h);
        let mut new_rt = self.create_rt(old.width, new_h, pages);
        new_rt.gpu_dirty = old.gpu_dirty;
        new_rt.cpu_gen = self.max_page_gen(pages);
        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_rt_grow") });
        let (old_w, old_h) = (old.width * self.scale, old.height * self.scale);
        if new_rt.msaa_view.is_some() {
            // Multisampled textures cannot be copied in part: draw the old picture in instead.
            self.blit_view(&mut encoder, &old.view, &new_rt, [0.0, 0.0, old_w as f32, old_h as f32]);
        } else {
            encoder.copy_texture_to_texture(
                old.texture.as_image_copy(),
                new_rt.texture.as_image_copy(),
                wgpu::Extent3d { width: old_w, height: old_h, depth_or_array_layers: 1 },
            );
        }
        self.queue.submit([encoder.finish()]);
        new_rt.pending_blits.push([0, old.height, old.width, new_h - old.height]);
        self.rts.insert(key, new_rt);
        self.last_rt = None;
        self.has_valid_feedback_snap = self.rts.values().any(|r| r.feedback_snap.as_ref().is_some_and(|s| s.valid));
    }

    pub(super) fn create_rt(&self, width: u32, height: u32, pages: (u32, u32)) -> RenderTarget {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gs_rt"),
            size: wgpu::Extent3d { width: width * self.scale, height: height * self.scale, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let tex_bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_rt_tex_bg"),
            layout: &self.tex_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
        });
        let msaa_view = (self.msaa > 1).then(|| {
            let msaa = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gs_rt_msaa"),
                size: texture.size(),
                mip_level_count: 1,
                sample_count: self.msaa,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            msaa.create_view(&wgpu::TextureViewDescriptor::default())
        });
        RenderTarget {
            texture,
            view,
            msaa_view,
            tex_bind_group,
            width,
            height,
            pages,
            gpu_dirty: false,
            cpu_gen: 0,
            pending_blits: Vec::new(),
            feedback_snap: None,
        }
    }

    pub(super) fn ensure_depth(&mut self, key: DepthKey, width: u32, height: u32) {
        let needs_new = self.depths.get(&key).is_none_or(|d| d.width < width || d.height < height);
        if !needs_new {
            return;
        }
        self.flush();
        let old = self.depths.remove(&key);
        let new_w = old.as_ref().map_or(width, |d| d.width.max(width));
        let new_h = old.as_ref().map_or(height, |d| d.height.max(height));
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gs_depth"),
            size: wgpu::Extent3d { width: new_w * self.scale, height: new_h * self.scale, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: self.msaa,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        // Multisampled depth cannot be copied in part; it starts over cleared.
        if let Some(old) = old.filter(|_| self.msaa == 1) {
            let mut encoder =
                self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_depth_grow") });
            encoder.copy_texture_to_texture(
                old.texture.as_image_copy(),
                texture.as_image_copy(),
                wgpu::Extent3d {
                    width: old.width * self.scale,
                    height: old.height * self.scale,
                    depth_or_array_layers: 1,
                },
            );
            self.queue.submit([encoder.finish()]);
        }
        self.depths.insert(key, DepthTarget { texture, view, width: new_w, height: new_h });
    }

    /// Returns a reusable full-RT snapshot `(id, bind_group, phys_w, phys_h)` for
    /// self-sampling feedback draws. Consecutive draws whose sampled `sample_rect`
    /// does not overlap any region written since the last snapshot reuse the exact
    /// same snapshot with zero flush and zero copy.
    pub(super) fn acquire_feedback_snapshot(
        &mut self,
        key: RtKey,
        sample_rect: [f32; 4],
    ) -> (u64, wgpu::BindGroup, u32, u32) {
        let s = self.scale;
        let (rt_phys_w, rt_phys_h) = {
            let rt = &self.rts[&key];
            (rt.width * s, rt.height * s)
        };
        let reuse_state = self.rts.get(&key).and_then(|rt| rt.feedback_snap.as_ref()).map(|snap| {
            if !snap.valid {
                0u8 // invalidated
            } else if snap.dirty_rect.is_none_or(|d| !rects_overlap(d, sample_rect)) {
                2u8 // reusable
            } else {
                1u8 // overlapped
            }
        });
        if reuse_state == Some(2) {
            self.stats.feedback_reuses += 1;
            let snap = self.rts[&key].feedback_snap.as_ref().unwrap();
            return (snap.id, snap.bind_group.clone(), rt_phys_w, rt_phys_h);
        }
        if reuse_state == Some(1) {
            self.stats.fb_miss_overlap += 1;
        } else {
            self.stats.fb_miss_invalid += 1;
        }

        // Only flush pending draws if they write to the RT being sampled.
        if self.pending.iter().any(|d| d.rt == key) {
            self.flush();
        }
        let needs_alloc = self.rts[&key].feedback_snap.is_none();
        if needs_alloc {
            let size = wgpu::Extent3d { width: rt_phys_w, height: rt_phys_h, depth_or_array_layers: 1 };
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gs_rt_feedback"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gs_feedback_bg"),
                layout: &self.tex_bgl,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
            });
            self.stats.tex_allocs += 1;
            self.rts.get_mut(&key).unwrap().feedback_snap = Some(FeedbackSnapshot {
                id: NEXT_TEXTURE_ID.fetch_add(1, Ordering::Relaxed),
                texture,
                view,
                bind_group,
                valid: false,
                dirty_rect: None,
            });
        }
        let (id, tex, bg) = {
            let snap = self.rts.get_mut(&key).unwrap().feedback_snap.as_mut().unwrap();
            snap.valid = true;
            snap.dirty_rect = None;
            (snap.id, snap.texture.clone(), snap.bind_group.clone())
        };
        self.has_valid_feedback_snap = true;
        self.pending_copies.push(PendingCopy {
            src_rt: key,
            src_x: 0,
            src_y: 0,
            dst: tex,
            width: rt_phys_w,
            height: rt_phys_h,
        });
        (id, bg, rt_phys_w, rt_phys_h)
    }

    pub(super) fn mark_feedback_dirty(&mut self, rt_key: RtKey, draw_rect: [f32; 4]) {
        if !self.has_valid_feedback_snap {
            return;
        }
        let mut invalidated = false;
        if let Some(rt) = self.rts.get_mut(&rt_key)
            && let Some(snap) = &mut rt.feedback_snap
            && snap.valid
        {
            let merged = match snap.dirty_rect {
                Some(cur) => [
                    cur[0].min(draw_rect[0]),
                    cur[1].min(draw_rect[1]),
                    cur[2].max(draw_rect[2]),
                    cur[3].max(draw_rect[3]),
                ],
                None => draw_rect,
            };
            if merged[0] <= 0.0 && merged[1] <= 0.0 && merged[2] >= rt.width as f32 && merged[3] >= rt.height as f32 {
                snap.valid = false;
                snap.dirty_rect = None;
                invalidated = true;
            } else {
                snap.dirty_rect = Some(merged);
            }
        }
        if invalidated {
            self.has_valid_feedback_snap = self.rts.values().any(|r| r.feedback_snap.as_ref().is_some_and(|s| s.valid));
        }
    }

    /// Queues a CPU->GPU upload rectangle `[x0, y0, w, h]` onto `key`, coalescing
    /// exact-adjacent strips (e.g. title screen's 8× `640×32` background uploads)
    /// without touching any pixels outside the uploaded areas.
    pub(super) fn queue_rt_blit(&mut self, key: RtKey, x0: u32, y0: u32, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        let mut invalidated = false;
        {
            let Some(rt) = self.rts.get_mut(&key) else { return };
            if let Some(snap) = &mut rt.feedback_snap
                && snap.valid
            {
                snap.valid = false;
                snap.dirty_rect = None;
                invalidated = true;
            }
        }
        if invalidated {
            self.has_valid_feedback_snap = self.rts.values().any(|r| r.feedback_snap.as_ref().is_some_and(|s| s.valid));
        }
        let Some(rt) = self.rts.get_mut(&key) else { return };
        let w = w.min(rt.width.saturating_sub(x0));
        let h = h.min(rt.height.saturating_sub(y0));
        if w == 0 || h == 0 {
            return;
        }
        let mut cur = [x0, y0, w, h];
        // Full-RT upload supersedes any prior queued partial rects.
        if cur[0] == 0 && cur[1] == 0 && cur[2] >= rt.width && cur[3] >= rt.height {
            self.stats.rt_strips_coalesced += rt.pending_blits.len() as u32;
            rt.pending_blits.clear();
            rt.pending_blits.push(cur);
            return;
        }
        while let Some(&last) = rt.pending_blits.last() {
            if let Some(merged) = try_exact_merge_rect(last, cur) {
                rt.pending_blits.pop();
                cur = merged;
                self.stats.rt_strips_coalesced += 1;
            } else {
                break;
            }
        }
        rt.pending_blits.push(cur);
    }

    pub(super) fn acquire_blit_staging(&mut self, w: u32, h: u32) -> (wgpu::Texture, wgpu::BindGroup) {
        if let Some(list) = self.blit_staging_pool.get_mut(&(w, h))
            && let Some(item) = list.pop()
        {
            self.blit_staging_count -= 1;
            return item;
        }
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gs_upload_blit"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_upload_blit_bg"),
            layout: &self.blit_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.blit_nearest) },
            ],
        });
        (texture, bg)
    }

    pub(super) fn recycle_blit_staging(&mut self, w: u32, h: u32, item: (wgpu::Texture, wgpu::BindGroup)) {
        if self.blit_staging_count < MAX_BLIT_STAGING_POOL {
            self.blit_staging_pool.entry((w, h)).or_default().push(item);
            self.blit_staging_count += 1;
        }
    }

    /// Executes all queued CPU->GPU upload blits for `key` in a single render pass
    /// and single command buffer submission, reusing pooled staging textures.
    pub(super) fn flush_rt_blits(&mut self, mem: &LocalMemory, key: RtKey) {
        let Some(rt) = self.rts.get_mut(&key) else { return };
        if rt.pending_blits.is_empty() {
            return;
        }
        self.rec_replayable = false;
        let blits = std::mem::take(&mut rt.pending_blits);
        let (rt_w, rt_h) = (rt.width, rt.height);

        // Preserve draw-before-upload order if any queued draw targets or reads this RT.
        if self.pending.iter().any(|d| d.rt == key || matches!(d.tex, TexSource::Rt(rk) if rk == key)) {
            self.flush();
        }

        let full_cover = blits.last().is_some_and(|&[x, y, w, h]| x == 0 && y == 0 && w >= rt_w && h >= rt_h);
        let active_blits: &[[u32; 4]] = if full_cover { &blits[blits.len() - 1..] } else { &blits };

        let sw = Swizzle::new(key.psm, key.fbp * 32, key.fbw);
        let s = self.scale;
        let mut staged: Vec<(u32, u32, wgpu::Texture, wgpu::BindGroup, [f32; 4])> =
            Vec::with_capacity(active_blits.len());
        for &[x0, y0, w, h] in active_blits {
            let w = w.min(rt_w.saturating_sub(x0));
            let h = h.min(rt_h.saturating_sub(y0));
            if w == 0 || h == 0 {
                continue;
            }
            let total = (w * h * 4) as usize;
            self.decode_buf.resize(total, 0);
            let mut dst_i = 0usize;
            for y in y0..y0 + h {
                sw.read_row_range(mem, x0, y, w, |raw| {
                    let rgba = fb_to_rgba(key.psm, raw).to_le_bytes();
                    self.decode_buf[dst_i..dst_i + 4].copy_from_slice(&rgba);
                    dst_i += 4;
                });
            }
            let (tex, bg) = self.acquire_blit_staging(w, h);
            self.queue.write_texture(
                tex.as_image_copy(),
                &self.decode_buf[..total],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            let viewport = [(x0 * s) as f32, (y0 * s) as f32, (w * s) as f32, (h * s) as f32];
            staged.push((w, h, tex, bg, viewport));
        }
        if staged.is_empty() {
            return;
        }

        let load_op = if full_cover { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load };
        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_upload_blit_enc") });
        {
            let rt = &self.rts[&key];
            let pipeline = match (&rt.msaa_view, &self.blit_pipeline_msaa) {
                (Some(_), Some(msaa)) => msaa,
                _ => &self.blit_pipeline,
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gs_blit_pass"),
                color_attachments: &[Some(rt.color_attachment_with(load_op))],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            for (_, _, _, bg, [x, y, w, h]) in &staged {
                pass.set_viewport(*x, *y, *w, *h, 0.0, 1.0);
                pass.set_bind_group(0, bg, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        self.queue.submit([encoder.finish()]);
        self.stats.rt_blits += 1;

        for (w, h, tex, bg, _) in staged {
            self.recycle_blit_staging(w, h, (tex, bg));
        }
    }

    /// Draws `src` into `viewport` of `dst`, without filtering.
    pub(super) fn blit_view(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        src: &wgpu::TextureView,
        dst: &RenderTarget,
        viewport: [f32; 4],
    ) {
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_blit_bg"),
            layout: &self.blit_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(src) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.blit_nearest) },
            ],
        });
        self.blit_view_with(encoder, &bg, dst, viewport);
    }

    pub(super) fn blit_view_with(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        bg: &wgpu::BindGroup,
        dst: &RenderTarget,
        [x, y, w, h]: [f32; 4],
    ) {
        let pipeline = match (&dst.msaa_view, &self.blit_pipeline_msaa) {
            (Some(_), Some(msaa)) => msaa,
            _ => &self.blit_pipeline,
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("gs_blit_pass"),
            color_attachments: &[Some(dst.color_attachment())],
            depth_stencil_attachment: None,
            ..Default::default()
        });
        pass.set_viewport(x, y, w, h, 0.0, 1.0);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bg, &[]);
        pass.draw(0..3, 0..1);
    }

    pub(super) fn readback_rt_to_mem(&mut self, mem: &LocalMemory, key: RtKey) {
        let Some(rt) = self.rts.get(&key) else { return };
        self.rec_replayable = false;
        self.stats.readbacks += 1;
        let (w, h) = (rt.width, rt.height);
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let unpadded_row = w * 4;
        let padded_row = unpadded_row.div_ceil(align) * align;
        let buf_size = u64::from(padded_row) * u64::from(h);
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gs_readback"),
            size: buf_size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_readback_enc") });

        // Downsample to 1× if scaled.
        let copy_tex = if self.scale > 1 {
            let down = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gs_readback_1x"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let down_view = down.create_view(&wgpu::TextureViewDescriptor::default());
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gs_readback_blit_bg"),
                layout: &self.blit_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&rt.view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.blit_linear) },
                ],
            });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("gs_readback_blit"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &down_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    ..Default::default()
                });
                pass.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
                pass.set_pipeline(&self.blit_pipeline);
                pass.set_bind_group(0, &bg, &[]);
                pass.draw(0..3, 0..1);
            }
            Some(down)
        } else {
            None
        };
        let src_tex = copy_tex.as_ref().unwrap_or(&rt.texture);
        encoder.copy_texture_to_buffer(
            src_tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([encoder.finish()]);

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        if rx.recv().ok().and_then(Result::ok).is_some()
            && let Ok(data) = slice.get_mapped_range()
        {
            let sw = Swizzle::new(key.psm, key.fbp * 32, key.fbw);
            let is_16 = psm::bits(key.psm) == 16;
            for y in 0..h {
                let row = &data[(y * padded_row) as usize..(y * padded_row + unpadded_row) as usize];
                for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
                    let rgba = u32::from_le_bytes(*px);
                    let val = if is_16 { rgba_to_rgb16(rgba) } else { rgba };
                    sw.write(mem, x as u32, y, val);
                }
            }
            drop(data);
        }
        staging.unmap();
        if let Some(rt_pages) = self.rts.get(&key).map(|rt| rt.pages) {
            let g = self.max_page_gen(rt_pages);
            if let Some(rt) = self.rts.get_mut(&key) {
                rt.gpu_dirty = false;
                rt.cpu_gen = g;
            }
        }
    }

    pub fn max_page_gen(&self, pages: (u32, u32)) -> u64 {
        let mut best = 0u64;
        for_each_page(pages, |p| best = best.max(self.page_gen[p]));
        best
    }
}

/// Returns `Some(merged)` if two `[x, y, w, h]` rectangles can be merged without
/// covering any pixel outside their exact set union (adjacent strips or containment).
pub(super) fn try_exact_merge_rect(a: [u32; 4], b: [u32; 4]) -> Option<[u32; 4]> {
    let [ax, ay, aw, ah] = a;
    let [bx, by, bw, bh] = b;
    let (ax1, ay1) = (ax + aw, ay + ah);
    let (bx1, by1) = (bx + bw, by + bh);
    // Containment.
    if ax <= bx && ay <= by && ax1 >= bx1 && ay1 >= by1 {
        return Some(a);
    }
    if bx <= ax && by <= ay && bx1 >= ax1 && by1 >= ay1 {
        return Some(b);
    }
    // Same X span, vertically adjacent or overlapping.
    if ax == bx && aw == bw && ay <= by1 && by <= ay1 {
        let y0 = ay.min(by);
        let y1 = ay1.max(by1);
        return Some([ax, y0, aw, y1 - y0]);
    }
    // Same Y span, horizontally adjacent or overlapping.
    if ay == by && ah == bh && ax <= bx1 && bx <= ax1 {
        let x0 = ax.min(bx);
        let x1 = ax1.max(bx1);
        return Some([x0, ay, x1 - x0, ah]);
    }
    None
}

#[inline]
pub(super) fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

pub(super) fn for_each_page((first, count): (u32, u32), mut f: impl FnMut(usize)) {
    let n = count.min(memory::PAGES);
    for i in 0..n {
        f(((first + i) % memory::PAGES) as usize);
    }
}

pub(super) fn pages_overlap((a0, an): (u32, u32), (b0, bn): (u32, u32)) -> bool {
    if an == 0 || bn == 0 {
        return false;
    }
    if an >= memory::PAGES || bn >= memory::PAGES {
        return true;
    }
    let a0 = a0 % memory::PAGES;
    let b0 = b0 % memory::PAGES;
    let d_ab = (b0 + memory::PAGES - a0) % memory::PAGES;
    let d_ba = (a0 + memory::PAGES - b0) % memory::PAGES;
    d_ab < an || d_ba < bn
}

pub(super) fn fb_to_rgba(fpsm: u32, value: u32) -> u32 {
    match psm::bits(fpsm) {
        24 => (value & 0xFF_FFFF) | 0x8000_0000,
        16 => {
            let ch = |shift: u32| ((value >> shift) & 0x1F) << 3;
            ch(0) | ch(5) << 8 | ch(10) << 16 | ((value >> 15) & 1) << 31
        }
        _ => value,
    }
}

pub(super) fn rgba_to_rgb16(c: u32) -> u32 {
    ((c >> 3) & 0x1F) | ((c >> 11) & 0x1F) << 5 | ((c >> 19) & 0x1F) << 10 | ((c >> 31) & 1) << 15
}
