//! Graphics Synthesizer. Each new kind of primitive is logged once.

mod display;
mod draw;
mod gpu;
pub mod memory;
mod pool;
pub mod texpack;
mod texture;
mod transfer;

pub use display::{
    FOV_SCALE_MAX, FOV_SCALE_MIN, Frame, apply_live_aspect, apply_live_projection, aspect_x_scale, set_fov,
    set_half_offset, view_screen_matrix,
};
pub(crate) use gpu::gs_stats_enabled as stats_enabled;
pub use gpu::{DisplayTexture, RecordedFrame, SceneReplayer};
pub(crate) use gpu::{Vu1BatchDesc, Vu1Variant};

use draw::{Draw, Rows, Target, Vertex};
use memory::{LocalMemory, psm};
use pool::{Pool, Running};
use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use texture::Clut;
use transfer::Transfer;

pub const PRIVILEGED: u32 = 0x1200_0000;
const PRIVILEGED_COUNT: usize = 15;
/// Which way the GIF FIFO runs: 1 while the EE reads GS memory back.
const BUSDIR: u32 = 0x1200_1040;

pub mod reg {
    pub const PRIM: u8 = 0x00;
    pub const RGBAQ: u8 = 0x01;
    pub const ST: u8 = 0x02;
    pub const UV: u8 = 0x03;
    pub const XYZF2: u8 = 0x04;
    pub const XYZ2: u8 = 0x05;
    pub const TEX0_1: u8 = 0x06;
    pub const TEX0_2: u8 = 0x07;
    pub const CLAMP_1: u8 = 0x08;
    pub const FOG: u8 = 0x0A;
    pub const XYZF3: u8 = 0x0C;
    pub const XYZ3: u8 = 0x0D;
    pub const TEX1_1: u8 = 0x14;
    pub const TEX2_1: u8 = 0x16;
    pub const TEX2_2: u8 = 0x17;
    pub const XYOFFSET_1: u8 = 0x18;
    pub const PRMODECONT: u8 = 0x1A;
    pub const PRMODE: u8 = 0x1B;
    pub const TEXCLUT: u8 = 0x1C;
    pub const TEXA: u8 = 0x3B;
    pub const FOGCOL: u8 = 0x3D;
    pub const SCISSOR_1: u8 = 0x40;
    pub const ALPHA_1: u8 = 0x42;
    pub const COLCLAMP: u8 = 0x46;
    pub const TEST_1: u8 = 0x47;
    pub const PABE: u8 = 0x49;
    pub const FBA_1: u8 = 0x4A;
    pub const FRAME_1: u8 = 0x4C;
    pub const ZBUF_1: u8 = 0x4E;
    pub const BITBLTBUF: u8 = 0x50;
    pub const TRXPOS: u8 = 0x51;
    pub const TRXREG: u8 = 0x52;
    pub const TRXDIR: u8 = 0x53;
    pub const HWREG: u8 = 0x54;
    pub const SIGNAL: u8 = 0x60;
    pub const FINISH: u8 = 0x61;
    pub const LABEL: u8 = 0x62;
    pub const COUNT: usize = 0x63;
}

pub mod event {
    pub const SIGNAL: u64 = 1;
    pub const FINISH: u64 = 1 << 1;
}

pub struct Gs {
    /// Shared with the drawing threads.
    pub mem: Arc<LocalMemory>,
    privileged: [u64; PRIVILEGED_COUNT],
    busdir: u64,
    regs: [u64; reg::COUNT],
    /// Set by ST in a PACKED GIF packet, used by the next RGBAQ.
    pub q: u32,
    queue: [Vertex; 3],
    queued: usize,
    /// Shared with the drawing threads: a load while they draw copies it.
    clut: Arc<Clut>,
    /// Cached Draw state for the current GS registers: `(attributes, q_key, draw)`.
    draw_cache: Option<(u64, u32, Draw)>,
    /// Whether `draw_cache` has already been pushed into the current `batch.draws`.
    draw_pushed: bool,
    batch: Batch,
    /// The batch the drawing threads have.
    drawing: Option<(Running, Arc<Work>)>,
    /// An empty batch, drawn before, to use again.
    spare: Option<Batch>,
    transfer: Transfer,
    /// Where the upload's next data goes.
    upload: Upload,
    /// Uploads into pages the batch being drawn samples or draws into, in
    /// order. They are written once it is drawn.
    held: Vec<Held>,
    /// Pages written since the display was last read, and where it read.
    changed: PageSet,
    shown: Option<display::Shown>,
    /// What a local-to-host transfer has left for the EE to read.
    download: VecDeque<u128>,
    events: u64,
    logged: BTreeSet<String>,
    primitives: BTreeSet<(u64, u64, u64)>,
    last_prim_key: Option<(u64, u64, u64)>,
    /// Cached GPU CLUT load key `(tex0_clut_fields, texclut, page_gen)` to skip redundant CLD=1 reloads.
    last_clut_load: Option<(u64, u64, u64)>,
    gpu: Option<gpu::GpuGs>,
    gpu_upload_pending: bool,
}

impl Default for Gs {
    fn default() -> Self {
        Gs {
            mem: Arc::default(),
            privileged: [0; PRIVILEGED_COUNT],
            busdir: 0,
            regs: [0; reg::COUNT],
            q: 1.0f32.to_bits(),
            queue: [Vertex::default(); 3],
            queued: 0,
            clut: Arc::default(),
            draw_cache: None,
            draw_pushed: false,
            batch: Batch::default(),
            drawing: None,
            spare: None,
            transfer: Transfer::default(),
            upload: Upload::Check,
            held: Vec::new(),
            changed: PageSet::default(),
            shown: None,
            download: VecDeque::new(),
            events: 0,
            logged: BTreeSet::new(),
            primitives: BTreeSet::new(),
            last_prim_key: None,
            last_clut_load: None,
            gpu: None,
            gpu_upload_pending: false,
        }
    }
}

impl Gs {
    /// Enables the `wgpu` hardware renderer on this GS instance.
    pub fn attach_gpu(&mut self, device: wgpu::Device, queue: wgpu::Queue, scale: u32) {
        self.flush();
        self.last_clut_load = None;
        self.gpu = Some(gpu::GpuGs::new(device, queue, scale));
    }

    pub fn has_gpu(&self) -> bool {
        self.gpu.is_some()
    }

    pub fn gpu_scale(&self) -> u32 {
        self.gpu.as_ref().map_or(1, gpu::GpuGs::scale)
    }

    pub fn gpu_msaa(&self) -> u32 {
        self.gpu.as_ref().map_or(1, gpu::GpuGs::msaa)
    }

    /// Changes the hardware renderer's resolution multiplier (1..=4) while
    /// running; the picture drawn so far carries over at the new size.
    pub fn set_gpu_scale(&mut self, scale: u32) {
        self.flush_gpu_upload();
        if let Some(gpu) = &mut self.gpu {
            gpu.set_scale(&self.mem, scale);
        }
    }

    /// 4 turns on 4x multisampling, anything else turns it off.
    pub fn set_gpu_msaa(&mut self, samples: u32) {
        self.flush_gpu_upload();
        if let Some(gpu) = &mut self.gpu {
            gpu.set_msaa(&self.mem, samples);
        }
    }

    /// The hardware renderer's anisotropic filtering level; 1 is off.
    pub fn gpu_anisotropy(&self) -> u16 {
        self.gpu.as_ref().map_or(1, gpu::GpuGs::anisotropy)
    }

    /// Sets anisotropic filtering (with mipmapped textures) for bilinear
    /// draws while running; `level` rounds down to 1 (off), 2, 4, 8 or 16.
    pub fn set_gpu_anisotropy(&mut self, level: u16) {
        self.flush_gpu_upload();
        if let Some(gpu) = &mut self.gpu {
            gpu.set_anisotropy(level);
        }
    }

    /// Sets up texture dumping and HD replacement packs for the hardware renderer.
    pub fn set_gpu_texture_packs(&mut self, config: texpack::TexturePackConfig) {
        self.flush_gpu_upload();
        if let Some(gpu) = &mut self.gpu {
            gpu.set_texture_packs(Some(texpack::TexturePacks::new(config)));
        }
    }

    pub fn gpu_custom_textures(&self) -> bool {
        self.gpu.as_ref().is_some_and(gpu::GpuGs::custom_textures)
    }

    /// Turns HD texture replacements on (rescanning the folder) or off.
    pub fn set_gpu_custom_textures(&mut self, on: bool) {
        self.flush_gpu_upload();
        if let Some(gpu) = &mut self.gpu {
            gpu.set_custom_textures(on);
        }
    }

    /// Enables or disables recording each 60 Hz frame as a [`RecordedFrame`]
    /// for high-refresh interpolated replay via [`SceneReplayer`].
    pub fn set_gpu_record_replay(&mut self, enabled: bool) {
        if let Some(gpu) = &mut self.gpu {
            gpu.set_record_replay(enabled);
        }
    }

    pub fn is_gpu_recording(&self) -> bool {
        self.gpu.as_ref().is_some_and(gpu::GpuGs::is_recording)
    }

    /// Sets the current provenance tag written to `GpuVertex.pos.w` (`0` = 2D,
    /// `1` = camera-only 3D, `2` = viewmodel, `3+` = per-object/part provenance).
    pub fn set_gpu_provenance(&mut self, provenance: u32) {
        if let Some(gpu) = &mut self.gpu {
            gpu.set_provenance(provenance);
        }
    }

    pub fn last_recorded_frame(&self) -> Option<Arc<RecordedFrame>> {
        self.gpu.as_ref()?.last_recorded_frame()
    }

    /// Submits a raw VU1 geometry batch (`CODE_000`/`CODE_200`/`CODE_400`) directly
    /// to the GPU `vs_vu1` vertex shader, bypassing CPU VU1 projection/lighting and
    /// GIF Path 1 unpacking. Returns `false` if CPU fallback is needed.
    pub fn draw_vu1_batch(
        &mut self,
        prim: u64,
        desc: gpu::Vu1BatchDesc<'_>,
        last_stq: (f32, f32, f32),
        last_rgba: u32,
    ) -> bool {
        if self.gpu.is_none() {
            return false;
        }
        self.flush_gpu_upload();
        let effective_prim =
            if self.reg(reg::PRMODECONT) & 1 != 0 { prim } else { (prim & 7) | (self.reg(reg::PRMODE) & !7) };
        let ok = self
            .gpu
            .as_mut()
            .is_some_and(|gpu| gpu.draw_vu1_batch(&self.mem, &self.clut, &self.regs, effective_prim, desc));
        if ok {
            self.regs[usize::from(reg::PRIM)] = prim;
            self.regs[usize::from(reg::ST)] = u64::from(last_stq.0.to_bits()) | (u64::from(last_stq.1.to_bits()) << 32);
            self.regs[usize::from(reg::RGBAQ)] = u64::from(last_rgba) | (u64::from(last_stq.2.to_bits()) << 32);
            self.queued = 0;
            self.draw_cache = None;
            self.log_primitive(prim & 7, effective_prim & !7);
        }
        ok
    }

    fn flush_gpu_upload(&mut self) {
        if self.gpu_upload_pending {
            self.gpu_upload_pending = false;
            if let Some(gpu) = &mut self.gpu {
                gpu.notify_mem_write(&self.mem, self.transfer.pages, Some(self.transfer.rect()));
            }
        }
    }
    pub fn write_privileged(&mut self, addr: u32, value: u64) -> bool {
        if addr & 0x1FFF_FFFF == BUSDIR {
            self.busdir = value;
            return true;
        }
        match privileged_index(addr) {
            Some(i) => {
                self.privileged[i] = value;
                true
            }
            None => false,
        }
    }

    pub fn read_privileged(&self, addr: u32) -> Option<u64> {
        if addr & 0x1FFF_FFFF == BUSDIR {
            return Some(self.busdir);
        }
        privileged_index(addr).map(|i| self.privileged[i])
    }

    fn privileged(&self, addr: u32) -> u64 {
        self.privileged[privileged_index(addr).expect("a privileged register")]
    }

    pub fn reg(&self, r: u8) -> u64 {
        self.regs[usize::from(r)]
    }

    pub fn write(&mut self, r: u8, value: u64) {
        let Some(slot) = self.regs.get_mut(usize::from(r)) else {
            self.log_once(format!("write to GS register 0x{r:02X}, which does not exist"));
            return;
        };
        let prev = *slot;
        *slot = value;
        match r {
            reg::PRIM => self.queued = 0,
            reg::XYZ2 | reg::XYZF2 | reg::XYZ3 | reg::XYZF3 => self.vertex(r, value),
            reg::RGBAQ | reg::ST | reg::UV | reg::FOG => {}
            reg::TEX0_1 | reg::TEX0_2 => {
                let clut_changed = self.load_clut(value);
                // Ignore CLD bits (61..64) when checking whether TEX0's rendering fields changed.
                const RENDER_MASK: u64 = (1u64 << 61) - 1;
                if (prev & RENDER_MASK) != (value & RENDER_MASK) || clut_changed {
                    self.invalidate_draw_state();
                }
            }
            reg::TEX2_1 | reg::TEX2_2 => {
                // TEX2 sets TEX0's format and CLUT fields.
                const FIELDS: u64 = 0x3F << 20 | !0 << 37;
                let idx = usize::from(r - reg::TEX2_1 + reg::TEX0_1);
                let prev_tex0 = self.regs[idx];
                let tex0 = prev_tex0 & !FIELDS | value & FIELDS;
                self.regs[idx] = tex0;
                let clut_changed = self.load_clut(tex0);
                const RENDER_MASK: u64 = (1u64 << 61) - 1;
                if (prev_tex0 & RENDER_MASK) != (tex0 & RENDER_MASK) || clut_changed {
                    self.invalidate_draw_state();
                }
            }
            reg::BITBLTBUF | reg::TRXPOS | reg::TRXREG => {}
            reg::TRXDIR => {
                self.invalidate_draw_state();
                self.start_transfer();
            }
            reg::HWREG => self.image(&value.to_le_bytes()),
            reg::SIGNAL => self.events |= event::SIGNAL,
            reg::FINISH => self.events |= event::FINISH,
            _ => {
                if prev != value {
                    self.invalidate_draw_state();
                }
            }
        }
    }

    #[inline(always)]
    fn invalidate_draw_state(&mut self) {
        self.draw_cache = None;
        self.draw_pushed = false;
        if let Some(gpu) = &mut self.gpu {
            gpu.invalidate_state();
        }
    }

    /// Fast path for a packed `ST` + `RGBAQ` + `XYZF2/XYZF3` vertex triplet.
    #[inline(always)]
    pub fn write_st_rgbaq_xyzf(&mut self, st: u64, rgbaq: u64, no_kick: bool, xyzf: u64) {
        self.regs[usize::from(reg::ST)] = st;
        self.regs[usize::from(reg::RGBAQ)] = rgbaq;
        let r = if no_kick { reg::XYZF3 } else { reg::XYZF2 };
        self.regs[usize::from(r)] = xyzf;
        self.vertex(r, xyzf);
    }

    /// Batch fast path for packed `ST` + `RGBAQ` + `XYZF2/XYZF3` triangle strips on
    /// the hardware GPU renderer. Converts each strip vertex once instead of three
    /// times per triangle, returning the number of triplets consumed (`0` if the
    /// general single-vertex path should handle the next vertex).
    pub fn write_st_rgbaq_xyzf_strip(&mut self, chunks: &[[u128; 3]]) -> usize {
        if chunks.is_empty() || self.gpu_upload_pending {
            return 0;
        }
        let prim = self.regs[usize::from(reg::PRIM)];
        if prim & 7 != 4 {
            return 0;
        }
        let attributes =
            if self.regs[usize::from(reg::PRMODECONT)] & 1 != 0 { prim } else { self.regs[usize::from(reg::PRMODE)] };
        let context = (attributes >> 9) as u8 & 1;
        let textured = attributes & (1 << 4) != 0;
        let blended = attributes & (1 << 6) != 0;
        let prim_key = (
            4 | attributes & 0x1F8,
            if textured { self.regs[usize::from(reg::TEX0_1 + context)] >> 20 } else { 0 },
            if blended { self.regs[usize::from(reg::ALPHA_1 + context)] } else { 0 },
        );
        if self.last_prim_key != Some(prim_key) {
            return 0;
        }
        let uv = self.regs[usize::from(reg::UV)];
        let uv_u = (uv & 0x3FFF) as f32 / 16.0;
        let uv_v = ((uv >> 16) & 0x3FFF) as f32 / 16.0;
        let Some(gpu) = &mut self.gpu else {
            return 0;
        };
        let taken = gpu.push_packed_strip(attributes, chunks, &mut self.queue, &mut self.queued, uv_u, uv_v);
        if taken > 0 {
            let last = chunks[taken - 1];
            let q_st = last[0];
            let q_rgba = last[1];
            let q_xyzf = last[2];
            let q_bits = (q_st >> 64) as u32;
            self.q = q_bits;
            let rgba = ((q_rgba as u32) & 0xFF)
                | (((q_rgba >> 32) as u32) & 0xFF) << 8
                | (((q_rgba >> 64) as u32) & 0xFF) << 16
                | (((q_rgba >> 96) as u32) & 0xFF) << 24;
            let w0 = q_xyzf as u32;
            let w1 = (q_xyzf >> 32) as u32;
            let w2 = (q_xyzf >> 64) as u32;
            let w3 = (q_xyzf >> 96) as u32;
            let no_kick = w3 & (1 << 15) != 0;
            let xyzf = u64::from(w0 & 0xFFFF)
                | u64::from(w1 & 0xFFFF) << 16
                | u64::from((w2 >> 4) & 0xFF_FFFF) << 32
                | u64::from((w3 >> 4) & 0xFF) << 56;
            self.regs[usize::from(reg::ST)] = q_st as u64;
            self.regs[usize::from(reg::RGBAQ)] = u64::from(rgba) | u64::from(q_bits) << 32;
            self.regs[usize::from(if no_kick { reg::XYZF3 } else { reg::XYZF2 })] = xyzf;
        }
        taken
    }

    pub fn image(&mut self, data: &[u8]) {
        if !self.transfer.active() {
            return self.log_once("image data with no transfer to take it".into());
        }
        if self.gpu.is_some() {
            self.transfer.push(&self.mem, data);
            self.gpu_upload_pending = true;
            if !self.transfer.active() {
                self.flush_gpu_upload();
            }
            return;
        }
        if self.upload == Upload::Check {
            self.check_upload();
        }
        match self.held.last_mut() {
            Some(held) if self.upload == Upload::Hold => {
                held.data.extend_from_slice(data);
                self.transfer.skip(data);
            }
            _ => self.transfer.push(&self.mem, data),
        }
    }

    /// Hands the queued batch to the threads first if it samples or draws
    /// into the upload's pages. If the batch they draw does, the data waits
    /// until it is drawn, and so does data for pages held data goes to.
    fn check_upload(&mut self) {
        let pages = self.transfer.pages;
        let touches = |b: &Batch| b.read.iter().chain(&b.written).any(|&p| overlaps(p, pages));
        if touches(&self.batch) {
            self.submit();
        }
        let wait = self.drawing.as_ref().is_some_and(|(_, w)| touches(&w.batch))
            || self.held.iter().any(|h| overlaps(h.to.pages, pages));
        self.changed.add(pages);
        self.upload = if wait {
            self.held.push(Held { to: self.transfer.clone(), data: Vec::new() });
            Upload::Hold
        } else {
            Upload::Direct
        };
    }

    /// The next quadword of a download, as the VIF1 FIFO hands it out.
    pub fn read_fifo(&mut self) -> Option<u128> {
        self.download.pop_front()
    }

    pub fn download_len(&self) -> usize {
        self.download.len()
    }

    pub fn take_events(&mut self) -> u64 {
        std::mem::take(&mut self.events)
    }

    fn start_transfer(&mut self) {
        self.flush_gpu_upload();
        let (buf, pos, size) = (self.reg(reg::BITBLTBUF), self.reg(reg::TRXPOS), self.reg(reg::TRXREG));
        self.download.clear();
        match self.reg(reg::TRXDIR) & 3 {
            0 => {
                let t = Transfer::host_to_local(buf, pos, size);
                if psm::bits(t.psm()) == 0 {
                    self.log_once(format!("upload in PSM 0x{:02X}, which does not exist", t.psm()));
                    return;
                }
                self.log_once(format!("first upload in {}", psm::name(t.psm())));
                if let Some(gpu) = &mut self.gpu {
                    // Preserve GPU-drawn pixels if a partial/mismatched upload touches a dirty RT.
                    gpu.sync_mismatched_rt_before_upload(&self.mem, t.pages, t.rect());
                }
                self.transfer = t;
                self.upload = Upload::Check;
            }
            1 => {
                self.flush();
                let spsm = (buf >> 24) as u32 & 0x3F;
                if psm::bits(spsm) == 0 {
                    self.log_once(format!("download in PSM 0x{spsm:02X}, which does not exist"));
                    return;
                }
                self.log_once(format!("first download in {}", psm::name(spsm)));
                if let Some(gpu) = &mut self.gpu {
                    let (sbp, sbw) = (buf as u32 & 0x3FFF, (buf >> 16) as u32 & 0x3F);
                    let (sx, sy) = (pos as u32 & 0x7FF, (pos >> 16) as u32 & 0x7FF);
                    let (w, h) = (size as u32 & 0xFFF, (size >> 32) as u32 & 0xFFF);
                    let pages = memory::area_pages(spsm, sbp, sbw, (sx, sy), (w, h));
                    gpu.sync_to_mem(&self.mem, pages);
                }
                self.download = transfer::local_to_host(&self.mem, buf, pos, size).into();
            }
            2 => {
                self.flush();
                let (spsm, dpsm) = ((buf >> 24) as u32 & 0x3F, (buf >> 56) as u32 & 0x3F);
                if spsm != dpsm {
                    self.log_once(format!("copy from {} to {}", psm::name(spsm), psm::name(dpsm)));
                }
                let (w, h) = (size as u32 & 0xFFF, (size >> 32) as u32 & 0xFFF);
                if let Some(gpu) = &mut self.gpu {
                    let (sbp, sbw) = (buf as u32 & 0x3FFF, (buf >> 16) as u32 & 0x3F);
                    let (sx, sy) = (pos as u32 & 0x7FF, (pos >> 16) as u32 & 0x7FF);
                    let src_pages = memory::area_pages(spsm, sbp, sbw, (sx, sy), (w, h));
                    gpu.sync_to_mem(&self.mem, src_pages);
                }
                transfer::local_to_local(&self.mem, buf, pos, size);
                if let Some(gpu) = &mut self.gpu {
                    let (dbp, dbw) = ((buf >> 32) as u32 & 0x3FFF, (buf >> 48) as u32 & 0x3F);
                    let (dx, dy) = ((pos >> 32) as u32 & 0x7FF, (pos >> 48) as u32 & 0x7FF);
                    let dst_pages = memory::area_pages(dpsm, dbp, dbw, (dx, dy), (w, h));
                    gpu.notify_mem_write(&self.mem, dst_pages, Some((dpsm, dbp, dbw, dx, dy, w, h)));
                }
                self.changed = PageSet::ALL;
            }
            _ => self.transfer = Transfer::default(),
        }
    }

    /// XYZ2 and XYZF2 draw when the queue is full; XYZ3 and XYZF3 only queue.
    fn vertex(&mut self, r: u8, value: u64) {
        let (z, fog) = if matches!(r, reg::XYZF2 | reg::XYZF3) {
            ((value >> 32) as u32 & 0xFF_FFFF, (value >> 56) as u8)
        } else {
            ((value >> 32) as u32, (self.reg(reg::FOG) >> 56) as u8)
        };
        let (rgbaq, st, uv) = (self.reg(reg::RGBAQ), self.reg(reg::ST), self.reg(reg::UV));
        let prim = self.reg(reg::PRIM);
        let kind = prim & 7;
        let needed = match kind {
            0 => 1,
            1 | 2 | 6 => 2,
            3..=5 => 3,
            _ => return self.log_once("primitive of type 7, which does not exist".into()),
        };
        self.queue[self.queued] = Vertex {
            x: value as i32 & 0xFFFF,
            y: (value >> 16) as i32 & 0xFFFF,
            z,
            rgba: rgbaq as u32,
            q: f32::from_bits((rgbaq >> 32) as u32),
            s: f32::from_bits(st as u32),
            t: f32::from_bits((st >> 32) as u32),
            u: (uv & 0x3FFF) as f32 / 16.0,
            v: ((uv >> 16) & 0x3FFF) as f32 / 16.0,
            fog,
        };
        self.queued += 1;
        if self.queued < needed {
            return;
        }
        if matches!(r, reg::XYZ2 | reg::XYZF2) {
            let attributes = if self.reg(reg::PRMODECONT) & 1 != 0 { prim } else { self.reg(reg::PRMODE) };
            self.log_primitive(kind, attributes);
            let q = self.queue[needed - 1].q;
            let vertices = [self.queue[0], self.queue[1], self.queue[2]];
            if self.gpu.is_some() {
                self.flush_gpu_upload();
                if let Some(gpu) = &mut self.gpu {
                    gpu.push_primitive(&self.regs, &self.mem, &self.clut, attributes, kind, vertices, q);
                }
            } else {
                let q_key = if attributes & (1 << 4) != 0 {
                    let context = ((attributes >> 9) & 1) as u8;
                    let tex1 = self.reg(reg::TEX1_1 + context);
                    let mag = tex1 & (1 << 5) != 0;
                    let min = matches!((tex1 >> 6) & 7, 1 | 3 | 5);
                    if mag == min || tex1 & 1 != 0 { 0 } else { q.to_bits() }
                } else {
                    0
                };
                let reused = self.draw_cache.as_ref().is_some_and(|&(a, qk, _)| a == attributes && qk == q_key);
                if !reused {
                    self.draw_cache = Some((attributes, q_key, Draw::new(&self.regs, attributes, q)));
                    self.draw_pushed = false;
                }
                self.draw(kind, vertices);
            }
        }
        match kind {
            2 => (self.queue[0], self.queued) = (self.queue[1], 1),
            4 => (self.queue[0], self.queue[1], self.queued) = (self.queue[1], self.queue[2], 2),
            5 => (self.queue[1], self.queued) = (self.queue[2], 2),
            _ => self.queued = 0,
        }
    }

    /// Primitives already queued keep the entries they were queued with. The
    /// new entries may come from pages being drawn into: those are drawn first.
    /// Returns `true` if CLUT entries were actually reloaded.
    fn load_clut(&mut self, tex0: u64) -> bool {
        if !self.clut.loads(tex0) {
            return false;
        }
        self.flush_gpu_upload();
        let texclut = self.reg(reg::TEXCLUT);
        let pages = Clut::pages(tex0, texclut);
        if let Some(gpu) = &mut self.gpu {
            if gpu.sync_to_mem(&self.mem, pages) {
                self.last_clut_load = None;
            }
            // Bits affecting the CLUT load: PSM (20..26), CBP (37..51), CPSM (51..55), CSM (55), CSA (56..61).
            const CLUT_LOAD_MASK: u64 = (0x3F << 20) | (0x3FFF << 37) | (0xF << 51) | (1 << 55) | (0x1F << 56);
            let csm2_reg = if tex0 & (1 << 55) != 0 { texclut } else { 0 };
            let cache_key = (tex0 & CLUT_LOAD_MASK, csm2_reg, gpu.max_page_gen(pages));
            if self.last_clut_load == Some(cache_key) {
                Arc::make_mut(&mut self.clut).update_cbp(tex0);
                return false;
            }
            gpu.invalidate_state();
            Arc::make_mut(&mut self.clut).load(&self.mem, tex0, texclut);
            self.last_clut_load = Some(cache_key);
            true
        } else {
            self.before_reading(pages);
            Arc::make_mut(&mut self.clut).load(&self.mem, tex0, texclut);
            true
        }
    }

    /// Draws first whatever draws into `pages`, and writes the uploads held
    /// for them, before they are read here.
    fn before_reading(&mut self, pages: (u32, u32)) {
        let hit = |b: &Batch| b.written.iter().any(|&w| overlaps(w, pages));
        if hit(&self.batch) {
            self.flush();
        } else if self.drawing.as_ref().is_some_and(|(_, w)| hit(&w.batch))
            || self.held.iter().any(|h| overlaps(h.to.pages, pages))
        {
            self.finish_drawing();
        }
    }

    /// Queues a primitive, drawing the batch first if the two would touch
    /// each other's texture.
    fn draw(&mut self, kind: u64, vertices: [Vertex; 3]) {
        let cached = &self.draw_cache.as_ref().expect("populated by vertex").2;
        let Some(rows) = cached.rows(kind, &vertices) else { return };
        let f = cached.footprint;
        let written = [Some(f.frame), f.depth];
        let written = written.iter().flatten();
        if f.texture.is_some_and(|t| written.clone().any(|&w| overlaps(t, w))) {
            // It samples what it draws: on one thread, in order.
            let draw = cached.clone();
            self.flush();
            written.for_each(|&w| self.changed.add(w));
            let to = Target { mem: &self.mem, clut: &self.clut, rows: Rows::ALL };
            return draw.primitive(to, kind, &vertices);
        }
        let b = &self.batch;
        if f.texture.is_some_and(|t| b.written.iter().any(|&w| overlaps(t, w)))
            || written.clone().any(|&w| b.read.iter().any(|&r| overlaps(r, w)))
        {
            self.submit();
        }
        let cached = &self.draw_cache.as_ref().expect("populated by vertex").2;
        let b = &mut self.batch;
        // Either can make an upload going on wait.
        if let Some(t) = f.texture
            && !b.read.contains(&t)
        {
            b.read.push(t);
            self.upload = Upload::Check;
        }
        for pages in written {
            if !b.written.contains(pages) {
                b.written.push(*pages);
                self.changed.add(*pages);
                self.upload = Upload::Check;
            }
        }
        for bin in &mut b.bins[rows.first as usize / BIN_ROWS..=rows.last as usize / BIN_ROWS] {
            bin.push(b.queued.len() as u32);
        }
        if !b.cluts.last().is_some_and(|c| Arc::ptr_eq(c, &self.clut)) {
            b.cluts.push(self.clut.clone());
        }
        if !self.draw_pushed {
            b.draws.push(cached.clone());
            self.draw_pushed = true;
        }
        let primitive = Queued { draw: b.draws.len() as u32 - 1, kind, vertices, clut: b.cluts.len() as u32 - 1 };
        b.queued.push(primitive);
        if b.queued.len() >= BATCH || b.read.len() + b.written.len() > 64 {
            self.submit();
        }
    }

    /// Draws the primitives that are waiting and waits for them. Whatever
    /// reads or writes local memory from outside, such as the display or a
    /// transfer, needs this first.
    pub fn flush(&mut self) {
        self.flush_gpu_upload();
        if let Some(gpu) = &mut self.gpu {
            gpu.flush();
            return;
        }
        self.submit();
        self.finish_drawing();
    }

    /// Hands the primitives waiting to the drawing threads, once they have
    /// drawn the batch before, and goes on without waiting for them.
    fn submit(&mut self) {
        if self.batch.queued.is_empty() {
            return;
        }
        self.finish_drawing();
        self.draw_pushed = false;
        let batch = std::mem::replace(&mut self.batch, self.spare.take().unwrap_or_default());
        // The fullest bins first, so that no thread is left with a big one at the end.
        let mut order: Vec<usize> = (0..BINS).filter(|&i| !batch.bins[i].is_empty()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(batch.bins[i].len()));
        let work = Arc::new(Work { mem: self.mem.clone(), batch, order, next: AtomicUsize::new(0) });
        let job = work.clone();
        self.drawing = Some((Pool::get().start(Box::new(move |_| job.draw())), work));
    }

    /// Helps the drawing threads with their batch and waits for them, then
    /// writes the uploads held for after it.
    fn finish_drawing(&mut self) {
        if let Some((running, work)) = self.drawing.take() {
            Pool::get().wait(running);
            // The threads have let go of it: its buffers serve again.
            if let Ok(Work { mut batch, order, .. }) = Arc::try_unwrap(work) {
                for i in order {
                    batch.bins[i].clear();
                }
                batch.queued.clear();
                batch.read.clear();
                batch.written.clear();
                batch.cluts.clear();
                batch.draws.clear();
                self.spare = Some(batch);
            }
        }
        for Held { mut to, data } in self.held.drain(..) {
            to.push(&self.mem, &data);
        }
        if self.upload == Upload::Hold {
            self.upload = Upload::Check;
        }
    }

    fn log_primitive(&mut self, kind: u64, attributes: u64) {
        let context = (attributes >> 9) as u8 & 1;
        let textured = attributes & (1 << 4) != 0;
        let blended = attributes & (1 << 6) != 0;
        let key = (
            kind | attributes & 0x1F8,
            if textured { self.reg(reg::TEX0_1 + context) >> 20 } else { 0 },
            if blended { self.reg(reg::ALPHA_1 + context) } else { 0 },
        );
        if self.last_prim_key == Some(key) {
            return;
        }
        self.last_prim_key = Some(key);
        if self.primitives.insert(key) {
            eprintln!("[gs] first {}", describe_primitive(kind, attributes, self));
        }
    }

    fn log_once(&mut self, message: String) {
        if !self.logged.contains(&message) {
            eprintln!("[gs] {message}");
            self.logged.insert(message);
        }
    }
}

/// The most primitives a batch holds.
const BATCH: usize = 2048;
/// A batch sorts its primitives into bins of rows, which the drawing threads
/// take one at a time.
const BIN_ROWS: usize = 4;
const BINS: usize = 2048 / BIN_ROWS;

struct Queued {
    /// Index into `Batch::draws`.
    draw: u32,
    kind: u64,
    vertices: [Vertex; 3],
    /// Which of the batch's CLUTs it draws with.
    clut: u32,
}

/// Primitives waiting to be drawn together by several threads, each taking
/// its own rows. That gives the picture drawing them one by one would, as
/// long as none samples pages another draws into: such a primitive waits
/// for the batch to be drawn first.
struct Batch {
    queued: Vec<Queued>,
    /// Indices into `queued`, in order, by the rows they can draw on.
    bins: Vec<Vec<u32>>,
    /// Pages the queued primitives sample, and pages they draw into.
    read: Vec<(u32, u32)>,
    written: Vec<(u32, u32)>,
    /// The CLUT entries the queued primitives draw with, as they were when
    /// each was queued.
    cluts: Vec<Arc<Clut>>,
    /// Unique draw states used by primitives in this batch.
    draws: Vec<Draw>,
}

/// A batch the drawing threads have.
struct Work {
    mem: Arc<LocalMemory>,
    batch: Batch,
    /// The bins with primitives, in the order the threads take them.
    order: Vec<usize>,
    next: AtomicUsize,
}

impl Work {
    fn draw(&self) {
        let b = &self.batch;
        while let Some(&i) = self.order.get(self.next.fetch_add(1, Relaxed)) {
            let first = (i * BIN_ROWS) as i32;
            let rows = Rows { first, last: first + BIN_ROWS as i32 - 1 };
            for &k in &b.bins[i] {
                let q = &b.queued[k as usize];
                let to = Target { mem: &self.mem, clut: &b.cluts[q.clut as usize], rows };
                b.draws[q.draw as usize].primitive(to, q.kind, &q.vertices);
            }
        }
    }
}

/// Whether two runs of pages, each a first page and a count, share one.
/// Local memory wraps around.
fn overlaps((a, n): (u32, u32), (b, m): (u32, u32)) -> bool {
    let p = memory::PAGES;
    n >= p || m >= p || (b + p - a % p) % p < n || (a + p - b % p) % p < m
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Upload {
    /// Something changed: see whether it has to wait.
    Check,
    Direct,
    Hold,
}

/// Upload data that `to` writes later.
struct Held {
    to: Transfer,
    data: Vec<u8>,
}

/// One bit for each page of local memory.
#[derive(Clone, Copy, Default)]
struct PageSet([u64; memory::PAGES as usize / 64]);

impl PageSet {
    const ALL: PageSet = PageSet([u64::MAX; memory::PAGES as usize / 64]);

    fn add(&mut self, run: (u32, u32)) {
        for p in Self::each(run) {
            self.0[p / 64] |= 1 << (p % 64);
        }
    }

    fn any(&self, run: (u32, u32)) -> bool {
        Self::each(run).any(|p| self.0[p / 64] & 1 << (p % 64) != 0)
    }

    /// The pages of a run, which wraps around local memory.
    fn each((first, count): (u32, u32)) -> impl Iterator<Item = usize> {
        (first..first + count.min(memory::PAGES)).map(|p| (p % memory::PAGES) as usize)
    }
}

impl Default for Batch {
    fn default() -> Self {
        Batch {
            queued: Vec::new(),
            bins: vec![Vec::new(); BINS],
            read: Vec::new(),
            written: Vec::new(),
            cluts: Vec::new(),
            draws: Vec::new(),
        }
    }
}

fn privileged_index(addr: u32) -> Option<usize> {
    let offset = (addr & 0x1FFF_FFFF).checked_sub(PRIVILEGED)?;
    let i = (offset / 16) as usize;
    (offset % 16 == 0 && i < PRIVILEGED_COUNT).then_some(i)
}

fn describe_primitive(kind: u64, attributes: u64, gs: &Gs) -> String {
    let shape = ["point", "line", "line strip", "triangle", "triangle strip", "triangle fan", "sprite"][kind as usize];
    let context = ((attributes >> 9) & 1) as u8;
    let mut parts = vec![shape.to_string()];
    if attributes & (1 << 3) != 0 {
        parts.push("gouraud".into());
    }
    if attributes & (1 << 4) != 0 {
        let tex0 = gs.reg(reg::TEX0_1 + context);
        let format = (tex0 >> 20) as u32 & 0x3F;
        let mut texture = format!("textured {}", psm::name(format));
        if matches!(format, psm::T8 | psm::T4 | psm::T8H | psm::T4HL | psm::T4HH) {
            texture += &format!(" (CLUT {})", psm::name((tex0 >> 51) as u32 & 0xF));
        }
        texture += ["", " decal", " highlight", " highlight2"][(tex0 >> 35) as usize & 3];
        texture += if attributes & (1 << 8) != 0 { " uv" } else { " stq" };
        parts.push(texture);
    }
    if attributes & (1 << 5) != 0 {
        parts.push("fogged".into());
    }
    if attributes & (1 << 6) != 0 {
        let alpha = gs.reg(reg::ALPHA_1 + context);
        let colour = |sel: u64| ["Cs", "Cd", "0", "?"][sel as usize & 3];
        let factor = ["As", "Ad", "FIX", "?"][(alpha >> 4) as usize & 3];
        parts.push(format!("blended ({}-{})*{factor}+{}", colour(alpha), colour(alpha >> 2), colour(alpha >> 6)));
    }
    if attributes & (1 << 7) != 0 {
        parts.push("antialiased".into());
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privileged_registers_by_address() {
        let mut gs = Gs::default();
        assert!(gs.write_privileged(0x1200_0090, 0x1400));
        assert!(gs.write_privileged(0xB200_00E0, 7), "uncached mirror");
        assert!(!gs.write_privileged(0x1200_00F0, 1));
        assert!(!gs.write_privileged(0x1200_0098, 1));
        assert_eq!(gs.read_privileged(0x1200_0090), Some(0x1400));
        assert_eq!(gs.privileged(0x1200_00E0), 7);
        assert!(gs.write_privileged(0x1200_1040, 1), "BUSDIR");
        assert_eq!(gs.read_privileged(0x1200_1040), Some(1));
    }

    #[test]
    fn signal_and_finish_raise_events_once() {
        let mut gs = Gs::default();
        gs.write(reg::FINISH, 0);
        gs.write(reg::SIGNAL, 0);
        assert_eq!(gs.take_events(), event::SIGNAL | event::FINISH);
        assert_eq!(gs.take_events(), 0);
    }

    #[test]
    fn hwreg_feeds_the_upload() {
        let mut gs = Gs::default();
        // 2x1 PSMCT32 at block 0, width 64, to (4, 0).
        gs.write(reg::BITBLTBUF, 1 << 48);
        gs.write(reg::TRXPOS, 4 << 32);
        gs.write(reg::TRXREG, 2 | 1 << 32);
        gs.write(reg::TRXDIR, 0);
        gs.write(reg::HWREG, 0x2222_2222_1111_1111);
        assert_eq!(gs.mem.read(psm::CT32, 0, 1, 4, 0), 0x1111_1111);
        assert_eq!(gs.mem.read(psm::CT32, 0, 1, 5, 0), 0x2222_2222);
    }

    #[test]
    fn page_runs_overlap_across_the_end_of_memory() {
        assert!(overlaps((0, 4), (3, 1)));
        assert!(!overlaps((0, 4), (4, 2)));
        assert!(overlaps((510, 4), (1, 1)), "wraps to page 1");
        assert!(!overlaps((510, 2), (0, 5)));
        assert!(overlaps((5, 1), (0, 512)), "all of memory");
    }

    #[test]
    fn uploads_into_what_is_drawn_wait_without_stopping_the_game() {
        let mut gs = Gs::default();
        let texture: u64 = 64 * 32;
        // A sprite into a 128-wide frame at page 0, sampling a PSMCT32
        // texture at page 64, handed to the drawing threads.
        gs.write(reg::FRAME_1, 2 << 16);
        gs.write(reg::ZBUF_1, 1 << 32);
        gs.write(reg::SCISSOR_1, 127 << 16 | 127 << 48);
        gs.write(reg::TEX0_1, texture | 2 << 14 | 7 << 26 | 7 << 30 | 1 << 34 | 1 << 35);
        gs.write(reg::PRMODECONT, 1);
        gs.write(reg::PRIM, 6 | 1 << 4 | 1 << 8);
        gs.write(reg::UV, 0);
        gs.write(reg::XYZ2, 0);
        gs.write(reg::UV, 256 | 256 << 16);
        gs.write(reg::XYZ2, 256 | 256 << 16);
        gs.submit();
        // A 2x1 upload into the texture.
        gs.write(reg::BITBLTBUF, (texture | 2 << 16) << 32);
        gs.write(reg::TRXPOS, 0);
        gs.write(reg::TRXREG, 2 | 1 << 32);
        gs.write(reg::TRXDIR, 0);
        gs.write(reg::HWREG, 0x2222_2222_1111_1111);
        assert!(gs.drawing.is_some(), "the game goes on");
        assert_eq!(gs.held.len(), 1);
        gs.flush();
        assert!(gs.held.is_empty());
        assert_eq!(gs.mem.read(psm::CT32, 64 * 32, 2, 1, 0), 0x2222_2222);
        assert_eq!(gs.mem.read(psm::CT32, 0, 2, 0, 0), 0, "drawn with the texture from before");
    }

    #[test]
    fn page_sets_wrap_around_the_end_of_memory() {
        let mut set = PageSet::default();
        set.add((510, 4));
        assert!(set.any((0, 1)) && set.any((511, 1)) && set.any((1, 3)));
        assert!(!set.any((2, 508)));
    }

    /// Two GSs fed the same writes: one draws in batches, the other one
    /// primitive at a time.
    struct Twins(Gs, Gs);

    impl Twins {
        fn write(&mut self, r: u8, value: u64) {
            self.0.write(r, value);
            self.1.write(r, value);
            self.1.flush();
        }

        fn sprite(&mut self, prim: u64, from: (u64, u64), to: (u64, u64), uv: (u64, u64)) {
            let xy = |x: u64, y: u64| (x * 16) | (y * 16) << 16;
            self.write(reg::PRIM, 6 | prim);
            self.write(reg::UV, xy(uv.0, uv.1));
            self.write(reg::XYZ2, xy(from.0, from.1));
            self.write(reg::UV, xy(uv.0 + to.0 - from.0, uv.1 + to.1 - from.1));
            self.write(reg::XYZ2, xy(to.0, to.1));
        }
    }

    #[test]
    fn batches_draw_what_single_primitives_do() {
        // 128x128 PSMCT32 frames A and B at pages 0 and 32, Z32 at page 16,
        // a 16x16 PSMT8 texture at page 128 and two CLUTs after it.
        const A: u64 = 2 << 16;
        const B: u64 = 32 | 2 << 16;
        const ZBUF: u64 = 16;
        const DEPTH_GREATER: u64 = 1 << 16 | 3 << 17;
        const NO_DEPTH: u64 = 1 << 16 | 1 << 17;
        const T8: u64 = 0x1000 | 2 << 14 | (psm::T8 as u64) << 20 | 4 << 26 | 4 << 30 | 1 << 34 | 1 << 61;
        // Frame A as a texture, decal.
        const FRAME_A: u64 = 2 << 14 | 7 << 26 | 7 << 30 | 1 << 34 | 1 << 35;
        const TME: u64 = 1 << 4;
        const ABE: u64 = 1 << 6;
        const FST: u64 = 1 << 8;

        let mut gs = Twins(Gs::default(), Gs::default());
        for gs in [&gs.0, &gs.1] {
            for i in 0..256 {
                gs.mem.write(psm::T8, 128 * 32, 2, i % 16, i / 16, i * 7 % 256);
                gs.mem.write(psm::CT32, 136 * 32, 1, i % 16, i / 16, i.wrapping_mul(0x0102_0305));
                gs.mem.write(psm::CT32, 137 * 32, 1, i % 16, i / 16, i.wrapping_mul(0x0503_0201));
            }
        }
        gs.write(reg::FRAME_1, A);
        gs.write(reg::ZBUF_1, ZBUF);
        gs.write(reg::SCISSOR_1, 127 << 16 | 127 << 48);
        gs.write(reg::TEST_1, DEPTH_GREATER);
        // (Cs - Cd) * As + Cd, which depends on the order pixels are drawn in.
        gs.write(reg::ALPHA_1, 1 << 2 | 1 << 6);
        gs.write(reg::TEX1_1, 1 << 5 | 1 << 6);
        gs.write(reg::PRMODECONT, 1);

        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rand = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for _ in 0..3000 {
            let (x, y, w, h) = (rand(100), rand(100), 4 + rand(24), 4 + rand(24));
            match rand(100) {
                // Sprites sampling frame A: into frame B, or into A three rows down.
                n @ 0..=3 => {
                    let (frame, to, from) = match n {
                        3 => (A, (x, y + 3), (x, y)),
                        _ => (B, (x, y), (rand(100), rand(100))),
                    };
                    gs.write(reg::FRAME_1, frame);
                    gs.write(reg::TEST_1, NO_DEPTH);
                    gs.write(reg::ZBUF_1, ZBUF | 1 << 32);
                    gs.write(reg::TEX0_1, FRAME_A);
                    gs.sprite(TME | FST, to, (to.0 + w, to.1 + h), from);
                    gs.write(reg::FRAME_1, A);
                    gs.write(reg::TEST_1, DEPTH_GREATER);
                    gs.write(reg::ZBUF_1, ZBUF);
                }
                // An upload into frame A.
                4..=6 => {
                    gs.write(reg::BITBLTBUF, 2 << 48);
                    gs.write(reg::TRXPOS, x << 32 | y << 48);
                    gs.write(reg::TRXREG, 2 | 2 << 32);
                    gs.write(reg::TRXDIR, 0);
                    gs.write(reg::HWREG, rand(u64::MAX));
                    gs.write(reg::HWREG, rand(u64::MAX));
                }
                // 4x2 pixels into the PSMT8 texture, or 2x1 into a CLUT.
                n @ 7..=10 => {
                    let (buf, size) = match n {
                        7 | 8 => (0x1000 | 2 << 16 | (psm::T8 as u64) << 24, 4 | 2 << 32),
                        _ => (((136 + rand(2)) * 32) | 1 << 16, 2 | 1 << 32),
                    };
                    gs.write(reg::BITBLTBUF, buf << 32);
                    gs.write(reg::TRXPOS, rand(12) << 32 | rand(14) << 48);
                    gs.write(reg::TRXREG, size);
                    gs.write(reg::TRXDIR, 0);
                    gs.write(reg::HWREG, rand(u64::MAX));
                }
                n => {
                    let prim = match n % 3 {
                        0 => {
                            // A CLUT load each time.
                            gs.write(reg::TEX0_1, T8 | ((136 + rand(2)) * 32) << 37);
                            TME | FST
                        }
                        1 => 1 << 3 | ABE,
                        _ => 1 << 3,
                    };
                    gs.write(reg::PRIM, 3 | prim);
                    for _ in 0..3 {
                        gs.write(reg::RGBAQ, rand(1 << 32));
                        gs.write(reg::UV, rand(256) | rand(256) << 16);
                        let (vx, vy) = ((x + w / 2) * 16 + rand(512), (y + h / 2) * 16 + rand(512));
                        gs.write(
                            reg::XYZ2,
                            vx.saturating_sub(256) | vy.saturating_sub(256) << 16 | rand(1 << 32) << 32,
                        );
                    }
                }
            }
        }

        let read = |gs: &mut Gs, format, page: u32| {
            gs.flush();
            (0..128 * 128).map(|i| gs.mem.read(format, page * 32, 2, i % 128, i / 128)).collect::<Vec<_>>()
        };
        for (name, format, page) in [("frame A", psm::CT32, 0), ("frame B", psm::CT32, 32), ("Z", psm::Z32, 16)] {
            let (batched, single) = (read(&mut gs.0, format, page), read(&mut gs.1, format, page));
            assert!(single.iter().filter(|&&p| p != 0).count() > 4000, "{name} mostly drawn");
            let differ = batched.iter().zip(&single).filter(|(a, b)| a != b).count();
            assert_eq!(differ, 0, "pixels that differ in {name}");
        }
    }

    #[test]
    fn primitive_descriptions() {
        let mut gs = Gs::default();
        gs.write(reg::TEX0_1, (psm::T8 as u64) << 20 | 1 << 35);
        gs.write(reg::ALPHA_1, 0x44);
        let sprite = 6 | 1 << 4 | 1 << 6 | 1 << 8;
        assert_eq!(
            describe_primitive(6, sprite, &gs),
            "sprite, textured PSMT8 (CLUT PSMCT32) decal uv, blended (Cs-Cd)*As+Cd"
        );
    }
}
