use super::super::draw::Vertex;
use super::super::memory::{self, LocalMemory, psm};
use super::super::reg;
use super::super::texture::Clut;
use super::GpuGs;
use super::pipeline::{classify_blend, create_gs_pipeline, make_reproj_bg, make_uniform_bg, sampler_index};
use super::targets::pages_overlap;
use super::types::*;
use std::time::Instant;

impl GpuGs {
    fn uniform_offset(&mut self, params: DrawParams) -> u32 {
        if self.last_draw_params.as_ref() == Some(&params)
            && let Some(last) = self.pending.last()
        {
            return last.uniform_offset;
        }
        let offset = self.uniforms.len();
        self.uniforms.extend_from_slice(bytemuck::bytes_of(&params));
        self.uniforms.resize(offset + UNIFORM_STRIDE, 0);
        self.last_draw_params = Some(params);
        offset as u32
    }

    pub fn push_packed_strip(
        &mut self,
        attributes: u64,
        chunks: &[[u128; 3]],
        queue: &mut [Vertex; 3],
        queued: &mut usize,
        uv_u: f32,
        uv_v: f32,
    ) -> usize {
        let Some(fc) = &self.fast_draw else {
            return 0;
        };
        if fc.attributes != attributes || fc.q_dependent || self.pending.is_empty() {
            return 0;
        }
        let max_chunks = MAX_BATCH_VERTICES.saturating_sub(self.vertices.len()) / 3;
        let n = chunks.len().min(max_chunks);
        if n == 0 {
            return 0;
        }

        let (ox, oy) = fc.offset;
        let textured = fc.textured;
        let uv_mode = fc.uv_mode;
        let gouraud = fc.gouraud;
        let tex_w_f = fc.tex_w_f;
        let tex_h_f = fc.tex_h_f;
        let max_z = fc.max_z;
        let track_dirty = self.has_valid_feedback_snap && fc.writes_color;
        let fc_rt = fc.rt_key;
        let fc_scissor = fc.scissor;
        let prov = if self.provenance != 0 { self.provenance as f32 } else { fc.fallback_prov };
        let start_v = self.vertices.len();

        let from_vertex = |vert: &Vertex| -> GpuVertex {
            let x = (vert.x - ox) as f32 * (1.0 / 16.0);
            let y = (vert.y - oy) as f32 * (1.0 / 16.0);
            let z = (vert.z as f32).min(max_z);
            let tex = if !textured {
                [0.0, 0.0, 1.0]
            } else if uv_mode {
                [vert.u, vert.v, 1.0]
            } else {
                [vert.s * tex_w_f, vert.t * tex_h_f, vert.q]
            };
            GpuVertex { pos: [x, y, z, prov], color: unpack_rgba(vert.rgba), tex, fog: f32::from(vert.fog) }
        };

        let mut qlen = *queued;
        let mut g0 = if qlen >= 1 {
            from_vertex(&queue[0])
        } else {
            GpuVertex { pos: [0.0; 4], color: [0.0; 4], tex: [0.0; 3], fog: 0.0 }
        };
        let mut g1 = if qlen >= 2 {
            from_vertex(&queue[1])
        } else {
            GpuVertex { pos: [0.0; 4], color: [0.0; 4], tex: [0.0; 3], fog: 0.0 }
        };

        self.vertices.reserve(n * 3);
        for chunk in &chunks[..n] {
            let q_st = chunk[0];
            let q_rgba = chunk[1];
            let q_xyzf = chunk[2];
            let w0 = q_xyzf as u32;
            let w1 = (q_xyzf >> 32) as u32;
            let w2 = (q_xyzf >> 64) as u32;
            let w3 = (q_xyzf >> 96) as u32;
            let no_kick = w3 & (1 << 15) != 0;
            let x = ((w0 & 0xFFFF) as i32 - ox) as f32 * (1.0 / 16.0);
            let y = ((w1 & 0xFFFF) as i32 - oy) as f32 * (1.0 / 16.0);
            let z = (((w2 >> 4) & 0xFF_FFFF) as f32).min(max_z);
            let fog = ((w3 >> 4) & 0xFF) as f32;
            let color = [
                ((q_rgba as u32) & 0xFF) as f32,
                (((q_rgba >> 32) as u32) & 0xFF) as f32,
                (((q_rgba >> 64) as u32) & 0xFF) as f32,
                (((q_rgba >> 96) as u32) & 0xFF) as f32,
            ];
            let tex = if !textured {
                [0.0, 0.0, 1.0]
            } else if uv_mode {
                [uv_u, uv_v, 1.0]
            } else {
                let s = f32::from_bits(q_st as u32);
                let t = f32::from_bits((q_st >> 32) as u32);
                let q = f32::from_bits((q_st >> 64) as u32);
                [s * tex_w_f, t * tex_h_f, q]
            };
            let cur = GpuVertex { pos: [x, y, z, prov], color, tex, fog };
            if qlen == 2 {
                if !no_kick {
                    if gouraud {
                        self.vertices.push(g0);
                        self.vertices.push(g1);
                        self.vertices.push(cur);
                    } else {
                        self.vertices.push(GpuVertex { color, ..g0 });
                        self.vertices.push(GpuVertex { color, ..g1 });
                        self.vertices.push(cur);
                    }
                }
                g0 = g1;
                g1 = cur;
            } else if qlen == 0 {
                g0 = cur;
                qlen = 1;
            } else {
                g1 = cur;
                qlen = 2;
            }
        }
        self.pending.last_mut().unwrap().vertex_end = self.vertices.len() as u32;
        self.stats.strip_verts += (self.vertices.len() - start_v) as u64;
        if track_dirty && self.vertices.len() > start_v {
            let draw_rect = prim_screen_rect(&self.vertices[start_v..], fc_scissor);
            self.mark_feedback_dirty(fc_rt, draw_rect);
        }

        // Reconstruct the trailing 1-2 `Vertex` queue slots so any non-fast-path continuation matches exactly.
        let decode_vertex = |chunk: &[u128; 3]| -> Vertex {
            let q_st = chunk[0];
            let q_rgba = chunk[1];
            let q_xyzf = chunk[2];
            let rgba = ((q_rgba as u32) & 0xFF)
                | (((q_rgba >> 32) as u32) & 0xFF) << 8
                | (((q_rgba >> 64) as u32) & 0xFF) << 16
                | (((q_rgba >> 96) as u32) & 0xFF) << 24;
            let w0 = q_xyzf as u32;
            let w1 = (q_xyzf >> 32) as u32;
            let w2 = (q_xyzf >> 64) as u32;
            let w3 = (q_xyzf >> 96) as u32;
            Vertex {
                x: (w0 & 0xFFFF) as i32,
                y: (w1 & 0xFFFF) as i32,
                z: (w2 >> 4) & 0xFF_FFFF,
                rgba,
                q: f32::from_bits((q_st >> 64) as u32),
                s: f32::from_bits(q_st as u32),
                t: f32::from_bits((q_st >> 32) as u32),
                u: uv_u,
                v: uv_v,
                fog: ((w3 >> 4) & 0xFF) as u8,
            }
        };
        if n >= 2 {
            queue[0] = decode_vertex(&chunks[n - 2]);
            queue[1] = decode_vertex(&chunks[n - 1]);
            *queued = 2;
        } else {
            // n == 1
            let v = decode_vertex(&chunks[0]);
            match *queued {
                0 => {
                    queue[0] = v;
                    *queued = 1;
                }
                1 => {
                    queue[1] = v;
                    *queued = 2;
                }
                _ => {
                    queue[0] = queue[1];
                    queue[1] = v;
                    *queued = 2;
                }
            }
        }
        n
    }

    /// Queues one GS primitive for GPU rasterisation.
    #[allow(clippy::too_many_arguments)]
    pub fn push_primitive(
        &mut self,
        regs: &[u64],
        mem: &LocalMemory,
        clut: &Clut,
        attributes: u64,
        kind: u64,
        v: [Vertex; 3],
        q_last: f32,
    ) {
        if let Some(fc) = &self.fast_draw
            && fc.attributes == attributes
            && !fc.q_dependent
            && !self.pending.is_empty()
            && self.vertices.len() + 6 <= MAX_BATCH_VERTICES
            && !(kind == 6
                && fc.check_sprite_min
                && sprite_is_minified(&v, fc.uv_mode, fc.tex_w_f, fc.tex_h_f, self.scale) != fc.hw_sample_active)
        {
            if matches!(kind, 3..=5) {
                let track_dirty = self.has_valid_feedback_snap && fc.writes_color;
                let (fc_rt, fc_scissor) = (fc.rt_key, fc.scissor);
                let prov = if self.provenance != 0 { self.provenance as f32 } else { fc.fallback_prov };
                let flat = v[2].rgba;
                let make_v = |vert: &Vertex| -> GpuVertex {
                    let x = (vert.x - fc.offset.0) as f32 * (1.0 / 16.0);
                    let y = (vert.y - fc.offset.1) as f32 * (1.0 / 16.0);
                    let z = (vert.z as f32).min(fc.max_z);
                    let tex = if !fc.textured {
                        [0.0, 0.0, 1.0]
                    } else if fc.uv_mode {
                        [vert.u, vert.v, 1.0]
                    } else {
                        [vert.s * fc.tex_w_f, vert.t * fc.tex_h_f, vert.q]
                    };
                    GpuVertex {
                        pos: [x, y, z, prov],
                        color: unpack_rgba(if fc.gouraud { vert.rgba } else { flat }),
                        tex,
                        fog: f32::from(vert.fog),
                    }
                };
                let gv = [make_v(&v[0]), make_v(&v[1]), make_v(&v[2])];
                self.vertices.extend_from_slice(&gv);
                self.pending.last_mut().unwrap().vertex_end = self.vertices.len() as u32;
                if track_dirty {
                    self.mark_feedback_dirty(fc_rt, prim_screen_rect(&gv, fc_scissor));
                }
                return;
            }
            let track_dirty = self.has_valid_feedback_snap && fc.writes_color;
            let (fc_rt, fc_scissor) = (fc.rt_key, fc.scissor);
            let prov = if self.provenance != 0 { self.provenance as f32 } else { fc.fallback_prov };
            let mut prim_verts = [GpuVertex { pos: [0.0; 4], color: [0.0; 4], tex: [0.0; 3], fog: 0.0 }; 6];
            let vcount = build_vertices(
                &mut prim_verts,
                kind,
                &v,
                fc.offset,
                fc.textured,
                fc.uv_mode,
                fc.gouraud,
                fc.tex_w_f,
                fc.tex_h_f,
                fc.max_z,
                prov,
            );
            if vcount > 0 {
                self.vertices.extend_from_slice(&prim_verts[..vcount]);
                self.pending.last_mut().unwrap().vertex_end = self.vertices.len() as u32;
                if track_dirty {
                    self.mark_feedback_dirty(fc_rt, prim_screen_rect(&prim_verts[..vcount], fc_scissor));
                }
            }
            return;
        }
        // Any slow-path draw may push a new `PendingDraw` (or split passes), so the
        // previous `fast_draw` cache no longer corresponds to `self.pending.last()`.
        self.last_vu1_tex = None;
        self.fast_draw = None;
        let context = ((attributes >> 9) & 1) as u8;
        let r = |base: u8| regs[usize::from(base + context)];
        let (frame, zbuf, test, alpha) = (r(reg::FRAME_1), r(reg::ZBUF_1), r(reg::TEST_1), r(reg::ALPHA_1));
        let fbp = frame as u32 & 0x1FF;
        let fbw = ((frame >> 16) as u32 & 0x3F).max(1);
        let fpsm = (frame >> 24) as u32 & 0x3F;
        let fbmsk = (frame >> 32) as u32;

        let offset = r(reg::XYOFFSET_1);
        let (ox, oy) = (offset as i32 & 0xFFFF, (offset >> 32) as i32 & 0xFFFF);
        let scissor_reg = r(reg::SCISSOR_1);
        let field = |val: u64, shift: u32| (val >> shift) as i32 & 0x7FF;
        let scissor = [field(scissor_reg, 0), field(scissor_reg, 16), field(scissor_reg, 32), field(scissor_reg, 48)];
        if scissor[0] > scissor[1] || scissor[2] > scissor[3] {
            return;
        }

        let rt_key = RtKey { fbp, fbw, psm: fpsm };
        let need_h = (scissor[3] as u32 + 1).max(1);
        let rt_fast = self.last_rt.is_some_and(|(k, h, gc)| k == rt_key && need_h <= h && gc == self.gen_clock);
        if !rt_fast {
            self.last_vu1_tex = None;
            self.ensure_rt(mem, rt_key, need_h);
            let h = self.rts[&rt_key].height;
            self.last_rt = Some((rt_key, h, self.gen_clock));
        }
        // Flush any deferred/coalesced CPU->GPU uploads targeting this RT before drawing into it.
        if self.rts.get(&rt_key).is_some_and(|rt| !rt.pending_blits.is_empty()) {
            self.flush_rt_blits(mem, rt_key);
        }
        let (rt_w, rt_h) = {
            let rt = &self.rts[&rt_key];
            (rt.width, rt.height)
        };

        // Physical scissor rectangle, clamped to render target dimensions (early exit before texture decode).
        let (phys_w, phys_h) = (rt_w * self.scale, rt_h * self.scale);
        let sx0 = (scissor[0].max(0) as u32 * self.scale).min(phys_w);
        let sy0 = (scissor[2].max(0) as u32 * self.scale).min(phys_h);
        let sx1 = ((scissor[1] + 1).max(0) as u32 * self.scale).min(phys_w);
        let sy1 = ((scissor[3] + 1).max(0) as u32 * self.scale).min(phys_h);
        if sx0 >= sx1 || sy0 >= sy1 {
            return;
        }
        let scissor_rect = [sx0, sy0, sx1 - sx0, sy1 - sy0];

        let ztest = if test & (1 << 16) != 0 { ((test >> 17) as u8) & 3 } else { 1 };
        let zwrite = zbuf & (1 << 32) == 0;
        let zpsm = 0x30 | ((zbuf >> 24) as u32 & 0xF);
        let zbits = psm::bits(zpsm);
        let max_z = match zbits {
            32 => u32::MAX as f32,
            24 => 0xFF_FFFFu32 as f32,
            _ => 0xFFFFu32 as f32,
        };
        let dk = DepthKey { zbp: zbuf as u32 & 0x1FF, fbw };
        let depth_key = if ztest != 1 || zwrite {
            self.ensure_depth(dk, rt_w, rt_h);
            Some(dk)
        } else if let Some(prev_dk) = self.pending.last().filter(|d| d.rt == rt_key).and_then(|d| d.depth)
            && self.depths.get(&prev_dk).is_some_and(|d| d.width >= rt_w && d.height >= rt_h)
        {
            // Keep the active depth attachment bound with Always/no-write so we do not split
            // the render pass and force an extra MSAA resolve + reload.
            Some(prev_dk)
        } else if self.depths.get(&dk).is_some_and(|d| d.width >= rt_w && d.height >= rt_h) {
            Some(dk)
        } else {
            None
        };

        let textured = attributes & (1 << 4) != 0;
        let uv_mode = attributes & (1 << 8) != 0;
        let gouraud = attributes & (1 << 3) != 0;
        let fog_en = attributes & (1 << 5) != 0;
        let blend_en = attributes & (1 << 6) != 0;
        let fba = r(reg::FBA_1) & 1 != 0;
        let pabe = regs[usize::from(reg::PABE)] & 1 != 0;
        let colclamp = regs[usize::from(reg::COLCLAMP)] & 1 != 0;
        let date_test = (test & (1 << 14) != 0).then_some(test & (1 << 15) != 0);

        let (tex0, tw, th, tw_f, th_f) = if textured {
            let tex0 = r(reg::TEX0_1);
            let (tw_log, th_log) = ((tex0 >> 26) as u32 & 0xF, (tex0 >> 30) as u32 & 0xF);
            let (tw, th) = (1i32 << tw_log.min(10), 1i32 << th_log.min(10));
            (tex0, tw, th, tw as f32, th as f32)
        } else {
            (0, 1, 1, 1.0, 1.0)
        };

        let fallback_prov = if ztest != 1 && kind != 6 { 1.0 } else { 0.0 };
        let vert_prov = if self.provenance != 0 { self.provenance as f32 } else { fallback_prov };

        // Build triangle-list vertices early so zero-area / degenerate primitives never decode textures.
        let mut prim_verts = [GpuVertex { pos: [0.0; 4], color: [0.0; 4], tex: [0.0; 3], fog: 0.0 }; 6];
        let vcount = build_vertices(
            &mut prim_verts,
            kind,
            &v,
            (ox, oy),
            textured,
            uv_mode,
            gouraud,
            tw_f,
            th_f,
            max_z,
            vert_prov,
        );
        if vcount == 0 {
            return;
        }

        let mut flags_bits = 0u32;
        if textured && !uv_mode {
            flags_bits |= FLAG_STQ;
        }
        if fog_en {
            flags_bits |= FLAG_FOG;
        }
        if fba {
            flags_bits |= FLAG_FBA;
        }
        if colclamp {
            flags_bits |= FLAG_COLCLAMP;
        }
        let date_rt = if let Some(datm) = date_test {
            flags_bits |= FLAG_DATE;
            if datm {
                flags_bits |= FLAG_DATM;
            }
            let draw_rect = prim_screen_rect(&prim_verts[..vcount], scissor);
            self.acquire_feedback_snapshot(rt_key, draw_rect);
            Some(rt_key)
        } else {
            None
        };

        // Flush before binding textures if the upcoming primitive (up to 4 passes for PABE+AFAIL)
        // would overflow the vertex buffer, so `in_flight_flush` is stamped for the actual batch.
        if self.vertices.len() + vcount * 4 > MAX_BATCH_VERTICES {
            self.flush();
        }

        let mut q_dependent = false;
        let mut is_feedback = false;
        let mut check_sprite_min = false;
        let mut hw_sample_active = false;
        let mut bound_tex_key: Option<TexCacheKey> = None;
        let (tex_source, tex_w_f, tex_h_f, wrap_u, wrap_v, tex_dim, tex_off, tex_scale) = if textured {
            let (tex1, clamp, texa) = (r(reg::TEX1_1), r(reg::CLAMP_1), regs[usize::from(reg::TEXA)]);
            let mag = tex1 & (1 << 5) != 0;
            let min_f = matches!((tex1 >> 6) & 7, 1 | 3 | 5);
            let bilinear = if mag == min_f {
                mag
            } else {
                q_dependent = tex1 & 1 == 0;
                let k = f32::from(((tex1 >> 32) as i16) << 4 >> 4) / 16.0;
                let lod =
                    if tex1 & 1 != 0 { k } else { (1.0 / q_last.abs()).log2() * (1 << ((tex1 >> 19) & 3)) as f32 + k };
                if lod > 0.0 { min_f } else { mag }
            };
            flags_bits |= FLAG_TEXTURED;
            if bilinear {
                flags_bits |= FLAG_BILINEAR;
            }
            if tex0 & (1 << 34) != 0 {
                flags_bits |= FLAG_TCC;
            }
            let tfx = ((tex0 >> 35) as u32) & 3;
            flags_bits |= tfx << FLAG_TFX_SHIFT;

            let wrap_axis = |mode: u64, min: u64, max: u64, size: i32| -> [i32; 4] {
                [mode as i32 & 3, size, min as i32 & 0x3FF, max as i32 & 0x3FF]
            };
            let mut wu = wrap_axis(clamp, clamp >> 4, clamp >> 14, tw);
            let mut wv = wrap_axis(clamp >> 2, clamp >> 24, clamp >> 34, th);

            let tbp = tex0 as u32 & 0x3FFF;
            let tbw = ((tex0 >> 14) as u32 & 0x3F).max(1);
            let tpsm = (tex0 >> 20) as u32 & 0x3F;
            let decode_w = match wu[0] {
                2 => (wu[3] + 1).max(tw),
                3 => ((wu[2] | wu[3]) + 1).max(tw),
                _ => tw,
            }
            .min(1024) as u32;
            let decode_h = match wv[0] {
                2 => (wv[3] + 1).max(th),
                3 => ((wv[2] | wv[3]) + 1).max(th),
                _ => th,
            }
            .min(1024) as u32;
            let tex_pages = memory::pages(tpsm, tbp, tbw, decode_w, decode_h);

            // Check if the texture samples a dirty GPU render target (full RT or page-aligned sub-region).
            let matching_rt = self.find_matching_rt(tbp, tbw, tpsm, decode_w, decode_h);

            if let Some((src_rt_key, x_off, y_off)) = matching_rt {
                if self.rts.get(&src_rt_key).is_some_and(|rt| !rt.pending_blits.is_empty()) {
                    self.flush_rt_blits(mem, src_rt_key);
                }
                let s = self.scale;
                let si = s as i32;
                if src_rt_key == rt_key {
                    is_feedback = true;
                    let sample_rect = feedback_sample_rect(
                        &prim_verts[..vcount],
                        x_off as f32,
                        y_off as f32,
                        tw_f,
                        th_f,
                        decode_w as f32,
                        decode_h as f32,
                        wu,
                        wv,
                        bilinear,
                    );
                    let (_id, _bg, rt_phys_w, rt_phys_h) = self.acquire_feedback_snapshot(src_rt_key, sample_rect);
                    wu = [wu[0], wu[1] * si, wu[2] * si, wu[3] * si];
                    wv = [wv[0], wv[1] * si, wv[2] * si, wv[3] * si];
                    (
                        TexSource::Feedback(src_rt_key),
                        tw_f,
                        th_f,
                        wu,
                        wv,
                        [rt_phys_w as i32, rt_phys_h as i32, 0, 0],
                        [(x_off * s) as i32, (y_off * s) as i32, 0, 0],
                        s as f32,
                    )
                } else {
                    // Only flush pending draws if they write to the RT being sampled.
                    if self.pending.iter().any(|d| d.rt == src_rt_key) {
                        self.flush();
                    }
                    wu = [wu[0], wu[1] * si, wu[2] * si, wu[3] * si];
                    wv = [wv[0], wv[1] * si, wv[2] * si, wv[3] * si];
                    let src_rt = &self.rts[&src_rt_key];
                    let (rt_phys_w, rt_phys_h) = ((src_rt.width * s) as i32, (src_rt.height * s) as i32);
                    (
                        TexSource::Rt(src_rt_key),
                        tw_f,
                        th_f,
                        wu,
                        wv,
                        [rt_phys_w, rt_phys_h, 0, 0],
                        [(x_off * s) as i32, (y_off * s) as i32, 0, 0],
                        s as f32,
                    )
                }
            } else {
                // If another dirty RT overlaps these pages in a different format, sync it to mem first.
                if self.rts.values().any(|rt| rt.gpu_dirty && pages_overlap(rt.pages, tex_pages)) {
                    self.sync_to_mem(mem, tex_pages);
                }
                let is_indexed = tpsm & 7 >= 3;
                let is_8bit = tpsm & 7 == 3;
                let cpsm = if is_indexed { (tex0 >> 51) as u32 & 0xF } else { 0 };
                let csa_blocks = if is_indexed { (tex0 >> 56) as u32 & 0x1F } else { 0 };
                let clut_hash = if is_indexed { clut.content_hash(cpsm, csa_blocks, is_8bit) } else { 0 };
                let texa_key = if is_indexed && cpsm == psm::CT32 || tpsm == psm::CT32 { 0 } else { texa };
                let cache_key =
                    TexCacheKey { tbp, tbw, psm: tpsm, decode_w, decode_h, clut_hash, cpsm, texa: texa_key };

                // REGION_CLAMP/REGION_REPEAT have no sampler equivalent; they stay exact.
                // Non-minified 2D sprites (menus, glyphs, HUD) only ever touch mip 0, so
                // skip mipmap allocation/generation and keep exact PS2 sampling for them.
                let sprite_ok = kind != 6 || sprite_is_minified(&v, uv_mode, tw_f, th_f, self.scale);
                let can_hw_filter = bilinear && wu[0] < 2 && wv[0] < 2;
                let eligible_hw = self.anisotropy > 1 && can_hw_filter;
                let hd_auto_mips = can_hw_filter && sprite_ok;
                check_sprite_min = eligible_hw || hd_auto_mips;
                let want_hw_sample = eligible_hw && sprite_ok;

                let (tex_id, tex_bg, hd, has_mips) =
                    self.bind_texture(mem, clut, cache_key, csa_blocks, tex_pages, want_hw_sample, hd_auto_mips);
                bound_tex_key = Some(cache_key);
                let use_hw_sample = want_hw_sample || (hd_auto_mips && (hd[0] > 1 || hd[1] > 1) && has_mips);
                hw_sample_active = use_hw_sample;
                if use_hw_sample {
                    flags_bits |= FLAG_HW_SAMPLE;
                }
                (
                    TexSource::Bound(tex_id, tex_bg),
                    tw_f,
                    th_f,
                    wu,
                    wv,
                    [decode_w as i32 * hd[0], decode_h as i32 * hd[1], hd[0], hd[1]],
                    [0, 0, 0, 0],
                    1.0,
                )
            }
        } else {
            (TexSource::Dummy, 1.0, 1.0, [0; 4], [0; 4], [1, 1, 0, 0], [0, 0, 0, 0], 1.0)
        };

        let ba = resolve_blend_and_alpha_test(blend_en, alpha, test);
        let (blend_kind, premul_mode, fix_val, blend_const) =
            (ba.blend_kind, ba.premul_mode, ba.fix_val, ba.blend_const);
        let (alpha_always_pass, alpha_always_fail, aref, afail) =
            (ba.alpha_always_pass, ba.alpha_always_fail, ba.aref, ba.afail);
        flags_bits |= ba.flags_bits;

        let fog_rgb = regs[usize::from(reg::FOGCOL)] as u32 & 0xFF_FFFF;
        let color_mask = color_mask_from_fbmsk(fbmsk, fpsm);

        let params = DrawParams {
            viewport: [rt_w as f32, rt_h as f32, max_z, tex_scale],
            flags: [flags_bits, aref, fix_val, fog_rgb],
            wrap_u,
            wrap_v,
            tex_dim: [tex_dim[0], tex_dim[1], self.scale as i32, i32::from(self.msaa > 1)],
            tex_off: [tex_off[0], tex_off[1], ox, oy],
            tex_hd: [tex_dim[2].max(1), tex_dim[3].max(1), 0, 0],
        };

        // Emit one pass (splitting for PABE or FBA+PREMUL_ALPHA_SCALE when needed).
        let emit_raw =
            |this: &mut Self, p_key: PipelineKey, p_params: DrawParams, tex: TexSource, verts: &[GpuVertex]| {
                if this.vertices.len() + verts.len() > MAX_BATCH_VERTICES {
                    this.flush();
                    if let Some(tk) = bound_tex_key
                        && let Some(entry) = this.tex_cache.get_mut(&tk)
                    {
                        entry.in_flight_flush = this.flush_serial;
                    }
                }
                // Merge with the last pending draw if all state matches.
                let can_merge = this.last_draw_params.as_ref() == Some(&p_params)
                    && this.pending.last().is_some_and(|last| {
                        last.rt == rt_key
                            && last.depth == depth_key
                            && last.pipeline == p_key
                            && last.scissor == scissor_rect
                            && last.blend_const.to_bits() == blend_const.to_bits()
                            && last.date_rt == date_rt
                            && tex_source_eq(&last.tex, &tex)
                    });
                let v_start = this.vertices.len() as u32;
                this.vertices.extend_from_slice(verts);
                let v_end = this.vertices.len() as u32;
                if can_merge {
                    this.pending.last_mut().unwrap().vertex_end = v_end;
                } else {
                    let u_off = this.uniform_offset(p_params);
                    this.pending.push(PendingDraw {
                        rt: rt_key,
                        depth: depth_key,
                        pipeline: p_key,
                        scissor: scissor_rect,
                        blend_const,
                        tex,
                        date_rt,
                        uniform_offset: u_off,
                        vertex_start: v_start,
                        vertex_end: v_end,
                        instances: 1,
                        sampler_idx: sampler_index(&p_params) as u8,
                    });
                }
            };

        let alpha_bit = wgpu::ColorWrites::ALPHA.bits();
        let emit_with_fba =
            |this: &mut Self, p_key: PipelineKey, p_params: DrawParams, tex: TexSource, verts: &[GpuVertex]| {
                let pm = (p_params.flags[0] >> FLAG_PREMUL_SHIFT) & 7;
                if fba && pm == PREMUL_ALPHA_SCALE && (p_key.color_mask & alpha_bit) != 0 {
                    emit_raw(
                        this,
                        PipelineKey { color_mask: p_key.color_mask & !alpha_bit, ..p_key },
                        p_params,
                        tex.clone(),
                        verts,
                    );
                    let mut a_params = p_params;
                    a_params.flags[0] &= !(7 << FLAG_PREMUL_SHIFT);
                    let a_ztest = if p_key.ztest == 3 && p_key.zwrite { 2 } else { p_key.ztest };
                    emit_raw(
                        this,
                        PipelineKey {
                            ztest: a_ztest,
                            zwrite: false,
                            blend: BlendKind::Replace,
                            color_mask: alpha_bit,
                            ..p_key
                        },
                        a_params,
                        tex,
                        verts,
                    );
                } else {
                    emit_raw(this, p_key, p_params, tex, verts);
                }
            };

        let emit = |this: &mut Self, p_key: PipelineKey, p_params: DrawParams, tex: TexSource, verts: &[GpuVertex]| {
            if pabe && blend_en && p_key.blend != BlendKind::Replace {
                let mut unblended_params = p_params;
                unblended_params.flags[0] = (unblended_params.flags[0] & !(7 << FLAG_PREMUL_SHIFT)) | FLAG_PABE_PASS;
                emit_raw(
                    this,
                    PipelineKey { blend: BlendKind::Replace, ..p_key },
                    unblended_params,
                    tex.clone(),
                    verts,
                );
                let mut blended_params = p_params;
                blended_params.flags[0] |= FLAG_PABE_BLEND;
                emit_with_fba(this, p_key, blended_params, tex, verts);
            } else {
                emit_with_fba(this, p_key, p_params, tex, verts);
            }
        };

        let writes_color = match (alpha_always_fail, afail) {
            (true, 0 | 2) => false,
            _ => color_mask != 0,
        };
        let p1 =
            PipelineKey { ztest, zwrite, has_depth: depth_key.is_some(), blend: blend_kind, color_mask, vu1: false };
        if alpha_always_fail {
            let verts = &prim_verts[..vcount];
            match afail {
                0 => {}
                1 => emit(self, PipelineKey { zwrite: false, ..p1 }, params, tex_source, verts),
                2 if zwrite => emit(self, PipelineKey { color_mask: 0, ..p1 }, params, tex_source, verts),
                2 => {}
                _ => emit(
                    self,
                    PipelineKey { zwrite: false, color_mask: color_mask & !wgpu::ColorWrites::ALPHA.bits(), ..p1 },
                    params,
                    tex_source,
                    verts,
                ),
            }
        } else if !alpha_always_pass && afail != 0 {
            let verts = &prim_verts[..vcount];
            match afail {
                1 if zwrite => {
                    emit(self, p1, params, tex_source.clone(), verts);
                    let mut p2_params = params;
                    p2_params.flags[0] |= FLAG_ALPHA_INVERT;
                    let p2 = PipelineKey { zwrite: false, ..p1 };
                    emit(self, p2, p2_params, tex_source, verts);
                }
                1 => {
                    let mut no_atst = params;
                    no_atst.flags[0] &= !FLAG_ALPHA_TEST;
                    emit(self, p1, no_atst, tex_source, verts);
                }
                2 => {
                    emit(self, p1, params, tex_source.clone(), verts);
                    if zwrite {
                        let mut p2_params = params;
                        p2_params.flags[0] |= FLAG_ALPHA_INVERT;
                        let p2 = PipelineKey { color_mask: 0, ..p1 };
                        emit(self, p2, p2_params, tex_source, verts);
                    }
                }
                _ => {
                    emit(self, p1, params, tex_source.clone(), verts);
                    let mut p2_params = params;
                    p2_params.flags[0] |= FLAG_ALPHA_INVERT;
                    let p2 =
                        PipelineKey { zwrite: false, color_mask: color_mask & !wgpu::ColorWrites::ALPHA.bits(), ..p1 };
                    emit(self, p2, p2_params, tex_source, verts);
                }
            }
        } else {
            let can_cache = !is_feedback
                && date_rt.is_none()
                && !(pabe && blend_en && blend_kind != BlendKind::Replace)
                && !(fba && premul_mode == PREMUL_ALPHA_SCALE && (color_mask & alpha_bit) != 0);
            emit(self, p1, params, tex_source, &prim_verts[..vcount]);
            if can_cache {
                self.fast_draw = Some(FastDrawCache {
                    attributes,
                    offset: (ox, oy),
                    textured,
                    uv_mode,
                    gouraud,
                    tex_w_f,
                    tex_h_f,
                    max_z,
                    q_dependent,
                    check_sprite_min,
                    hw_sample_active,
                    rt_key,
                    scissor,
                    writes_color,
                    fallback_prov,
                });
            }
        }

        if let Some(rt) = self.rts.get_mut(&rt_key) {
            rt.gpu_dirty = true;
        }
        if writes_color && self.has_valid_feedback_snap {
            let draw_rect = prim_screen_rect(&prim_verts[..vcount], scissor);
            self.mark_feedback_dirty(rt_key, draw_rect);
        }
    }

    fn append_vu1(&mut self, desc: &Vu1BatchDesc<'_>, prim: u64, ztest: u8, tw_f: f32, th_f: f32) -> u32 {
        let kind = prim & 7;
        let gouraud = prim & 8 != 0;
        let textured = prim & 16 != 0;
        let raw_base = self.vu1_raw_verts.len() as u32;
        self.vu1_raw_verts.extend(desc.raw_verts.iter().copied().map(crate::vu::gpu_quad));
        let batch_idx = self.vu1_batches.len() as u32;
        let prov = if self.provenance != 0 {
            self.provenance
        } else if ztest != 1 {
            1
        } else {
            0
        };
        let meta_y = (desc.variant as u32)
            | ((kind as u32) << 2)
            | (u32::from(desc.fan_flag) << 5)
            | (u32::from(gouraud) << 6)
            | (u32::from(textured) << 7);
        self.vu1_batches.push(Vu1BatchUniform {
            c_mat: desc.c_mat,
            n_mat: desc.n_mat,
            light_col: desc.light_col,
            ambient: desc.ambient,
            point_pos: desc.point_pos,
            point_col: desc.point_col,
            fog_tex: [desc.fog_zw[0], desc.fog_zw[1], tw_f, th_f],
            meta: [raw_base, meta_y, prov, desc.n_verts],
        });

        batch_idx
    }

    /// Queues a raw VU1 geometry batch (`CODE_000`/`CODE_200`/`CODE_400`) for native
    /// GPU vertex transformation, lighting, fog, and culling in `vs_vu1`.
    /// Returns `false` if this batch requires CPU fallback (e.g. self-sampling RT feedback).
    pub fn draw_vu1_batch(
        &mut self,
        mem: &LocalMemory,
        clut: &Clut,
        regs: &[u64],
        prim: u64,
        desc: Vu1BatchDesc<'_>,
    ) -> bool {
        let kind = prim & 7;
        let num_tris = match kind {
            3 => desc.n_verts / 3,
            4 | 5 => desc.n_verts.saturating_sub(2),
            _ => return false,
        };
        if num_tris == 0 {
            return true;
        }
        let attributes = prim & !7;
        let uv_mode = attributes & (1 << 8) != 0;
        if uv_mode {
            return false;
        }
        // A GS state write invalidates reusable_prim. Uploads change
        // gen_clock, and flushes and ordinary draws clear last_vu1_tex.
        // On a hit only per-instance data (including provenance) changes.
        if let Some(tex) = &mut self.last_vu1_tex
            && tex.reusable_prim.take() == Some(prim)
            && tex.gen_clock == self.gen_clock
            && self.vu1_batches.len() < MAX_VU1_BATCHES
            && self.vu1_raw_verts.len() + desc.raw_verts.len() <= MAX_VU1_RAW_VERTS
            && let Some(last) = self.pending.last_mut()
            && last.pipeline.vu1
            && last.vertex_start + u32::from(last.instances) == self.vu1_batches.len() as u32
            && last.vertex_end.next_power_of_two() == (num_tris * 3).next_power_of_two()
        {
            tex.reusable_prim = Some(prim);
            let ztest = last.pipeline.ztest;
            let [_, _, tw, th] = self.vu1_batches.last().unwrap().fog_tex;
            last.instances += 1;
            last.vertex_end = last.vertex_end.max(num_tris * 3);
            self.append_vu1(&desc, prim, ztest, tw, th);
            self.stats.verts += u64::from(num_tris * 3);
            if kind == 4 {
                self.stats.strip_verts += u64::from(num_tris * 3);
            }
            return true;
        }

        let ctxt = ((attributes >> 9) & 1) as usize;
        let r = |base: u8| regs[usize::from(base) + ctxt];

        let frame = r(reg::FRAME_1);
        let zbuf = r(reg::ZBUF_1);
        let test = r(reg::TEST_1);
        if test & (1 << 14) != 0 {
            // Destination alpha test (DATE) needs screen-space dirty-rect tracking: fall back to CPU VU1.
            return false;
        }
        let alpha = r(reg::ALPHA_1);
        let xyoffset = r(reg::XYOFFSET_1);
        let scissor_reg = r(reg::SCISSOR_1);

        let fbp = frame as u32 & 0x1FF;
        let fbw = ((frame >> 16) as u32 & 0x3F).max(1);
        let fpsm = (frame >> 24) as u32 & 0x3F;
        let fbmsk = (frame >> 32) as u32;
        if psm::bits(fpsm) == 0 {
            return false;
        }
        let scissor = [
            scissor_reg as i32 & 0x7FF,
            (scissor_reg >> 16) as i32 & 0x7FF,
            (scissor_reg >> 32) as i32 & 0x7FF,
            (scissor_reg >> 48) as i32 & 0x7FF,
        ];
        if scissor[0] > scissor[1] || scissor[2] > scissor[3] {
            return true;
        }
        let ox = xyoffset as i32 & 0xFFFF;
        let oy = (xyoffset >> 32) as i32 & 0xFFFF;

        let rt_key = RtKey { fbp, fbw, psm: fpsm };
        let need_h = (scissor[3].max(0) as u32 + 1).max(1);
        let rt_fast = self.last_rt.is_some_and(|(k, h, gc)| k == rt_key && need_h <= h && gc == self.gen_clock);
        if !rt_fast {
            self.last_vu1_tex = None;
            self.ensure_rt(mem, rt_key, need_h);
            let h = self.rts[&rt_key].height;
            self.last_rt = Some((rt_key, h, self.gen_clock));
        }
        if self.rts.get(&rt_key).is_some_and(|rt| !rt.pending_blits.is_empty()) {
            self.flush_rt_blits(mem, rt_key);
        }
        let (rt_w, rt_h) = {
            let rt = &self.rts[&rt_key];
            (rt.width, rt.height)
        };

        let (phys_w, phys_h) = (rt_w * self.scale, rt_h * self.scale);
        let sx0 = (scissor[0].max(0) as u32 * self.scale).min(phys_w);
        let sy0 = (scissor[2].max(0) as u32 * self.scale).min(phys_h);
        let sx1 = ((scissor[1] + 1).max(0) as u32 * self.scale).min(phys_w);
        let sy1 = ((scissor[3] + 1).max(0) as u32 * self.scale).min(phys_h);
        if sx0 >= sx1 || sy0 >= sy1 {
            return true;
        }
        let scissor_rect = [sx0, sy0, sx1 - sx0, sy1 - sy0];

        let ztest = if test & (1 << 16) != 0 { ((test >> 17) as u8) & 3 } else { 1 };
        let zwrite = zbuf & (1 << 32) == 0;
        let zpsm = 0x30 | ((zbuf >> 24) as u32 & 0xF);
        let zbits = psm::bits(zpsm);
        let max_z = match zbits {
            32 => u32::MAX as f32,
            24 => 0xFF_FFFFu32 as f32,
            _ => 0xFFFFu32 as f32,
        };
        let dk = DepthKey { zbp: zbuf as u32 & 0x1FF, fbw };
        let depth_key = if ztest != 1 || zwrite {
            self.ensure_depth(dk, rt_w, rt_h);
            Some(dk)
        } else if let Some(prev_dk) = self.pending.last().filter(|d| d.rt == rt_key).and_then(|d| d.depth)
            && self.depths.get(&prev_dk).is_some_and(|d| d.width >= rt_w && d.height >= rt_h)
        {
            Some(prev_dk)
        } else if self.depths.get(&dk).is_some_and(|d| d.width >= rt_w && d.height >= rt_h) {
            Some(dk)
        } else {
            None
        };

        let textured = attributes & (1 << 4) != 0;
        let fog_en = attributes & (1 << 5) != 0;
        let blend_en = attributes & (1 << 6) != 0;
        let fba = r(reg::FBA_1) & 1 != 0;
        let pabe = regs[usize::from(reg::PABE)] & 1 != 0;
        let colclamp = regs[usize::from(reg::COLCLAMP)] & 1 != 0;

        // Flush before binding textures if the VU1 batch buffers would overflow, so
        // `in_flight_flush` is stamped for the batch that actually contains this draw.
        if self.vu1_batches.len() >= MAX_VU1_BATCHES
            || self.vu1_raw_verts.len() + desc.raw_verts.len() > MAX_VU1_RAW_VERTS
        {
            self.flush();
        }

        let (tex0, tw, th, tw_f, th_f) = if textured {
            let tex0 = r(reg::TEX0_1);
            let (tw_log, th_log) = ((tex0 >> 26) as u32 & 0xF, (tex0 >> 30) as u32 & 0xF);
            let (tw, th) = (1i32 << tw_log.min(10), 1i32 << th_log.min(10));
            (tex0, tw, th, tw as f32, th as f32)
        } else {
            (0, 1, 1, 1.0, 1.0)
        };

        let mut flags_bits = 0u32;
        if textured {
            flags_bits |= FLAG_STQ;
        }
        if fog_en {
            flags_bits |= FLAG_FOG;
        }
        if fba {
            flags_bits |= FLAG_FBA;
        }
        if colclamp {
            flags_bits |= FLAG_COLCLAMP;
        }

        let (tex_source, wrap_u, wrap_v, tex_dim, tex_off, tex_scale) = if textured {
            let (tex1, clamp, texa) = (r(reg::TEX1_1), r(reg::CLAMP_1), regs[usize::from(reg::TEXA)]);
            let tpsm = (tex0 >> 20) as u32 & 0x3F;
            let is_indexed = tpsm & 7 >= 3;
            let is_8bit = tpsm & 7 == 3;
            let cpsm = if is_indexed { (tex0 >> 51) as u32 & 0xF } else { 0 };
            let csa_blocks = if is_indexed { (tex0 >> 56) as u32 & 0x1F } else { 0 };
            let clut_hash = if is_indexed { clut.content_hash(cpsm, csa_blocks, is_8bit) } else { 0 };
            if let Some(c) = &self.last_vu1_tex
                && c.tex0 == tex0
                && c.tex1 == tex1
                && c.clamp == clamp
                && c.texa == texa
                && c.clut_hash == clut_hash
                && c.gen_clock == self.gen_clock
            {
                flags_bits |= c.flags_bits;
                (c.tex_source.clone(), c.wrap_u, c.wrap_v, c.tex_dim, [0, 0, 0, 0], 1.0)
            } else {
                self.last_vu1_tex = None;
                let mag = tex1 & (1 << 5) != 0;
                let min_f = matches!((tex1 >> 6) & 7, 1 | 3 | 5);
                let bilinear = if mag == min_f {
                    mag
                } else {
                    let k = f32::from(((tex1 >> 32) as i16) << 4 >> 4) / 16.0;
                    let lod = if tex1 & 1 != 0 {
                        k
                    } else {
                        (1.0 / desc.q_last.abs().max(1e-20)).log2() * (1 << ((tex1 >> 19) & 3)) as f32 + k
                    };
                    if lod > 0.0 { min_f } else { mag }
                };
                let mut tex_flags = FLAG_TEXTURED;
                if bilinear {
                    tex_flags |= FLAG_BILINEAR;
                }
                if tex0 & (1 << 34) != 0 {
                    tex_flags |= FLAG_TCC;
                }
                let tfx = ((tex0 >> 35) as u32) & 3;
                tex_flags |= tfx << FLAG_TFX_SHIFT;

                let wrap_axis = |mode: u64, min: u64, max: u64, size: i32| -> [i32; 4] {
                    [mode as i32 & 3, size, min as i32 & 0x3FF, max as i32 & 0x3FF]
                };
                let mut wu = wrap_axis(clamp, clamp >> 4, clamp >> 14, tw);
                let mut wv = wrap_axis(clamp >> 2, clamp >> 24, clamp >> 34, th);

                let tbp = tex0 as u32 & 0x3FFF;
                let tbw = ((tex0 >> 14) as u32 & 0x3F).max(1);
                let decode_w = match wu[0] {
                    2 => (wu[3] + 1).max(tw),
                    3 => ((wu[2] | wu[3]) + 1).max(tw),
                    _ => tw,
                }
                .min(1024) as u32;
                let decode_h = match wv[0] {
                    2 => (wv[3] + 1).max(th),
                    3 => ((wv[2] | wv[3]) + 1).max(th),
                    _ => th,
                }
                .min(1024) as u32;
                let tex_pages = memory::pages(tpsm, tbp, tbw, decode_w, decode_h);

                let matching_rt = self.find_matching_rt(tbp, tbw, tpsm, decode_w, decode_h);

                if let Some((src_rt_key, x_off, y_off)) = matching_rt {
                    if src_rt_key == rt_key {
                        // Self-sampling feedback requires screen-space dirty-rect tracking: fall back to CPU VU1.
                        return false;
                    }
                    if self.rts.get(&src_rt_key).is_some_and(|rt| !rt.pending_blits.is_empty()) {
                        self.flush_rt_blits(mem, src_rt_key);
                    }
                    if self.pending.iter().any(|d| d.rt == src_rt_key) {
                        self.flush();
                    }
                    flags_bits |= tex_flags;
                    let s = self.scale;
                    let si = s as i32;
                    wu = [wu[0], wu[1] * si, wu[2] * si, wu[3] * si];
                    wv = [wv[0], wv[1] * si, wv[2] * si, wv[3] * si];
                    let src_rt = &self.rts[&src_rt_key];
                    let (rt_phys_w, rt_phys_h) = ((src_rt.width * s) as i32, (src_rt.height * s) as i32);
                    (
                        TexSource::Rt(src_rt_key),
                        wu,
                        wv,
                        [rt_phys_w, rt_phys_h, 0, 0],
                        [(x_off * s) as i32, (y_off * s) as i32, 0, 0],
                        s as f32,
                    )
                } else {
                    if self.rts.values().any(|rt| rt.gpu_dirty && pages_overlap(rt.pages, tex_pages)) {
                        self.sync_to_mem(mem, tex_pages);
                    }
                    let texa_key = if is_indexed && cpsm == psm::CT32 || tpsm == psm::CT32 { 0 } else { texa };
                    let cache_key =
                        TexCacheKey { tbp, tbw, psm: tpsm, decode_w, decode_h, clut_hash, cpsm, texa: texa_key };

                    let can_hw_filter = bilinear && wu[0] < 2 && wv[0] < 2;
                    let want_hw_sample = self.anisotropy > 1 && can_hw_filter;
                    let (tex_id, tex_bg, hd, has_mips) =
                        self.bind_texture(mem, clut, cache_key, csa_blocks, tex_pages, want_hw_sample, can_hw_filter);
                    if want_hw_sample || (can_hw_filter && (hd[0] > 1 || hd[1] > 1) && has_mips) {
                        tex_flags |= FLAG_HW_SAMPLE;
                    }
                    flags_bits |= tex_flags;
                    let dim = [decode_w as i32 * hd[0], decode_h as i32 * hd[1], hd[0], hd[1]];
                    let src = TexSource::Bound(tex_id, tex_bg);
                    if mag == min_f {
                        self.last_vu1_tex = Some(LastVu1Tex {
                            reusable_prim: None,
                            tex0,
                            tex1,
                            clamp,
                            texa,
                            clut_hash,
                            gen_clock: self.gen_clock,
                            flags_bits: tex_flags,
                            tex_source: src.clone(),
                            wrap_u: wu,
                            wrap_v: wv,
                            tex_dim: dim,
                        });
                    }
                    (src, wu, wv, dim, [0, 0, 0, 0], 1.0)
                }
            }
        } else {
            (TexSource::Dummy, [0; 4], [0; 4], [1, 1, 0, 0], [0, 0, 0, 0], 1.0)
        };

        let ba = resolve_blend_and_alpha_test(blend_en, alpha, test);
        let (blend_kind, _premul_mode, fix_val, blend_const) =
            (ba.blend_kind, ba.premul_mode, ba.fix_val, ba.blend_const);
        let (alpha_always_pass, alpha_always_fail, aref, afail) =
            (ba.alpha_always_pass, ba.alpha_always_fail, ba.aref, ba.afail);
        flags_bits |= ba.flags_bits;

        let fog_rgb = regs[usize::from(reg::FOGCOL)] as u32 & 0xFF_FFFF;
        let color_mask = color_mask_from_fbmsk(fbmsk, fpsm);
        let params = DrawParams {
            viewport: [rt_w as f32, rt_h as f32, max_z, tex_scale],
            flags: [flags_bits, aref, fix_val, fog_rgb],
            wrap_u,
            wrap_v,
            tex_dim: [tex_dim[0], tex_dim[1], self.scale as i32, i32::from(self.msaa > 1)],
            tex_off: [tex_off[0], tex_off[1], ox, oy],
            tex_hd: [tex_dim[2].max(1), tex_dim[3].max(1), 0, 0],
        };

        let batch_idx = self.append_vu1(&desc, prim, ztest, tw_f, th_f);
        let vert_count = num_tris * 3;
        let emit_vu1_raw = |this: &mut Self, p_key: PipelineKey, p_params: DrawParams, tex: TexSource| {
            let u_off = this.uniform_offset(p_params);
            // Instance IDs address consecutive batch uniforms. Never cross
            // a split pass, a state change or a gap in the batch array.
            if let Some(last) = this.pending.last_mut()
                && last.pipeline == p_key
                && last.vertex_start + u32::from(last.instances) == batch_idx
                && last.vertex_end.next_power_of_two() == vert_count.next_power_of_two()
                && last.uniform_offset == u_off
                && last.rt == rt_key
                && last.depth == depth_key
                && last.scissor == scissor_rect
                && last.blend_const.to_bits() == blend_const.to_bits()
                && tex_source_eq(&last.tex, &tex)
            {
                // Bound padding to less than 2x even over a long run.
                last.vertex_end = last.vertex_end.max(vert_count);
                last.instances += 1;
                return;
            }
            this.pending.push(PendingDraw {
                rt: rt_key,
                depth: depth_key,
                pipeline: p_key,
                scissor: scissor_rect,
                blend_const,
                tex,
                date_rt: None,
                uniform_offset: u_off,
                vertex_start: batch_idx,
                vertex_end: vert_count,
                instances: 1,
                sampler_idx: sampler_index(&p_params) as u8,
            });
        };
        let alpha_bit = wgpu::ColorWrites::ALPHA.bits();
        let emit_vu1_fba = |this: &mut Self, p_key: PipelineKey, p_params: DrawParams, tex: TexSource| {
            let pm = (p_params.flags[0] >> FLAG_PREMUL_SHIFT) & 7;
            if fba && pm == PREMUL_ALPHA_SCALE && (p_key.color_mask & alpha_bit) != 0 {
                emit_vu1_raw(
                    this,
                    PipelineKey { color_mask: p_key.color_mask & !alpha_bit, ..p_key },
                    p_params,
                    tex.clone(),
                );
                let mut a_params = p_params;
                a_params.flags[0] &= !(7 << FLAG_PREMUL_SHIFT);
                let a_ztest = if p_key.ztest == 3 && p_key.zwrite { 2 } else { p_key.ztest };
                emit_vu1_raw(
                    this,
                    PipelineKey {
                        ztest: a_ztest,
                        zwrite: false,
                        blend: BlendKind::Replace,
                        color_mask: alpha_bit,
                        ..p_key
                    },
                    a_params,
                    tex,
                );
            } else {
                emit_vu1_raw(this, p_key, p_params, tex);
            }
        };
        let emit_vu1 = |this: &mut Self, p_key: PipelineKey, p_params: DrawParams, tex: TexSource| {
            if pabe && blend_en && p_key.blend != BlendKind::Replace {
                let mut unblended_params = p_params;
                unblended_params.flags[0] = (unblended_params.flags[0] & !(7 << FLAG_PREMUL_SHIFT)) | FLAG_PABE_PASS;
                emit_vu1_raw(this, PipelineKey { blend: BlendKind::Replace, ..p_key }, unblended_params, tex.clone());
                let mut blended_params = p_params;
                blended_params.flags[0] |= FLAG_PABE_BLEND;
                emit_vu1_fba(this, p_key, blended_params, tex);
            } else {
                emit_vu1_fba(this, p_key, p_params, tex);
            }
        };

        let writes_color = match (alpha_always_fail, afail) {
            (true, 0 | 2) => false,
            _ => color_mask != 0,
        };
        let p1 =
            PipelineKey { ztest, zwrite, has_depth: depth_key.is_some(), blend: blend_kind, color_mask, vu1: true };
        if alpha_always_fail {
            match afail {
                0 => {}
                1 => emit_vu1(self, PipelineKey { zwrite: false, ..p1 }, params, tex_source),
                2 if zwrite => emit_vu1(self, PipelineKey { color_mask: 0, ..p1 }, params, tex_source),
                2 => {}
                _ => emit_vu1(
                    self,
                    PipelineKey { zwrite: false, color_mask: color_mask & !wgpu::ColorWrites::ALPHA.bits(), ..p1 },
                    params,
                    tex_source,
                ),
            }
        } else if !alpha_always_pass && afail != 0 {
            match afail {
                1 if zwrite => {
                    emit_vu1(self, p1, params, tex_source.clone());
                    let mut p2_params = params;
                    p2_params.flags[0] |= FLAG_ALPHA_INVERT;
                    emit_vu1(self, PipelineKey { zwrite: false, ..p1 }, p2_params, tex_source);
                }
                1 => {
                    let mut no_atst = params;
                    no_atst.flags[0] &= !FLAG_ALPHA_TEST;
                    emit_vu1(self, p1, no_atst, tex_source);
                }
                2 => {
                    emit_vu1(self, p1, params, tex_source.clone());
                    if zwrite {
                        let mut p2_params = params;
                        p2_params.flags[0] |= FLAG_ALPHA_INVERT;
                        emit_vu1(self, PipelineKey { color_mask: 0, ..p1 }, p2_params, tex_source);
                    }
                }
                _ => {
                    emit_vu1(self, p1, params, tex_source.clone());
                    let mut p2_params = params;
                    p2_params.flags[0] |= FLAG_ALPHA_INVERT;
                    emit_vu1(
                        self,
                        PipelineKey { zwrite: false, color_mask: color_mask & !wgpu::ColorWrites::ALPHA.bits(), ..p1 },
                        p2_params,
                        tex_source,
                    );
                }
            }
        } else {
            emit_vu1(self, p1, params, tex_source);
        }

        if let Some(rt) = self.rts.get_mut(&rt_key) {
            rt.gpu_dirty = true;
            if writes_color && let Some(snap) = &mut rt.feedback_snap {
                snap.valid = false;
                snap.dirty_rect = None;
            }
        }
        self.fast_draw = None;
        if textured
            && !pabe
            && !fba
            && !alpha_always_fail
            && (alpha_always_pass || afail == 0)
            && let Some(tex) = &mut self.last_vu1_tex
        {
            tex.reusable_prim = Some(prim);
        }
        self.stats.verts += u64::from(vert_count);
        if kind == 4 {
            self.stats.strip_verts += u64::from(vert_count);
        }
        true
    }

    /// Submits all queued GPU draws to the command queue.
    pub fn flush(&mut self) {
        self.flush_inner(None);
    }

    pub(super) fn flush_inner(&mut self, present_copy: Option<(RtKey, u32, u32, wgpu::Texture, u32, u32)>) {
        if self.pending.is_empty()
            && self.pending_mips.is_empty()
            && self.pending_copies.is_empty()
            && present_copy.is_none()
        {
            return;
        }
        let t_flush = gs_stats_enabled().then(Instant::now);
        if !self.pending.is_empty() {
            // Ensure vertex, uniform & GPU-VU1 storage buffers are large enough.
            if self.vertices.len() > self.vertex_cap {
                self.vertex_cap = self.vertices.len().next_power_of_two();
                self.vertex_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gs_vertices"),
                    size: (self.vertex_cap * std::mem::size_of::<GpuVertex>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
            if self.uniforms.len() > self.uniform_cap {
                self.uniform_cap = self.uniforms.len().next_power_of_two();
                self.uniform_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gs_uniforms"),
                    size: self.uniform_cap as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.uniform_bg = make_uniform_bg(&self.device, &self.uniform_bgl, &self.uniform_buf);
            }
            let mut rebuild_reproj_bg = false;
            if self.vu1_batches.len() > self.vu1_batch_cap {
                self.vu1_batch_cap = self.vu1_batches.len().next_power_of_two();
                self.vu1_batch_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gs_vu1_batches"),
                    size: (self.vu1_batch_cap * std::mem::size_of::<Vu1BatchUniform>()) as u64,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                rebuild_reproj_bg = true;
            }
            if self.vu1_raw_verts.len() > self.vu1_raw_cap {
                self.vu1_raw_cap = self.vu1_raw_verts.len().next_power_of_two();
                self.vu1_raw_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gs_vu1_raw_verts"),
                    size: (self.vu1_raw_cap * std::mem::size_of::<[f32; 4]>()) as u64,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                rebuild_reproj_bg = true;
            }
            if rebuild_reproj_bg {
                self.reproj_bg = make_reproj_bg(
                    &self.device,
                    &self.reproj_bgl,
                    &self.reproj_params_buf,
                    &self.reproj_corr_buf,
                    &self.vu1_batch_buf,
                    &self.vu1_raw_buf,
                    &self.dummy_view,
                );
                self.date_reproj_bgs.clear();
            }

            if !self.vertices.is_empty() {
                self.queue.write_buffer(&self.vertex_buf, 0, bytemuck::cast_slice(&self.vertices));
            }
            if !self.uniforms.is_empty() {
                self.queue.write_buffer(&self.uniform_buf, 0, &self.uniforms);
            }
            if !self.vu1_batches.is_empty() {
                self.queue.write_buffer(&self.vu1_batch_buf, 0, bytemuck::cast_slice(&self.vu1_batches));
            }
            if !self.vu1_raw_verts.is_empty() {
                self.queue.write_buffer(&self.vu1_raw_buf, 0, bytemuck::cast_slice(&self.vu1_raw_verts));
            }

            // Pre-compile any missing pipelines and DATE bind groups before borrowing in passes.
            for i in 0..self.pending.len() {
                let pk = self.pending[i].pipeline;
                self.ensure_pipeline(pk);
                if let Some(drk) = self.pending[i].date_rt
                    && let Some(snap) = self.rts.get(&drk).and_then(|r| r.feedback_snap.as_ref())
                {
                    let snap_id = snap.id;
                    if !self.date_reproj_bgs.contains_key(&snap_id) {
                        let bg = make_reproj_bg(
                            &self.device,
                            &self.reproj_bgl,
                            &self.reproj_params_buf,
                            &self.reproj_corr_buf,
                            &self.vu1_batch_buf,
                            &self.vu1_raw_buf,
                            &snap.view,
                        );
                        self.date_reproj_bgs.insert(snap_id, bg);
                    }
                }
            }
        }

        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_draw_encoder") });

        // Capture feedback copy RTs before draining `pending_copies`; geometry buffers
        // are moved (zero-clone) into `RecordedBatch` after command submission below.
        let rec_this_batch =
            self.record_replay && self.rec_replayable && (!self.pending.is_empty() || !self.pending_copies.is_empty());
        let rec_copies: Vec<RtKey> =
            if rec_this_batch { self.pending_copies.iter().map(|c| c.src_rt).collect() } else { Vec::new() };

        // 1. Feedback RT sub-rectangle copies needed by draws in this batch.
        for copy in self.pending_copies.drain(..) {
            if let Some(rt) = self.rts.get(&copy.src_rt) {
                let mut src = rt.texture.as_image_copy();
                src.origin = wgpu::Origin3d { x: copy.src_x, y: copy.src_y, z: 0 };
                encoder.copy_texture_to_texture(
                    src,
                    copy.dst.as_image_copy(),
                    wgpu::Extent3d { width: copy.width, height: copy.height, depth_or_array_layers: 1 },
                );
                self.stats.feedback_copies += 1;
            }
        }

        // 2. Batched compute-shader mipmap generation in a single compute pass.
        if !self.pending_mips.is_empty() {
            let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("gs_mip_compute_pass"),
                timestamp_writes: None,
            });
            cpass.set_pipeline(&self.mip_pipeline);
            for mip in self.pending_mips.drain(..) {
                for (bg, w, h) in &mip.dispatches {
                    cpass.set_bind_group(0, bg, &[]);
                    cpass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
                    self.stats.mip_passes += 1;
                }
            }
        }

        // 3. Draw passes grouped by `(rt, depth)`.
        let mut i = 0;
        while i < self.pending.len() {
            let rt_key = self.pending[i].rt;
            let depth_key = self.pending[i].depth;
            let mut end = i + 1;
            while end < self.pending.len() && self.pending[end].rt == rt_key && self.pending[end].depth == depth_key {
                end += 1;
            }
            let rt = &self.rts[&rt_key];
            let depth_attach = depth_key.map(|dk| wgpu::RenderPassDepthStencilAttachment {
                view: &self.depths[&dk].view,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            });
            let (vp_w, vp_h) = ((rt.width * self.scale) as f32, (rt.height * self.scale) as f32);
            self.stats.render_passes += 1;
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("gs_pass"),
                    color_attachments: &[Some(rt.color_attachment())],
                    depth_stencil_attachment: depth_attach,
                    ..Default::default()
                });
                pass.set_viewport(0.0, 0.0, vp_w, vp_h, 0.0, 1.0);
                pass.set_vertex_buffer(0, self.vertex_buf.slice(..));
                pass.set_bind_group(3, &self.reproj_bg, &[]);

                let mut cur_pipeline: Option<PipelineKey> = None;
                let mut cur_scissor: Option<[u32; 4]> = None;
                let mut cur_blend_const: Option<u32> = None;
                let mut cur_sampler: Option<usize> = None;
                let mut cur_tex_id: Option<u64> = None;
                let mut cur_reproj_id: u64 = 0;
                let mut cur_uniform_off: Option<u32> = None;

                for draw in &self.pending[i..end] {
                    if cur_pipeline != Some(draw.pipeline) {
                        pass.set_pipeline(&self.pipelines[&draw.pipeline]);
                        cur_pipeline = Some(draw.pipeline);
                    }
                    if cur_scissor != Some(draw.scissor) {
                        pass.set_scissor_rect(draw.scissor[0], draw.scissor[1], draw.scissor[2], draw.scissor[3]);
                        cur_scissor = Some(draw.scissor);
                    }
                    let bc_bits = draw.blend_const.to_bits();
                    if cur_blend_const != Some(bc_bits) {
                        let c = f64::from(draw.blend_const);
                        pass.set_blend_constant(wgpu::Color { r: c, g: c, b: c, a: c });
                        cur_blend_const = Some(bc_bits);
                    }
                    let want_reproj_id = draw
                        .date_rt
                        .and_then(|rk| self.rts.get(&rk))
                        .and_then(|r| r.feedback_snap.as_ref())
                        .map_or(0, |s| s.id);
                    if cur_reproj_id != want_reproj_id {
                        if want_reproj_id == 0 {
                            pass.set_bind_group(3, &self.reproj_bg, &[]);
                        } else if let Some(bg) = self.date_reproj_bgs.get(&want_reproj_id) {
                            pass.set_bind_group(3, bg, &[]);
                        }
                        cur_reproj_id = want_reproj_id;
                    }
                    if cur_uniform_off != Some(draw.uniform_offset) {
                        pass.set_bind_group(0, &self.uniform_bg, &[draw.uniform_offset]);
                        cur_uniform_off = Some(draw.uniform_offset);
                    }
                    match &draw.tex {
                        TexSource::Dummy => {
                            if cur_tex_id != Some(0) {
                                pass.set_bind_group(1, &self.dummy_tex_bg, &[]);
                                cur_tex_id = Some(0);
                            }
                        }
                        TexSource::Bound(id, bg) => {
                            if cur_tex_id != Some(*id) {
                                pass.set_bind_group(1, bg, &[]);
                                cur_tex_id = Some(*id);
                            }
                        }
                        TexSource::Rt(rk) => {
                            pass.set_bind_group(1, &self.rts[rk].tex_bind_group, &[]);
                            cur_tex_id = None;
                        }
                        TexSource::Feedback(rk) => {
                            let snap = self.rts[rk].feedback_snap.as_ref().unwrap();
                            if cur_tex_id != Some(snap.id) {
                                pass.set_bind_group(1, &snap.bind_group, &[]);
                                cur_tex_id = Some(snap.id);
                            }
                        }
                    }
                    let si = usize::from(draw.sampler_idx);
                    if cur_sampler != Some(si) {
                        pass.set_bind_group(2, &self.sampler_bgs[si], &[]);
                        cur_sampler = Some(si);
                    }
                    if draw.pipeline.vu1 {
                        pass.draw(
                            0..draw.vertex_end,
                            draw.vertex_start..(draw.vertex_start + u32::from(draw.instances)),
                        );
                    } else {
                        pass.draw(draw.vertex_start..draw.vertex_end, 0..1);
                    }
                }
            }
            i = end;
        }

        // 4. Optional display snapshot copy folded into the exact same submit.
        if let Some((rt_key, src_x, src_y, dst_tex, copy_w, copy_h)) = present_copy
            && let Some(rt) = self.rts.get(&rt_key)
        {
            let mut src = rt.texture.as_image_copy();
            src.origin = wgpu::Origin3d { x: src_x, y: src_y, z: 0 };
            encoder.copy_texture_to_texture(
                src,
                dst_tex.as_image_copy(),
                wgpu::Extent3d { width: copy_w, height: copy_h, depth_or_array_layers: 1 },
            );
        }

        self.stats.flushes += 1;
        self.stats.draws += self.pending.len() as u32;
        self.stats.verts += self.vertices.len() as u64;

        self.queue.submit([encoder.finish()]);
        if let Some(t0) = t_flush {
            self.stats.flush_ns += t0.elapsed().as_nanos() as u64;
        }
        if rec_this_batch {
            let draws_cap = self.pending.len().max(64);
            let verts_cap = self.vertices.len().max(256);
            let uniforms_cap = self.uniforms.len().max(16 * UNIFORM_STRIDE);
            let vu1_b_cap = self.vu1_batches.len().max(64);
            let vu1_r_cap = self.vu1_raw_verts.len().max(1024);
            self.rec_batches.push(RecordedBatch {
                copies: rec_copies,
                draws: std::mem::replace(&mut self.pending, Vec::with_capacity(draws_cap)),
                vertices: std::mem::replace(&mut self.vertices, Vec::with_capacity(verts_cap)),
                uniforms: std::mem::replace(&mut self.uniforms, Vec::with_capacity(uniforms_cap)),
                vu1_batches: std::mem::replace(&mut self.vu1_batches, Vec::with_capacity(vu1_b_cap)),
                vu1_raw_verts: std::mem::replace(&mut self.vu1_raw_verts, Vec::with_capacity(vu1_r_cap)),
            });
        } else {
            self.pending.clear();
            self.vertices.clear();
            self.uniforms.clear();
            self.vu1_batches.clear();
            self.vu1_raw_verts.clear();
        }
        self.last_draw_params = None;
        self.flush_serial += 1;
        self.fast_draw = None;
        self.last_tex = None;
        self.last_vu1_tex = None;

        // Recycle retired textures once safe: when recording for cross-thread replay,
        // wait 2 frames so any in-flight `RecordedFrame` on the window thread finishes.
        if !self.record_replay {
            let retired = std::mem::take(&mut self.retired_textures);
            for (_, res) in retired {
                self.recycle_texture(res);
            }
        }
    }

    pub(super) fn ensure_pipeline(&mut self, key: PipelineKey) {
        if self.pipelines.contains_key(&key) {
            return;
        }
        let pipeline = create_gs_pipeline(&self.device, &self.pipeline_layout, &self.shader, self.msaa, key);
        self.pipelines.insert(key, pipeline);
    }

    fn find_matching_rt(
        &self,
        tbp: u32,
        tbw: u32,
        tpsm: u32,
        decode_w: u32,
        decode_h: u32,
    ) -> Option<(RtKey, u32, u32)> {
        if !tbp.is_multiple_of(32) {
            return None;
        }
        let t_page = tbp / 32;
        let (page_w, page_h) = if psm::bits(tpsm) == 16 { (64u32, 64u32) } else { (64u32, 32u32) };
        self.rts.iter().find_map(|(&rk, rt)| {
            if !rt.gpu_dirty || rk.psm != tpsm || t_page < rk.fbp || t_page >= rk.fbp + rt.pages.1 {
                return None;
            }
            let rel = t_page - rk.fbp;
            let x_off = (rel % rk.fbw) * page_w;
            let y_off = (rel / rk.fbw) * page_h;
            let same_stride = rk.fbw == tbw && x_off == 0 && y_off + decode_h <= rt.height;
            let single_page = decode_w <= page_w
                && decode_h <= page_h
                && x_off + decode_w <= rt.width
                && y_off + decode_h <= rt.height;
            (same_stride || single_page).then_some((rk, x_off, y_off))
        })
    }
}

struct ResolvedBlendAlpha {
    blend_kind: BlendKind,
    premul_mode: u32,
    fix_val: u32,
    blend_const: f32,
    alpha_always_pass: bool,
    alpha_always_fail: bool,
    aref: u32,
    afail: u32,
    flags_bits: u32,
}

fn resolve_blend_and_alpha_test(blend_en: bool, alpha: u64, test: u64) -> ResolvedBlendAlpha {
    let (blend_kind, premul_mode, fix_val) = if blend_en {
        let a = (alpha as u32) & 3;
        let b = ((alpha >> 2) as u32) & 3;
        let c = ((alpha >> 4) as u32) & 3;
        let d = ((alpha >> 6) as u32) & 3;
        let fix = ((alpha >> 32) as u32) & 0xFF;
        let (bk, pm) = classify_blend(a, b, c, d);
        (bk, pm, fix)
    } else {
        (BlendKind::Replace, PREMUL_NONE, 0)
    };
    let mut flags_bits = premul_mode << FLAG_PREMUL_SHIFT;

    let alpha_test =
        (test & 1 != 0).then_some((((test >> 1) as u32) & 7, ((test >> 4) as u32) & 0xFF, ((test >> 12) as u32) & 3));
    let (alpha_always_pass, alpha_always_fail) = match alpha_test {
        None => (true, false),
        Some((1, _, _)) => (true, false),
        Some((0, _, _)) => (false, true),
        Some((2, 0, _)) | Some((6, 255, _)) => (false, true),
        Some((3, 255, _)) | Some((5, 0, _)) => (true, false),
        _ => (false, false),
    };
    let (atst, aref, afail) = if alpha_always_pass { (1, 0, 0) } else { alpha_test.unwrap_or((1, 0, 0)) };
    if !alpha_always_pass && !alpha_always_fail {
        flags_bits |= FLAG_ALPHA_TEST;
        flags_bits |= atst << FLAG_ATST_SHIFT;
    }
    let blend_const =
        if premul_mode == PREMUL_ALPHA_SCALE { 128.0_f32 / 255.0 } else { (fix_val as f32 / 128.0).clamp(0.0, 1.0) };
    ResolvedBlendAlpha {
        blend_kind,
        premul_mode,
        fix_val,
        blend_const,
        alpha_always_pass,
        alpha_always_fail,
        aref,
        afail,
        flags_bits,
    }
}

pub(super) fn tex_source_eq(a: &TexSource, b: &TexSource) -> bool {
    match (a, b) {
        (TexSource::Dummy, TexSource::Dummy) => true,
        (TexSource::Bound(x, _), TexSource::Bound(y, _)) => x == y,
        (TexSource::Rt(x), TexSource::Rt(y)) => x == y,
        (TexSource::Feedback(x), TexSource::Feedback(y)) => x == y,
        _ => false,
    }
}

pub(super) fn sprite_is_minified(v: &[Vertex; 3], uv_mode: bool, tw: f32, th: f32, scale: u32) -> bool {
    let s = scale as f32;
    let dx = ((v[1].x - v[0].x).abs() as f32 / 16.0) * s;
    let dy = ((v[1].y - v[0].y).abs() as f32 / 16.0) * s;
    let (du, dv) = if uv_mode {
        ((v[1].u - v[0].u).abs(), (v[1].v - v[0].v).abs())
    } else {
        let q = v[1].q.abs();
        if q == 0.0 {
            return false;
        }
        (((v[1].s - v[0].s) * tw / q).abs(), ((v[1].t - v[0].t) * th / q).abs())
    };
    du > dx * 1.01 || dv > dy * 1.01
}

/// Logical screen-space bounding box `[min_x, min_y, max_x, max_y]` of a primitive,
/// clipped to the active GS scissor `[x0, x1, y0, y1]`.
#[inline]
pub(super) fn prim_screen_rect(verts: &[GpuVertex], scissor: [i32; 4]) -> [f32; 4] {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for v in verts {
        min_x = min_x.min(v.pos[0]);
        min_y = min_y.min(v.pos[1]);
        max_x = max_x.max(v.pos[0]);
        max_y = max_y.max(v.pos[1]);
    }
    let sx0 = scissor[0].max(0) as f32;
    let sy0 = scissor[2].max(0) as f32;
    let sx1 = (scissor[1] + 1).max(0) as f32;
    let sy1 = (scissor[3] + 1).max(0) as f32;
    [min_x.max(sx0), min_y.max(sy0), max_x.min(sx1), max_y.min(sy1)]
}

/// Logical RT pixel bounds `[min_x, min_y, max_x, max_y]` sampled by `verts`
/// when reading from the current RT at page offset `(x_off, y_off)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn feedback_sample_rect(
    verts: &[GpuVertex],
    x_off: f32,
    y_off: f32,
    tw: f32,
    th: f32,
    decode_w: f32,
    decode_h: f32,
    wrap_u: [i32; 4],
    wrap_v: [i32; 4],
    bilinear: bool,
) -> [f32; 4] {
    let mut u_min = f32::INFINITY;
    let mut u_max = f32::NEG_INFINITY;
    let mut v_min = f32::INFINITY;
    let mut v_max = f32::NEG_INFINITY;
    for v in verts {
        if v.tex[2] == 0.0 || !v.tex[2].is_finite() {
            return [x_off, y_off, x_off + decode_w, y_off + decode_h];
        }
        let u = v.tex[0] / v.tex[2];
        let vt = v.tex[1] / v.tex[2];
        u_min = u_min.min(u);
        u_max = u_max.max(u);
        v_min = v_min.min(vt);
        v_max = v_max.max(vt);
    }
    let pad = if bilinear { 1.0 } else { 0.0 };
    let axis = |min_c: f32, max_c: f32, off: f32, size: f32, dec: f32, wrap: [i32; 4]| -> (f32, f32) {
        match wrap[0] {
            1 => (off + (min_c - pad).clamp(0.0, size), off + (max_c + pad).clamp(0.0, size)),
            2 => {
                let lo = wrap[2] as f32;
                let hi = (wrap[3] + 1) as f32;
                (off + (min_c - pad).clamp(lo, hi), off + (max_c + pad).clamp(lo, hi))
            }
            0 if min_c >= 0.0 && max_c <= size => {
                (off + (min_c - pad).clamp(0.0, size), off + (max_c + pad).clamp(0.0, size))
            }
            _ => (off, off + dec),
        }
    };
    let (x0, x1) = axis(u_min, u_max, x_off, tw, decode_w, wrap_u);
    let (y0, y1) = axis(v_min, v_max, y_off, th, decode_h, wrap_v);
    [x0, y0, x1, y1]
}

pub(super) fn color_mask_from_fbmsk(fbmsk: u32, fpsm: u32) -> u32 {
    let mut mask = wgpu::ColorWrites::empty();
    if fbmsk & 0x0000_00FF != 0x0000_00FF {
        mask |= wgpu::ColorWrites::RED;
    }
    if fbmsk & 0x0000_FF00 != 0x0000_FF00 {
        mask |= wgpu::ColorWrites::GREEN;
    }
    if fbmsk & 0x00FF_0000 != 0x00FF_0000 {
        mask |= wgpu::ColorWrites::BLUE;
    }
    if psm::bits(fpsm) != 24 && fbmsk & 0xFF00_0000 != 0xFF00_0000 {
        mask |= wgpu::ColorWrites::ALPHA;
    }
    mask.bits()
}

pub(super) fn unpack_rgba(c: u32) -> [f32; 4] {
    [(c & 0xFF) as f32, ((c >> 8) & 0xFF) as f32, ((c >> 16) & 0xFF) as f32, ((c >> 24) & 0xFF) as f32]
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_vertices(
    out: &mut [GpuVertex; 6],
    kind: u64,
    v: &[Vertex; 3],
    offset: (i32, i32),
    textured: bool,
    uv_mode: bool,
    gouraud: bool,
    tw: f32,
    th: f32,
    max_z: f32,
    prov: f32,
) -> usize {
    let make_v = |vert: &Vertex, flat_rgba: u32| -> GpuVertex {
        let x = (vert.x - offset.0) as f32 / 16.0;
        let y = (vert.y - offset.1) as f32 / 16.0;
        let z = (vert.z as f32).min(max_z);
        let tex = if !textured {
            [0.0, 0.0, 1.0]
        } else if uv_mode {
            [vert.u, vert.v, 1.0]
        } else {
            [vert.s * tw, vert.t * th, vert.q]
        };
        GpuVertex {
            pos: [x, y, z, prov],
            color: unpack_rgba(if gouraud { vert.rgba } else { flat_rgba }),
            tex,
            fog: f32::from(vert.fog),
        }
    };

    match kind {
        0 => {
            let mut v0 = make_v(&v[0], v[0].rgba);
            v0.pos[0] = ((v[0].x - offset.0 + 8) >> 4) as f32;
            v0.pos[1] = ((v[0].y - offset.1 + 8) >> 4) as f32;
            let (x0, y0) = (v0.pos[0], v0.pos[1]);
            let mut v1 = v0;
            v1.pos[0] = x0 + 1.0;
            let mut v2 = v0;
            v2.pos[1] = y0 + 1.0;
            let mut v3 = v0;
            v3.pos[0] = x0 + 1.0;
            v3.pos[1] = y0 + 1.0;
            out[0] = v0;
            out[1] = v1;
            out[2] = v2;
            out[3] = v1;
            out[4] = v3;
            out[5] = v2;
            6
        }
        1 | 2 => {
            let a = make_v(&v[0], v[1].rgba);
            let b = make_v(&v[1], v[1].rgba);
            let dx = b.pos[0] - a.pos[0];
            let dy = b.pos[1] - a.pos[1];
            let len = (dx * dx + dy * dy).sqrt();
            if len == 0.0 {
                return 0;
            }
            let nx = -dy / len * 0.5;
            let ny = dx / len * 0.5;
            let shift = |mut vert: GpuVertex, sx: f32, sy: f32| {
                vert.pos[0] += sx;
                vert.pos[1] += sy;
                vert
            };
            let a0 = shift(a, -nx, -ny);
            let a1 = shift(a, nx, ny);
            let b0 = shift(b, -nx, -ny);
            let b1 = shift(b, nx, ny);
            out[0] = a0;
            out[1] = b0;
            out[2] = a1;
            out[3] = b0;
            out[4] = b1;
            out[5] = a1;
            6
        }
        3..=5 => {
            let flat = v[2].rgba;
            out[0] = make_v(&v[0], flat);
            out[1] = make_v(&v[1], flat);
            out[2] = make_v(&v[2], flat);
            3
        }
        6 => {
            let (a, b) = (&v[0], &v[1]);
            let x0 = (a.x - offset.0) as f32 / 16.0;
            let y0 = (a.y - offset.1) as f32 / 16.0;
            let x1 = (b.x - offset.0) as f32 / 16.0;
            let y1 = (b.y - offset.1) as f32 / 16.0;
            if x0 == x1 || y0 == y1 {
                return 0;
            }
            // A sprite takes Q, colour, Z and fog from its second vertex.
            let (u0, v0, u1, v1) = if !textured {
                (0.0, 0.0, 0.0, 0.0)
            } else if uv_mode {
                (a.u, a.v, b.u, b.v)
            } else {
                let q = b.q;
                (a.s * tw / q, a.t * th / q, b.s * tw / q, b.t * th / q)
            };
            let z = (b.z as f32).min(max_z);
            let color = unpack_rgba(b.rgba);
            let fog = f32::from(b.fog);
            let tl = GpuVertex { pos: [x0, y0, z, prov], color, tex: [u0, v0, 1.0], fog };
            let tr = GpuVertex { pos: [x1, y0, z, prov], color, tex: [u1, v0, 1.0], fog };
            let bl = GpuVertex { pos: [x0, y1, z, prov], color, tex: [u0, v1, 1.0], fog };
            let br = GpuVertex { pos: [x1, y1, z, prov], color, tex: [u1, v1, 1.0], fog };
            out[0] = tl;
            out[1] = tr;
            out[2] = bl;
            out[3] = tr;
            out[4] = br;
            out[5] = bl;
            6
        }
        _ => 0,
    }
}
