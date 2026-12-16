use super::super::memory::{LocalMemory, Swizzle, psm};
use super::super::texpack::{HdImage, LookupState, TexturePacks};
use super::super::texture::{Clut, Texa};
use super::GpuGs;
use super::targets::for_each_page;
use super::types::*;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

impl GpuGs {
    pub(super) fn apply_loaded_hd_packs(&mut self) {
        let mut upgraded = false;
        for entry in self.tex_cache.values_mut() {
            if entry.hd_pending {
                entry.built_gen = 0;
                entry.validated_clock = 0;
                entry.hd_pending = false;
                upgraded = true;
            }
        }
        if upgraded {
            self.last_tex = None;
            self.last_vu1_tex = None;
            self.fast_draw = None;
        }
    }

    #[cfg(test)]
    pub(super) fn wait_texture_packs(&mut self) {
        if let Some(packs) = &mut self.packs
            && packs.wait_idle()
        {
            self.apply_loaded_hd_packs();
        }
    }

    pub(super) fn acquire_texture(&mut self, width: u32, height: u32, mip_level_count: u32) -> PooledTexture {
        let pool_key = (width, height, mip_level_count);
        if let Some((last_hit, list)) = self.tex_pool.get_mut(&pool_key)
            && let Some(res) = list.pop()
        {
            *last_hit = self.frame_clock;
            self.tex_pool_count -= 1;
            self.stats.tex_pool_hits += 1;
            if list.is_empty() {
                self.tex_pool.remove(&pool_key);
            }
            return res;
        }
        self.stats.tex_allocs += 1;
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let extra =
            if mip_level_count > 1 { wgpu::TextureUsages::STORAGE_BINDING } else { wgpu::TextureUsages::empty() };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gs_cached_tex"),
            size,
            mip_level_count,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | extra,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_cached_tex_bg"),
            layout: &self.tex_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
        });
        let mip_dispatches = if mip_level_count > 1 {
            let views: Vec<wgpu::TextureView> = (0..mip_level_count)
                .map(|level| {
                    texture.create_view(&wgpu::TextureViewDescriptor {
                        base_mip_level: level,
                        mip_level_count: Some(1),
                        ..Default::default()
                    })
                })
                .collect();
            (1..mip_level_count)
                .map(|level| {
                    let dst_w = (width >> level).max(1);
                    let dst_h = (height >> level).max(1);
                    let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("gs_mip_compute_bg"),
                        layout: &self.mip_bgl,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::TextureView(&views[(level - 1) as usize]),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::TextureView(&views[level as usize]),
                            },
                        ],
                    });
                    (bg, dst_w, dst_h)
                })
                .collect()
        } else {
            Vec::new()
        };
        PooledTexture { id: NEXT_TEXTURE_ID.fetch_add(1, Ordering::Relaxed), texture, bind_group, mip_dispatches }
    }

    pub(super) fn recycle_texture(&mut self, res: PooledTexture) {
        let sz = res.texture.size();
        let pool_key = (sz.width, sz.height, res.texture.mip_level_count());
        if self.tex_pool_count >= MAX_TEX_POOL {
            // Make room for sizes used by the new area. Replacing an identical
            // texture in the oldest bucket would leave the pool unchanged.
            let Some((&victim, (_, list))) = self.tex_pool.iter_mut().min_by_key(|(_, (hit, _))| *hit) else {
                return;
            };
            if victim == pool_key {
                return;
            }
            list.pop();
            self.tex_pool_count -= 1;
            if list.is_empty() {
                self.tex_pool.remove(&victim);
            }
        }
        let entry = self.tex_pool.entry(pool_key).or_insert_with(|| (self.frame_clock, Vec::new()));
        entry.0 = self.frame_clock;
        entry.1.push(res);
        self.tex_pool_count += 1;
    }

    pub(super) fn retire_or_recycle(&mut self, prev_last_used: u64, in_flight: bool, res: PooledTexture) {
        if in_flight || (self.record_replay && prev_last_used + 2 > self.frame_clock) {
            self.retired_textures.push((self.frame_clock, res));
        } else {
            self.recycle_texture(res);
        }
    }

    pub(super) fn queue_mip_gen(pending_mips: &mut Vec<PendingMip>, res: &PooledTexture) {
        if res.mip_dispatches.is_empty() {
            return;
        }
        pending_mips.push(PendingMip { _texture: res.texture.clone(), dispatches: res.mip_dispatches.clone() });
    }

    pub(super) fn decode_into_buf(&mut self, mem: &LocalMemory, clut: &Clut, key: &TexCacheKey, csa: u32) {
        let t0 = gs_stats_enabled().then(Instant::now);
        decode_texture(mem, clut, key, csa, &mut self.decode_buf);
        self.stats.tex_decodes += 1;
        if let Some(t0) = t0 {
            self.stats.dec_ns += t0.elapsed().as_nanos() as u64;
        }
    }

    /// Sets up texture dumping and HD replacements; `None` turns both off.
    pub fn set_texture_packs(&mut self, packs: Option<TexturePacks>) {
        self.packs = packs;
        self.drop_texture_cache();
    }

    pub fn custom_textures(&self) -> bool {
        self.packs.as_ref().is_some_and(TexturePacks::replacing)
    }

    /// Turns HD replacements on (rescanning the folder) or off; cached
    /// textures are decoded again on their next use.
    pub fn set_custom_textures(&mut self, on: bool) {
        if let Some(packs) = &mut self.packs
            && packs.replacing() != on
        {
            packs.set_replace(on);
            self.drop_texture_cache();
        }
    }

    pub(super) fn drop_texture_cache(&mut self) {
        self.flush();
        self.tex_cache.clear();
        self.last_tex = None;
        self.last_vu1_tex = None;
        self.fast_draw = None;
    }

    /// The bind group for a VRAM texture, its HD scale `[sx, sy]`, and whether mipmaps are ready.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn bind_texture(
        &mut self,
        mem: &LocalMemory,
        clut: &Clut,
        key: TexCacheKey,
        csa_blocks: u32,
        pages: (u32, u32),
        need_mips: bool,
        hd_auto_mips: bool,
    ) -> (u64, wgpu::BindGroup, [i32; 2], bool) {
        if let Some((lk, lg, lm, lid, lbg, lhd)) = &self.last_tex
            && *lk == key
            && *lg == self.gen_clock
            && (!need_mips || *lm)
            && (!(hd_auto_mips && (lhd[0] > 1 || lhd[1] > 1)) || *lm)
        {
            return (*lid, lbg.clone(), *lhd, *lm);
        }
        let (id, bg, hd, has_mips) =
            self.ensure_texture(mem, clut, key, csa_blocks * 16, pages, need_mips, hd_auto_mips);
        self.last_tex = Some((key, self.gen_clock, has_mips, id, bg.clone(), hd));
        (id, bg, hd, has_mips)
    }

    /// Decodes `key` into `decode_buf`, dumps it, and returns its HD
    /// replacement (non-blocking) plus whether a background decode is pending.
    pub(super) fn prepare_texels(
        &mut self,
        mem: &LocalMemory,
        clut: &Clut,
        key: &TexCacheKey,
        csa: u32,
    ) -> (Option<Arc<HdImage>>, bool) {
        self.decode_into_buf(mem, clut, key, csa);
        let Some(packs) = self.packs.as_mut() else {
            return (None, false);
        };
        match packs.process_nonblocking(key.decode_w, key.decode_h, &self.decode_buf) {
            LookupState::Ready(img) => (Some(img), false),
            LookupState::Pending => (None, true),
            LookupState::None => (None, false),
        }
    }

    /// Uploads what [`Self::prepare_texels`] produced to mip 0 of `texture`.
    pub(super) fn write_texels(&self, texture: &wgpu::Texture, key: &TexCacheKey, hd: Option<&HdImage>) {
        let (data, w, h) = match hd {
            Some(img) => (&img.rgba[..], img.width, img.height),
            None => (&self.decode_buf[..], key.decode_w, key.decode_h),
        };
        self.queue.write_texture(
            texture.as_image_copy(),
            data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn ensure_texture(
        &mut self,
        mem: &LocalMemory,
        clut: &Clut,
        key: TexCacheKey,
        csa: u32,
        pages: (u32, u32),
        need_mips: bool,
        hd_auto_mips: bool,
    ) -> (u64, wgpu::BindGroup, [i32; 2], bool) {
        if let Some(entry) = self.tex_cache.get_mut(&key) {
            let valid = if entry.validated_clock == self.gen_clock {
                true
            } else {
                let mut cur_gen = 0u64;
                for_each_page(pages, |p| cur_gen = cur_gen.max(self.page_gen[p]));
                if entry.built_gen == cur_gen {
                    entry.validated_clock = self.gen_clock;
                    true
                } else {
                    false
                }
            };
            if valid {
                let want_mips = need_mips || (hd_auto_mips && (entry.hd[0] > 1 || entry.hd[1] > 1));
                let full_mips = entry.res.texture.size().max_mips(wgpu::TextureDimension::D2);
                let settling = entry.res.texture.mip_level_count() == 1 && entry.volatile(self.frame_clock);
                if !want_mips || entry.mips_valid || full_mips <= 1 || settling {
                    entry.last_used = self.frame_clock;
                    entry.in_flight_flush = self.flush_serial;
                    return (entry.res.id, entry.res.bind_group.clone(), entry.hd, entry.mips_valid);
                }
                if entry.res.texture.mip_level_count() > 1 {
                    Self::queue_mip_gen(&mut self.pending_mips, &entry.res);
                    entry.mips_valid = true;
                    entry.last_used = self.frame_clock;
                    entry.in_flight_flush = self.flush_serial;
                    return (entry.res.id, entry.res.bind_group.clone(), entry.hd, true);
                }
            }
        }

        let cur_gen = self.max_page_gen(pages);
        if let Some(mut entry) = self.tex_cache.remove(&key) {
            let prev_last_used = entry.last_used;
            entry.last_used = self.frame_clock;
            if entry.built_gen == cur_gen {
                // Upgrade from 1-mip to mipmapped texture lazily when first drawn with AF or HD mips.
                let old_in_flight = entry.in_flight_flush == self.flush_serial;
                let (hd, hd_pending) = self.prepare_texels(mem, clut, &key, csa);
                let (w, h) = texel_size(&key, hd.as_deref());
                let new_res = self.acquire_texture(w, h, full_mip_count(w, h));
                self.write_texels(&new_res.texture, &key, hd.as_deref());
                Self::queue_mip_gen(&mut self.pending_mips, &new_res);
                let old_res = std::mem::replace(&mut entry.res, new_res);
                self.retire_or_recycle(prev_last_used, old_in_flight, old_res);
                entry.hd = hd_scale(&key, hd.as_deref());
                entry.hd_pending = hd_pending;
                entry.mips_valid = true;
                entry.validated_clock = self.gen_clock;
                entry.in_flight_flush = self.flush_serial;
                let out = (entry.res.id, entry.res.bind_group.clone(), entry.hd, true);
                self.tex_cache.insert(key, entry);
                return out;
            }

            // Stale entry: if an earlier un-flushed draw (or a recently recorded replay frame)
            // still binds `entry.res`, swap in a pooled texture instead of overwriting in place.
            let volatile = entry.volatile(self.frame_clock);
            entry.last_rebuild = Some(self.frame_clock);
            let (hd, hd_pending) = self.prepare_texels(mem, clut, &key, csa);
            let (w, h) = texel_size(&key, hd.as_deref());
            let is_hd = hd.is_some();
            let effective_need_mips = need_mips || (hd_auto_mips && is_hd);
            let wants_mips = effective_need_mips || (self.anisotropy > 1 && entry.res.texture.mip_level_count() > 1);
            let want_mips = if wants_mips && !volatile { full_mip_count(w, h) } else { 1 };
            let in_flight = entry.in_flight_flush == self.flush_serial;
            let in_use = in_flight || (self.record_replay && prev_last_used + 2 > self.frame_clock);
            let size = entry.res.texture.size();
            let need_swap =
                in_use || entry.res.texture.mip_level_count() != want_mips || (size.width, size.height) != (w, h);
            if need_swap {
                let new_res = self.acquire_texture(w, h, want_mips);
                let old_res = std::mem::replace(&mut entry.res, new_res);
                self.retire_or_recycle(prev_last_used, in_flight, old_res);
            }

            self.write_texels(&entry.res.texture, &key, hd.as_deref());
            entry.hd = hd_scale(&key, hd.as_deref());
            entry.hd_pending = hd_pending;
            entry.built_gen = cur_gen;
            entry.validated_clock = self.gen_clock;
            entry.in_flight_flush = self.flush_serial;
            if effective_need_mips && entry.res.texture.mip_level_count() > 1 {
                Self::queue_mip_gen(&mut self.pending_mips, &entry.res);
                entry.mips_valid = true;
            } else {
                entry.mips_valid = false;
            }
            let out = (entry.res.id, entry.res.bind_group.clone(), entry.hd, entry.mips_valid);
            self.tex_cache.insert(key, entry);
            return out;
        }

        // Evict stale non-in-flight entries without flushing when cache grows large.
        if self.tex_cache.len() >= MAX_TEX_CACHE {
            let cutoff = self.frame_clock.saturating_sub(120);
            let serial = self.flush_serial;
            let stale: Vec<TexCacheKey> = self
                .tex_cache
                .iter()
                .filter(|(_, e)| e.in_flight_flush != serial && e.last_used < cutoff)
                .map(|(&k, _)| k)
                .collect();
            for k in stale {
                if let Some(e) = self.tex_cache.remove(&k) {
                    self.retire_or_recycle(e.last_used, false, e.res);
                }
            }
            if self.tex_cache.len() >= MAX_TEX_CACHE {
                let evict: Vec<TexCacheKey> =
                    self.tex_cache.iter().filter(|(_, e)| e.in_flight_flush != serial).map(|(&k, _)| k).collect();
                for k in evict {
                    if let Some(e) = self.tex_cache.remove(&k) {
                        self.retire_or_recycle(e.last_used, false, e.res);
                    }
                }
            }
            if self.tex_cache.len() >= MAX_TEX_CACHE {
                self.flush();
                let all: Vec<CachedTexture> = self.tex_cache.drain().map(|(_, e)| e).collect();
                for e in all {
                    self.retire_or_recycle(e.last_used, false, e.res);
                }
            }
            self.last_tex = None;
            self.last_vu1_tex = None;
        }

        let (hd, hd_pending) = self.prepare_texels(mem, clut, &key, csa);
        let (w, h) = texel_size(&key, hd.as_deref());
        let is_hd = hd.is_some();
        let effective_need_mips = need_mips || (hd_auto_mips && is_hd);
        let full_mips = full_mip_count(w, h);
        let mip_level_count = if effective_need_mips { full_mips } else { 1 };
        let res = self.acquire_texture(w, h, mip_level_count);
        self.write_texels(&res.texture, &key, hd.as_deref());
        let mips_valid = if effective_need_mips && mip_level_count > 1 {
            Self::queue_mip_gen(&mut self.pending_mips, &res);
            true
        } else {
            false
        };
        let hd = hd_scale(&key, hd.as_deref());
        let out = (res.id, res.bind_group.clone(), hd, mips_valid);
        self.tex_cache.insert(
            key,
            CachedTexture {
                res,
                built_gen: cur_gen,
                validated_clock: self.gen_clock,
                last_used: self.frame_clock,
                in_flight_flush: self.flush_serial,
                mips_valid,
                last_rebuild: None,
                hd,
                hd_pending,
            },
        );
        out
    }
}

pub(super) fn texel_size(key: &TexCacheKey, hd: Option<&HdImage>) -> (u32, u32) {
    hd.map_or((key.decode_w, key.decode_h), |img| (img.width, img.height))
}

pub(super) fn hd_scale(key: &TexCacheKey, hd: Option<&HdImage>) -> [i32; 2] {
    hd.and_then(|img| img.scale_for(key.decode_w, key.decode_h)).map_or([1, 1], |(sx, sy)| [sx as i32, sy as i32])
}

pub(super) fn full_mip_count(w: u32, h: u32) -> u32 {
    wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 }.max_mips(wgpu::TextureDimension::D2)
}

pub(super) fn decode_texture(mem: &LocalMemory, clut: &Clut, key: &TexCacheKey, csa: u32, out: &mut Vec<u8>) {
    let sw = Swizzle::new(key.psm, key.tbp, key.tbw);
    let texa = Texa::new(key.texa);
    let is_indexed = key.psm & 7 >= 3;
    let bits = psm::bits(key.psm);
    let total = (key.decode_w * key.decode_h * 4) as usize;
    out.resize(total, 0);
    let dst = out.as_chunks_mut::<4>().0;
    let mut i = 0usize;
    if is_indexed {
        if key.cpsm == psm::CT32 {
            for y in 0..key.decode_h {
                sw.read_row(mem, y, key.decode_w, |v| {
                    dst[i] = clut.colour32((csa + v) as usize).to_le_bytes();
                    i += 1;
                });
            }
        } else {
            for y in 0..key.decode_h {
                sw.read_row(mem, y, key.decode_w, |v| {
                    dst[i] = texa.rgb16(u32::from(clut.half16((csa + v) as usize))).to_le_bytes();
                    i += 1;
                });
            }
        }
    } else {
        match bits {
            24 => {
                for y in 0..key.decode_h {
                    sw.read_row(mem, y, key.decode_w, |v| {
                        dst[i] = texa.rgb24(v).to_le_bytes();
                        i += 1;
                    });
                }
            }
            16 => {
                for y in 0..key.decode_h {
                    sw.read_row(mem, y, key.decode_w, |v| {
                        dst[i] = texa.rgb16(v).to_le_bytes();
                        i += 1;
                    });
                }
            }
            _ => {
                for y in 0..key.decode_h {
                    sw.read_row(mem, y, key.decode_w, |v| {
                        dst[i] = v.to_le_bytes();
                        i += 1;
                    });
                }
            }
        }
    }
}
