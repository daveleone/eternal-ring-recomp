//! Vector units.
//!
//! * **VU0** is only used in macro mode (COP2 instructions inline in EE code,
//!   about 1,700 of them). The recompiler translates those directly against
//!   `Ctx::vf`/`Ctx::vi`, so nothing lives here for VU0 yet.
//! * **VU1** runs the game's 4 microprograms, linked into the executable as
//!   `.DVP.overlay..*` sections at VU addresses 0x0000, 0x1000, 0x2000 and
//!   0x3000 (about 680 instructions in total). VIF1 loads them and their data
//!   into [`Vu1`], which decodes each instruction pair as it is loaded and
//!   interprets them when VIF1 starts one.
//! * The recompiler also turns those programs into Rust ([`Program`]): each
//!   pair becomes a call of [`Vu1::exec`] on a [`Pair`] decoded at compile
//!   time, so the compiler leaves only what the pair does. VU1 runs that code
//!   where its code memory holds the program, and interprets the rest.
//!
//! Instructions run one after the other, with no pipeline: every result is
//! there for the next instruction. The game's programs read Q, P and the clip
//! flag no sooner than the hardware latency after writing them, so this gives
//! what the PS2 gives.

mod lower;
mod upper;

use crate::gif::{Gif, Path};
use crate::gs::{self, Gs};
use std::collections::BTreeSet;
use std::sync::OnceLock;

fn gpu_vu1_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ER_GPU_VU1").is_none_or(|v| v != "0"))
}

/// In 64-bit instructions.
pub const CODE_SIZE: usize = 2048;
/// In quadwords.
pub const DATA_SIZE: usize = 1024;

/// Upper-word bits: the lower word is a value for I; the program ends after
/// the next instruction.
const I_BIT: u32 = 1 << 31;
const E_BIT: u32 = 1 << 30;
/// A program that runs longer is stopped.
pub const LIMIT: u32 = 1 << 24;
const ONE: u32 = 0x3F80_0000;

#[repr(align(16))]
#[derive(Clone, Copy)]
pub struct VuData(pub [[u32; 4]; DATA_SIZE]);

impl std::ops::Deref for VuData {
    type Target = [[u32; 4]; DATA_SIZE];
    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for VuData {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[repr(align(16))]
pub struct Vu1 {
    code: Box<[u64; CODE_SIZE]>,
    pairs: Box<[Pair; CODE_SIZE]>,
    pub data: VuData,
    vf: [[u32; 4]; 32],
    vi: [u16; 16],
    acc: [u32; 4],
    i: u32,
    q: u32,
    p: u32,
    r: u32,
    mac: u32,
    status: u32,
    clip: u32,
    /// Set by VIF1 when it starts a program, for XTOP and XITOP.
    top: u16,
    itop: u16,
    /// Where MSCNT continues: after the last program's end.
    tpc: usize,
    programs: &'static [Program],
    /// By instruction: 1 + the index in `programs` of the program with a
    /// block starting there, if code memory holds that program.
    gpu_programs: Vec<bool>,
    entries: Box<[u8; CODE_SIZE]>,
    /// Code was written since `entries` was worked out.
    stale: bool,
    logged: BTreeSet<u32>,
    kick_buf: Vec<u128>,
}

/// A VU1 program the recompiler compiled.
pub struct Program {
    /// In instructions.
    pub addr: usize,
    pub code: &'static [u64],
    /// Where `run` can start: each is the start of a block.
    pub starts: &'static [u16],
    /// Runs blocks from `pc` while each fits in the instructions left. None
    /// for programs from a gamecode library: the GPU path or the interpreter
    /// runs them.
    pub run: Option<RunFn>,
}

/// A compiled program's entry: runs blocks from `pc`, spending `left`.
pub type RunFn = fn(vu: &mut Vu1, pc: usize, left: &mut u32, gif: &mut Gif, gs: &mut Gs) -> Exit;

pub enum Exit {
    /// The program ended: MSCNT continues there.
    End(usize),
    /// The interpreter goes on from there, with no branch pending.
    Interpret(usize),
}

enum GpuVu1Outcome {
    Handled,
    Fallback(usize, usize),
}

impl Default for Vu1 {
    fn default() -> Self {
        let mut vf = [[0; 4]; 32];
        vf[0][3] = ONE;
        Vu1 {
            code: Box::new([0; CODE_SIZE]),
            pairs: (0..CODE_SIZE).map(|pc| Pair::decode(0, pc)).collect::<Box<_>>().try_into().unwrap(),
            data: VuData([[0; 4]; DATA_SIZE]),
            vf,
            vi: [0; 16],
            acc: [0; 4],
            i: 0,
            q: 0,
            p: 0,
            r: ONE,
            mac: 0,
            status: 0,
            clip: 0,
            top: 0,
            itop: 0,
            tpc: 0,
            programs: &[],
            gpu_programs: Vec::new(),
            entries: Box::new([0; CODE_SIZE]),
            stale: false,
            logged: BTreeSet::new(),
            kick_buf: Vec::new(),
        }
    }
}

/// An instruction pair, decoded when it is written, or when compiled code is.
#[derive(Debug, Clone, Copy)]
pub struct Pair {
    upper: upper::Upper,
    lower: lower::Lower,
    end: bool,
}

impl Pair {
    pub const fn decode(instr: u64, pc: usize) -> Pair {
        let (lower, upper) = (instr as u32, (instr >> 32) as u32);
        let lower = if upper & I_BIT != 0 { lower::Lower::Loi(lower) } else { lower::decode(lower, pc) };
        Pair { upper: upper::decode(upper), lower, end: upper & E_BIT != 0 }
    }
}

impl Vu1 {
    pub fn code(&self) -> &[u64; CODE_SIZE] {
        &self.code
    }

    pub fn write_code(&mut self, addr: usize, instr: u64) {
        let addr = addr % CODE_SIZE;
        self.code[addr] = instr;
        self.pairs[addr] = Pair::decode(instr, addr);
        self.stale = true;
    }

    /// Compiled programs, run where code memory holds them.
    pub fn set_programs(&mut self, programs: &'static [Program]) {
        assert!(programs.len() < usize::from(u8::MAX), "too many VU1 programs");
        // Registered code is immutable. Hash it once, then find_programs
        // verifies the entire live range after every MPG upload.
        self.gpu_programs = programs
            .iter()
            .map(|p| {
                let hash = p.code.iter().fold(0xcbf29ce484222325u64, |h, w| (h ^ w).wrapping_mul(0x100000001b3));
                matches!(
                    (p.addr, p.code.len(), hash),
                    (0, 148, 0xc0e5b9d460707af9) | (0x200, 167, 0x6609f8bdc3651c87) | (0x400, 220, 0x7f79e815dd864a5c)
                )
            })
            .collect();
        self.programs = programs;
        self.stale = true;
    }

    fn find_programs(&mut self) {
        self.stale = false;
        self.entries.fill(0);
        for (n, p) in self.programs.iter().enumerate() {
            if self.code.get(p.addr..p.addr + p.code.len()) == Some(p.code) {
                for &s in p.starts {
                    self.entries[usize::from(s)] = n as u8 + 1;
                }
            }
        }
    }

    /// Runs from `start`, in instructions, or from where the last program
    /// ended. XGKICK sends packets down GIF path 1 as they are kicked.
    pub fn run(&mut self, start: Option<u32>, top: u32, itop: u32, gif: &mut Gif, gs: &mut Gs) {
        self.top = top as u16;
        self.itop = itop as u16;
        if self.stale {
            self.find_programs();
        }
        let mut pc = start.map_or(self.tpc, |s| s as usize % CODE_SIZE);
        let stats = crate::gs::stats_enabled();
        if gs.has_gpu() && gpu_vu1_enabled() && !self.programs.is_empty() {
            match self.try_gpu_vu1(pc, gif, gs, stats) {
                GpuVu1Outcome::Handled => return,
                GpuVu1Outcome::Fallback(resume_pc, reason) => {
                    debug_assert!(reason <= 4);
                    pc = resume_pc
                }
            }
        }
        let mut branch = None;
        let mut ending = false;
        let mut left = LIMIT;
        let mut interp_insns = 0u64;
        // False for one instruction after compiled code gives up, so that the
        // interpreter gets past what stopped it.
        let mut compiled = true;
        while left > 0 {
            let program = self.entries[pc];
            let run = match program {
                0 => None,
                n => self.programs[usize::from(n - 1)].run,
            };
            if let Some(run) = run
                && compiled
                && branch.is_none()
                && !ending
            {
                match run(self, pc, &mut left, gif, gs) {
                    Exit::End(next) => {
                        self.tpc = next;
                        if stats {
                            crate::fibers::add_vu1_counts(1, interp_insns);
                        }
                        return;
                    }
                    Exit::Interpret(at) => {
                        pc = at;
                        compiled = false;
                        continue;
                    }
                }
            }
            compiled = true;
            left -= 1;
            interp_insns += 1;
            let pair = self.pairs[pc];
            let jump = self.exec(pair, gif, gs);
            let next: usize = std::mem::replace(&mut branch, jump).unwrap_or(pc + 1) % CODE_SIZE;
            if ending {
                self.tpc = next;
                if stats {
                    crate::fibers::add_vu1_counts(1, interp_insns);
                }
                return;
            }
            ending = pair.end;
            pc = next;
        }
        self.tpc = pc;
        if stats {
            crate::fibers::add_vu1_counts(1, interp_insns);
        }
        self.log_once(u32::MAX, "a program ran for 16M instructions without ending: stopped");
    }

    /// Attempts to offload Eternal Ring's `CODE_000`, `CODE_200`, or `CODE_400`
    /// vertex batch directly to the GPU `vs_vu1` vertex shader.
    fn try_gpu_vu1(&mut self, pc: usize, gif: &mut Gif, gs: &mut Gs, stats: bool) -> GpuVu1Outcome {
        if self.stale {
            self.find_programs();
        }
        let program = self.entries[pc];
        let fallback = |reason: usize, sample: u64, resume: usize| {
            if stats {
                crate::fibers::add_vu1_gpu_fallback(reason, sample);
            }
            GpuVu1Outcome::Fallback(resume, reason)
        };
        if program == 0 || !self.gpu_programs[usize::from(program - 1)] {
            return fallback(0, 0xFFFF_0000_0000 | pc as u64, pc);
        }
        let p_addr = self.programs[usize::from(program - 1)].addr;
        let (variant, stride, setup_end, preamble_limit, cont_pc) = match (p_addr, pc) {
            (0x000, 0x000) => (gs::Vu1Variant::Unlit000, 3usize, Some(0x022usize), 265usize, 0x092usize),
            (0x000, 0x022 | 0x092) => (gs::Vu1Variant::Unlit000, 3, None, 265, 0x092),
            (0x200, 0x200) => (gs::Vu1Variant::Lit200, 4, Some(0x228), 263, 0x2A5),
            (0x200, 0x228 | 0x2A5) => (gs::Vu1Variant::Lit200, 4, None, 263, 0x2A5),
            (0x400, 0x400) => (gs::Vu1Variant::PointLit400, 4, Some(0x444), 263, 0x4DA),
            (0x400, 0x444 | 0x4DA) => (gs::Vu1Variant::PointLit400, 4, None, 263, 0x4DA),
            _ => return fallback(0, (p_addr as u64) << 32 | pc as u64, pc),
        };

        // Run the tiny straight-line MSCAL set-up block on CPU so `vf` and `data[8..=11]`
        // are bit-exact with the PS2 hardware before batch dispatch (or fallback).
        let resume_pc = if let Some(batch_entry) = setup_end {
            // The verified programs start with one straight-line block.
            // Budget exactly that block so native code stops before XGKICK.
            // Library builds without native VU code interpret the same pairs.
            let mut left = (batch_entry - pc) as u32;
            let resume = match self.programs[usize::from(program - 1)].run {
                Some(run) => match run(self, pc, &mut left, gif, gs) {
                    Exit::Interpret(at) => at,
                    Exit::End(next) => {
                        self.tpc = next;
                        return GpuVu1Outcome::Handled;
                    }
                },
                None => pc,
            };
            for i in resume..batch_entry {
                self.exec(self.pairs[i], gif, gs);
            }
            batch_entry
        } else {
            pc
        };

        let top = usize::from(self.top) % DATA_SIZE;
        let tag = self.data[top];
        let n_verts = tag[0] & 0x7FFF;
        let eop = (tag[0] >> 15) & 1 != 0;
        let pre = (tag[1] >> 14) & 1 != 0;
        let prim = u64::from((tag[1] >> 15) & 0x7FF);
        let kind = prim & 7;
        let uv_mode = prim & (1 << 8) != 0;
        let flg = (tag[1] >> 26) & 3;
        let nreg = (tag[1] >> 28) & 0xF;
        let regs = u64::from(tag[2]) | (u64::from(tag[3]) << 32);
        if n_verts < 3
            || !eop
            || !pre
            || !matches!(kind, 3..=5)
            || uv_mode
            || flg != 0
            || nreg != 3
            || (regs & 0xFFF) != 0x412
        {
            return fallback(1, u64::from(tag[1]) << 32 | u64::from(tag[0]), resume_pc);
        }
        let fan_flag = (tag[3] & 1) != 0;

        let in_start = top + 1;
        let in_qwords = n_verts as usize * stride;
        let in_end = in_start + in_qwords;
        let pre_start = top + 256;
        let pre_cap = top + preamble_limit;
        if in_end > DATA_SIZE || in_end > pre_start || pre_cap > DATA_SIZE {
            return fallback(2, (top as u64) << 32 | u64::from(n_verts), resume_pc);
        }

        // Validate that the preamble at TOP+256 is a bounded, idempotent A+D GIF packet
        // ending with EOP before the junk/tag area.
        let mut cursor = pre_start;
        loop {
            if cursor >= pre_cap {
                return fallback(3, 0xC0FF_0000_0000 | (cursor - pre_start) as u64, resume_pc);
            }
            let ptag = self.data[cursor];
            let p_nloop = (ptag[0] & 0x7FFF) as usize;
            let p_eop = (ptag[0] >> 15) & 1 != 0;
            let p_flg = (ptag[1] >> 26) & 3;
            let p_nreg = match (ptag[1] >> 28) & 0xF {
                0 => 16usize,
                n => n as usize,
            };
            let p_reg0 = ptag[2] & 0xF;
            // PRE only writes the tag's PRIM field, which the batch's own tag overwrites.
            if p_flg != 0 || (p_nloop > 0 && (p_nreg != 1 || p_reg0 != 0xE)) {
                return fallback(3, u64::from(ptag[1]) << 32 | u64::from(ptag[0]), resume_pc);
            }
            let next = cursor + 1 + p_nloop;
            if next > pre_cap {
                return fallback(3, 0x0E0D_0000_0000 | p_nloop as u64, resume_pc);
            }
            for q in &self.data[(cursor + 1)..next] {
                let reg_id = (q[2] & 0xFF) as u8;
                if matches!(
                    reg_id,
                    gs::reg::XYZ2
                        | gs::reg::XYZF2
                        | gs::reg::XYZ3
                        | gs::reg::XYZF3
                        | gs::reg::TRXDIR
                        | gs::reg::HWREG
                        | gs::reg::SIGNAL
                        | gs::reg::FINISH
                ) {
                    return fallback(3, 0x0AD0_0000_0000 | u64::from(reg_id), resume_pc);
                }
            }
            cursor = next;
            if p_eop {
                break;
            }
        }
        let pre_end = cursor;

        // Only the last vertex is needed on the CPU. Convert the full
        // batch directly into the renderer's upload buffer after validation.
        let raw = &self.data[in_start..in_end];
        let vf_f4 = gpu_quad;
        let c_mat = [vf_f4(self.vf[1]), vf_f4(self.vf[2]), vf_f4(self.vf[3]), vf_f4(self.vf[4])];
        let n_mat = [vf_f4(self.vf[5]), vf_f4(self.vf[6]), vf_f4(self.vf[7])];
        let light_col = [vf_f4(self.vf[8]), vf_f4(self.vf[9]), vf_f4(self.vf[10])];
        let ambient = vf_f4(self.vf[11]);
        let point_pos = vf_f4(self.vf[12]);
        let point_col = vf_f4(self.vf[13]);
        // CODE_000 and CODE_200 reload fog from mem[20].zw every batch; CODE_400 keeps vf16.zw from MSCAL.
        let fog_src = match variant {
            gs::Vu1Variant::PointLit400 => self.vf[16],
            _ => self.data[20],
        };
        let fog_zw = [float(fog_src[2]), float(fog_src[3])];

        // Kick the validated A+D preamble through GIF Path 1 so GS state (TEX0, ALPHA, etc.) is up to date.
        self.kick_buf.clear();
        for q in &self.data[pre_start..pre_end] {
            let qw = u128::from(q[0]) | u128::from(q[1]) << 32 | u128::from(q[2]) << 64 | u128::from(q[3]) << 96;
            self.kick_buf.push(qw);
        }
        gif.write(Path::One, gs, &self.kick_buf);

        // Compute last vertex state for Q-dependent LOD, GS register parity, and CODE_600's carried `vf21`.
        let last_base = (n_verts as usize - 1) * stride;
        let p = gpu_quad(raw[last_base]);
        let clip = [
            c_mat[0][0] * p[0] + c_mat[1][0] * p[1] + c_mat[2][0] * p[2] + c_mat[3][0] * p[3],
            c_mat[0][1] * p[0] + c_mat[1][1] * p[1] + c_mat[2][1] * p[2] + c_mat[3][1] * p[3],
            c_mat[0][2] * p[0] + c_mat[1][2] * p[1] + c_mat[2][2] * p[2] + c_mat[3][2] * p[3],
            c_mat[0][3] * p[0] + c_mat[1][3] * p[1] + c_mat[2][3] * p[2] + c_mat[3][3] * p[3],
        ];
        let q_last = if clip[3].abs() > 1e-20 { 1.0 / clip[3] } else { 0.0 };
        let scr = [clip[0] * q_last, clip[1] * q_last, clip[2] * q_last];
        let fog_last = (fog_zw[0] + fog_zw[1] * q_last).clamp(0.0, 255.0);
        let ftoi4 = |v: f32| ((v * 16.0).clamp(-2_147_483_648.0, 2_147_483_520.0) as i32) as u32;
        let last_vf21 = [ftoi4(scr[0]), ftoi4(scr[1]), ftoi4(scr[2]), ftoi4(fog_last) & 0xFFFF];
        let a = gpu_quad(raw[last_base + if variant == gs::Vu1Variant::Unlit000 { 1 } else { 2 }]);
        let last_stq = (a[0] * q_last, a[1] * q_last, a[2] * q_last);
        let ftoi0_byte = |v: f32| ((v.clamp(-65536.0, 65535.0) as i32) as u32) & 0xFF;
        let last_rgba = match variant {
            gs::Vu1Variant::Unlit000 => {
                let col = gpu_quad(raw[last_base + 2]);
                ftoi0_byte(col[0]) | (ftoi0_byte(col[1]) << 8) | (ftoi0_byte(col[2]) << 16) | (ftoi0_byte(col[3]) << 24)
            }
            _ => {
                let n = gpu_quad(raw[last_base + 1]);
                let vc = gpu_quad(raw[last_base + 3]);
                let d0 = (n_mat[0][0] * n[0] + n_mat[1][0] * n[1] + n_mat[2][0] * n[2]).max(0.0);
                let d1 = (n_mat[0][1] * n[0] + n_mat[1][1] * n[1] + n_mat[2][1] * n[2]).max(0.0);
                let d2 = (n_mat[0][2] * n[0] + n_mat[1][2] * n[1] + n_mat[2][2] * n[2]).max(0.0);
                let mut rgb = [
                    (light_col[0][0] * d0 + light_col[1][0] * d1 + light_col[2][0] * d2 + ambient[0]) * vc[0],
                    (light_col[0][1] * d0 + light_col[1][1] * d1 + light_col[2][1] * d2 + ambient[1]) * vc[1],
                    (light_col[0][2] * d0 + light_col[1][2] * d1 + light_col[2][2] * d2 + ambient[2]) * vc[2],
                ];
                if variant == gs::Vu1Variant::PointLit400 {
                    let dx = p[0] - point_pos[0];
                    let dy = p[1] - point_pos[1];
                    let dz = p[2] - point_pos[2];
                    let att = 1.0 - (dx * dx + dy * dy + dz * dz).sqrt() * point_pos[3];
                    rgb[0] += (point_col[0] * att).max(0.0);
                    rgb[1] += (point_col[1] * att).max(0.0);
                    rgb[2] += (point_col[2] * att).max(0.0);
                }
                ftoi0_byte(rgb[0].min(255.0))
                    | (ftoi0_byte(rgb[1].min(255.0)) << 8)
                    | (ftoi0_byte(rgb[2].min(255.0)) << 16)
                    | (128u32 << 24)
            }
        };

        let desc = gs::Vu1BatchDesc {
            variant,
            c_mat,
            n_mat,
            light_col,
            ambient,
            point_pos,
            point_col,
            fog_zw,
            n_verts,
            fan_flag,
            q_last,
            raw_verts: raw,
        };
        if gs.draw_vu1_batch(prim, desc, last_stq, last_rgba) {
            self.vf[21] = last_vf21;
            self.tpc = cont_pc;
            if stats {
                crate::fibers::add_vu1_gpu_batch();
            }
            GpuVu1Outcome::Handled
        } else {
            fallback(4, prim, resume_pc)
        }
    }

    /// Runs one pair, and returns where its branch goes, after the delay slot.
    #[inline(always)]
    pub fn exec(&mut self, pair: Pair, gif: &mut Gif, gs: &mut Gs) -> Option<usize> {
        // Both halves read the registers as they were before the pair; when
        // both write one, the upper's result stays.
        let write = self.upper(pair.upper);
        let jump = self.lower(pair.lower, gif, gs);
        if let Some(w) = write {
            self.commit(w);
        }
        jump
    }

    /// Runs one pair whose `mac` and non-sticky `status` bits are overwritten
    /// by a later FMAC before any read, accumulating only the sticky `status`
    /// flags into `sticky`.
    #[inline(always)]
    pub fn exec_deferred(&mut self, pair: Pair, sticky: &mut StickyFlags, gif: &mut Gif, gs: &mut Gs) -> Option<usize> {
        let write = self.upper_deferred(pair.upper, sticky);
        let jump = self.lower(pair.lower, gif, gs);
        if let Some(w) = write {
            self.commit(w);
        }
        jump
    }

    /// Everything a program can change, for checking compiled programs
    /// against the interpreter.
    pub fn state(&self) -> State {
        State {
            vf: self.vf,
            vi: self.vi,
            acc: self.acc,
            i: self.i,
            q: self.q,
            p: self.p,
            r: self.r,
            mac: self.mac,
            status: self.status,
            clip: self.clip,
            tpc: self.tpc,
            data: self.data.to_vec(),
        }
    }

    pub fn set_state(&mut self, s: &State) {
        (self.vf, self.vi, self.acc) = (s.vf, s.vi, s.acc);
        (self.i, self.q, self.p, self.r) = (s.i, s.q, s.p, s.r);
        (self.mac, self.status, self.clip, self.tpc) = (s.mac, s.status, s.clip, s.tpc);
        self.data.copy_from_slice(&s.data);
    }

    fn log_once(&mut self, key: u32, message: &str) {
        if self.logged.insert(key) {
            eprintln!("[vu1] {message}");
        }
    }

    #[cold]
    fn invalid(&mut self, key: u32, half: &str, w: u32) {
        self.log_once(key, &format!("{half} instruction 0x{w:08X} does not exist: skipped"));
    }

    #[inline(always)]
    fn vi(&self, r: u8) -> u16 {
        self.vi[usize::from(r & 0xF)]
    }

    #[inline(always)]
    fn set_vi(&mut self, r: u8, value: u16) {
        if r & 0xF != 0 {
            self.vi[usize::from(r & 0xF)] = value;
        }
    }

    #[inline(always)]
    fn vf(&self, r: u8) -> [u32; 4] {
        self.vf[usize::from(r & 31)]
    }

    /// One field of a VF register: x is 0.
    #[inline(always)]
    fn element(&self, r: u8, field: u8) -> u32 {
        self.vf(r)[usize::from(field & 3)]
    }

    #[inline(always)]
    fn set_vf(&mut self, r: u8, dest: u32, value: [u32; 4]) {
        if r != 0 {
            set(&mut self.vf[usize::from(r & 31)], dest, value);
        }
    }

    #[inline(always)]
    fn load(&self, addr: u16) -> [u32; 4] {
        self.data[addr as usize % DATA_SIZE]
    }

    #[inline(always)]
    fn store(&mut self, addr: u16, dest: u32, value: [u32; 4]) {
        set(&mut self.data[addr as usize % DATA_SIZE], dest, value);
    }

    /// Sends the packet at `addr`, tag after tag, up to the one with EOP.
    fn xgkick(&mut self, addr: u16, gif: &mut Gif, gs: &mut Gs) {
        let quad =
            |q: [u32; 4]| u128::from(q[0]) | u128::from(q[1]) << 32 | u128::from(q[2]) << 64 | u128::from(q[3]) << 96;
        let start = addr as usize % DATA_SIZE;
        let mut at = start;
        let mut total = 0usize;
        loop {
            let tag = quad(self.data[at % DATA_SIZE]) as u64;
            let nloop = (tag & 0x7FFF) as usize;
            let nreg = match (tag >> 60) as usize {
                0 => 16,
                n => n,
            };
            let len = match (tag >> 58) & 3 {
                0 => nloop * nreg,
                1 => (nloop * nreg).div_ceil(2),
                _ => nloop,
            };
            let step = len + 1;
            at += step;
            total += step;
            if tag & (1 << 15) != 0 {
                break;
            }
            if total > DATA_SIZE {
                self.log_once(u32::MAX - 1, "XGKICK: a packet longer than VU1 memory, cut short");
                break;
            }
        }
        let t0 = crate::gs::stats_enabled().then(std::time::Instant::now);
        #[cfg(target_endian = "little")]
        if start + total <= DATA_SIZE {
            // SAFETY: `VuData` is `#[repr(align(16))]` holding `[[u32; 4]; DATA_SIZE]`,
            // which has identical layout and alignment to `[u128; DATA_SIZE]` on little-endian.
            let slice = unsafe { std::slice::from_raw_parts(self.data.0.as_ptr().add(start).cast::<u128>(), total) };
            gif.write(Path::One, gs, slice);
            if let Some(t0) = t0 {
                crate::fibers::add_xgkick_ns(t0.elapsed().as_nanos() as u64);
            }
            return;
        }
        let mut packet = std::mem::take(&mut self.kick_buf);
        packet.clear();
        packet.extend((start..start + total).map(|a| quad(self.data[a % DATA_SIZE])));
        gif.write(Path::One, gs, &packet);
        self.kick_buf = packet;
        if let Some(t0) = t0 {
            crate::fibers::add_xgkick_ns(t0.elapsed().as_nanos() as u64);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub vf: [[u32; 4]; 32],
    pub vi: [u16; 16],
    pub acc: [u32; 4],
    pub i: u32,
    pub q: u32,
    pub p: u32,
    pub r: u32,
    pub mac: u32,
    pub status: u32,
    pub clip: u32,
    pub tpc: usize,
    pub data: Vec<[u32; 4]>,
}

/// Writes the fields `dest` selects: x is bit 3, w bit 0.
#[inline(always)]
fn set(to: &mut [u32; 4], dest: u32, value: [u32; 4]) {
    if dest == 0xF {
        *to = value;
        return;
    }
    if dest == 0 {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::*;
        // SAFETY: SSE2 is guaranteed on x86_64. Using a 16-byte masked blend keeps all
        // VF/ACC accesses uniform 16-byte XMM operations, avoiding partial-store stalls.
        unsafe {
            let m = _mm_set_epi32(
                if dest & 1 != 0 { -1 } else { 0 },
                if dest & 2 != 0 { -1 } else { 0 },
                if dest & 4 != 0 { -1 } else { 0 },
                if dest & 8 != 0 { -1 } else { 0 },
            );
            let old = _mm_loadu_si128(to.as_ptr().cast::<__m128i>());
            let new = _mm_loadu_si128(value.as_ptr().cast::<__m128i>());
            let blended = _mm_or_si128(_mm_and_si128(new, m), _mm_andnot_si128(m, old));
            _mm_storeu_si128(to.as_mut_ptr().cast::<__m128i>(), blended);
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        if dest & 8 != 0 {
            to[0] = value[0];
        }
        if dest & 4 != 0 {
            to[1] = value[1];
        }
        if dest & 2 != 0 {
            to[2] = value[2];
        }
        if dest & 1 != 0 {
            to[3] = value[3];
        }
    }
}

/// A 5-bit register field.
const fn reg(w: u32, at: u32) -> usize {
    ((w >> at) & 0x1F) as usize
}

/// The dest field, xyzw in bits 24 to 21.
const fn dest(w: u32) -> u32 {
    (w >> 21) & 0xF
}

/// All ones where `b` holds, for selects without branches that work on the
/// four fields at once.
#[inline(always)]
fn mask(b: bool) -> u32 {
    0u32.wrapping_sub(u32::from(b))
}

const SIGN: u32 = 0x8000_0000;

/// Reverses the 4 bits of `_mm_movemask_ps` so lane 0 (X) lands in bit 3 and lane 3 (W) in bit 0.
#[cfg(target_arch = "x86_64")]
const REV4: [u32; 16] = [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15];

/// A VU float as an `f32`: no denormals, and exponent 255 is a number,
/// read here as the largest `f32`.
#[inline(always)]
fn float(x: u32) -> f32 {
    let exp = x & 0x7F80_0000;
    let (zero, huge) = (mask(exp == 0), mask(exp == 0x7F80_0000));
    f32::from_bits(x & (!(zero | huge) | SIGN) | 0x7F7F_FFFF & huge)
}

#[inline]
pub(crate) fn gpu_quad(bits: [u32; 4]) -> [f32; 4] {
    #[cfg(target_arch = "x86_64")]
    {
        bytemuck::cast(load_vu_f32x4(bits))
    }
    #[cfg(not(target_arch = "x86_64"))]
    bits.map(float)
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(super) fn load_vu_f32x4(v: [u32; 4]) -> std::arch::x86_64::__m128 {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is guaranteed on x86_64.
    unsafe {
        let bits = _mm_loadu_si128(v.as_ptr().cast::<__m128i>());
        let exp_mask = _mm_set1_epi32(0x7F80_0000u32 as i32);
        let sign_mask = _mm_set1_epi32(SIGN as i32);
        let max_f32 = _mm_set1_epi32(0x7F7F_FFFFu32 as i32);
        let exp = _mm_and_si128(bits, exp_mask);
        let zero = _mm_cmpeq_epi32(exp, _mm_setzero_si128());
        let huge = _mm_cmpeq_epi32(exp, exp_mask);
        let keep = _mm_andnot_si128(_mm_or_si128(zero, huge), bits);
        let clamped = _mm_or_si128(_mm_or_si128(keep, _mm_and_si128(bits, sign_mask)), _mm_and_si128(huge, max_f32));
        _mm_castsi128_ps(clamped)
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(super) fn store_vu_results_sse2(r: std::arch::x86_64::__m128) -> ([u32; 4], u32) {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is guaranteed on x86_64.
    unsafe {
        let bits = _mm_castps_si128(r);
        let exp_mask = _mm_set1_epi32(0x7F80_0000u32 as i32);
        let sign_mask = _mm_set1_epi32(SIGN as i32);
        let max_vu = _mm_set1_epi32(0x7FFF_FFFFu32 as i32);
        let mant_mask = _mm_set1_epi32(0x007F_FFFFu32 as i32);
        let zero_vec = _mm_setzero_si128();

        let exp = _mm_and_si128(bits, exp_mask);
        let zero = _mm_cmpeq_epi32(exp, zero_vec);
        let over = _mm_cmpeq_epi32(exp, exp_mask);
        let keep = _mm_andnot_si128(_mm_or_si128(zero, over), bits);
        let val = _mm_or_si128(_mm_or_si128(keep, _mm_and_si128(bits, sign_mask)), _mm_and_si128(over, max_vu));
        let mant_eq_zero = _mm_cmpeq_epi32(_mm_and_si128(bits, mant_mask), zero_vec);
        let under = _mm_andnot_si128(mant_eq_zero, zero);

        let mut out = [0u32; 4];
        _mm_storeu_si128(out.as_mut_ptr().cast::<__m128i>(), val);
        let z_bits = REV4[_mm_movemask_ps(_mm_castsi128_ps(zero)) as usize];
        let s_bits = REV4[_mm_movemask_ps(r) as usize];
        let u_bits = REV4[_mm_movemask_ps(_mm_castsi128_ps(under)) as usize];
        let o_bits = REV4[_mm_movemask_ps(_mm_castsi128_ps(over)) as usize];
        (out, z_bits | (s_bits << 4) | (u_bits << 8) | (o_bits << 12))
    }
}

/// Deferred sticky FMAC status flags (`ZS | SS | US | OS`) accumulated across
/// straight-line FMAC instructions whose `mac` and non-sticky `status` bits are
/// overwritten before being read.
#[derive(Clone, Copy)]
pub struct StickyFlags {
    #[cfg(target_arch = "x86_64")]
    z: std::arch::x86_64::__m128i,
    #[cfg(target_arch = "x86_64")]
    s: std::arch::x86_64::__m128i,
    #[cfg(target_arch = "x86_64")]
    u: std::arch::x86_64::__m128i,
    #[cfg(target_arch = "x86_64")]
    o: std::arch::x86_64::__m128i,
    #[cfg(not(target_arch = "x86_64"))]
    pub(super) bits: u32,
}

impl Default for StickyFlags {
    #[inline(always)]
    fn default() -> Self {
        Self::new()
    }
}

impl StickyFlags {
    #[inline(always)]
    pub fn new() -> Self {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: SSE2 is guaranteed on x86_64.
        unsafe {
            let z = std::arch::x86_64::_mm_setzero_si128();
            Self { z, s: z, u: z, o: z }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            Self { bits: 0 }
        }
    }

    #[inline(always)]
    pub fn flush(&mut self, vu: &mut Vu1) {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: SSE2 is guaranteed on x86_64.
        unsafe {
            use std::arch::x86_64::*;
            let z = u32::from(_mm_movemask_ps(_mm_castsi128_ps(self.z)) != 0);
            let s = u32::from(_mm_movemask_ps(_mm_castsi128_ps(self.s)) != 0);
            let u = u32::from(_mm_movemask_ps(_mm_castsi128_ps(self.u)) != 0);
            let o = u32::from(_mm_movemask_ps(_mm_castsi128_ps(self.o)) != 0);
            vu.status |= (z | (s << 1) | (u << 2) | (o << 3)) << 6;
            *self = Self::new();
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            vu.status |= self.bits << 6;
            self.bits = 0;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(super) fn store_vu_results_sse2_deferred(
    r: std::arch::x86_64::__m128,
    dest: u32,
    sticky: &mut StickyFlags,
) -> [u32; 4] {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is guaranteed on x86_64.
    unsafe {
        let bits = _mm_castps_si128(r);
        let exp_mask = _mm_set1_epi32(0x7F80_0000u32 as i32);
        let sign_mask = _mm_set1_epi32(SIGN as i32);
        let max_vu = _mm_set1_epi32(0x7FFF_FFFFu32 as i32);
        let mant_mask = _mm_set1_epi32(0x007F_FFFFu32 as i32);
        let zero_vec = _mm_setzero_si128();

        let exp = _mm_and_si128(bits, exp_mask);
        let zero = _mm_cmpeq_epi32(exp, zero_vec);
        let over = _mm_cmpeq_epi32(exp, exp_mask);
        let keep = _mm_andnot_si128(_mm_or_si128(zero, over), bits);
        let val = _mm_or_si128(_mm_or_si128(keep, _mm_and_si128(bits, sign_mask)), _mm_and_si128(over, max_vu));
        let mant_eq_zero = _mm_cmpeq_epi32(_mm_and_si128(bits, mant_mask), zero_vec);
        let under = _mm_andnot_si128(mant_eq_zero, zero);

        if dest == 0xF {
            sticky.z = _mm_or_si128(sticky.z, zero);
            sticky.s = _mm_or_si128(sticky.s, bits);
            sticky.u = _mm_or_si128(sticky.u, under);
            sticky.o = _mm_or_si128(sticky.o, over);
        } else if dest != 0 {
            let dm = _mm_set_epi32(
                if dest & 1 != 0 { -1 } else { 0 },
                if dest & 2 != 0 { -1 } else { 0 },
                if dest & 4 != 0 { -1 } else { 0 },
                if dest & 8 != 0 { -1 } else { 0 },
            );
            sticky.z = _mm_or_si128(sticky.z, _mm_and_si128(zero, dm));
            sticky.s = _mm_or_si128(sticky.s, _mm_and_si128(bits, dm));
            sticky.u = _mm_or_si128(sticky.u, _mm_and_si128(under, dm));
            sticky.o = _mm_or_si128(sticky.o, _mm_and_si128(over, dm));
        }

        let mut out = [0u32; 4];
        _mm_storeu_si128(out.as_mut_ptr().cast::<__m128i>(), val);
        out
    }
}

/// `f32` results as VU floats, with their MAC flags: zero in bits 3 to 0
/// for fields x to w, then sign, underflow and overflow 4, 8 and 12 bits up.
#[cfg(any(test, not(target_arch = "x86_64")))]
#[inline(always)]
fn results(r: [f32; 4]) -> ([u32; 4], u32) {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 is guaranteed on x86_64.
        unsafe { store_vu_results_sse2(std::arch::x86_64::_mm_loadu_ps(r.as_ptr())) }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let bits = r.map(f32::to_bits);
        let exp = bits.map(|b| b & 0x7F80_0000);
        let (zero, over) = (exp.map(|e| mask(e == 0)), exp.map(|e| mask(e == 0x7F80_0000)));
        let value = std::array::from_fn(|k| bits[k] & (!(zero[k] | over[k]) | SIGN) | 0x7FFF_FFFF & over[k]);
        let under: [u32; 4] = std::array::from_fn(|k| zero[k] & mask(bits[k] & 0x7F_FFFF != 0));
        (value, top_bits(zero) | top_bits(bits) << 4 | top_bits(under) << 8 | top_bits(over) << 12)
    }
}

/// Each field's top bit: x in bit 3, w in bit 0.
#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
fn top_bits(m: [u32; 4]) -> u32 {
    (m[0] >> 31) << 3 | (m[1] >> 31) << 2 | (m[2] >> 31) << 1 | m[3] >> 31
}

/// One result, for the instructions that work on a single field.
#[inline(always)]
fn result(r: f32) -> u32 {
    let bits = r.to_bits();
    let exp = bits & 0x7F80_0000;
    let zero = mask(exp == 0);
    let over = mask(exp == 0x7F80_0000);
    bits & (!(zero | over) | SIGN) | 0x7FFF_FFFF & over
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires ER_SLUS pointing at the original SLUS_200.15 executable"]
    fn gpu_matches_disc_programs() {
        let elf = std::fs::read(std::env::var_os("ER_SLUS").unwrap()).unwrap();
        let mut gif = Gif::default();
        let mut gs = Gs::default();
        for (addr, entry, offset, len) in
            [(0, 0x22, 2442272, 148), (0x200, 0x228, 2440880, 167), (0x400, 0x444, 2439072, 220)]
        {
            let code: Vec<_> =
                elf[offset..offset + len * 8].as_chunks::<8>().0.iter().copied().map(u64::from_le_bytes).collect();
            let mut vu = Vu1::default();
            for (i, &word) in code.iter().enumerate() {
                vu.write_code(addr + i, word);
            }
            vu.set_programs(Box::leak(Box::new([Program {
                addr,
                code: code.leak(),
                starts: Box::leak(Box::new([entry as u16])),
                run: None,
            }])));
            assert!(matches!(vu.try_gpu_vu1(entry, &mut gif, &mut gs, false), GpuVu1Outcome::Fallback(_, 1)));
            vu.write_code(addr + len - 1, vu.code[addr + len - 1] ^ 1);
            assert!(matches!(vu.try_gpu_vu1(entry, &mut gif, &mut gs, false), GpuVu1Outcome::Fallback(_, 0)));
        }
    }
    #[test]
    fn gpu_requires_verified_code_and_valid_packets() {
        static PROGRAMS: [Program; 1] = [Program { addr: 0, code: &[0; 148], starts: &[0x22], run: None }];
        let mut vu = Vu1::default();
        vu.set_programs(&PROGRAMS);
        let mut gif = Gif::default();
        let mut gs = Gs::default();
        let mut reason = |vu: &mut Vu1| match vu.try_gpu_vu1(0x22, &mut gif, &mut gs, false) {
            GpuVu1Outcome::Fallback(0x22, r) => r,
            _ => panic!("expected batch fallback"),
        };
        assert_eq!(reason(&mut vu), 0);
        // Stand in for a trusted registration without embedding game code.
        vu.gpu_programs[0] = true;
        assert_eq!(reason(&mut vu), 1);
        vu.data[0] = [0x8000 | 100, 3 << 28 | 3 << 15 | 1 << 14, 0x412, 0];
        assert_eq!(reason(&mut vu), 2);
        vu.data[0][0] = 0x8003;
        assert_eq!(reason(&mut vu), 3);
        vu.write_code(100, 1);
        assert_eq!(reason(&mut vu), 0);
        vu.write_code(100, 0);
        assert_eq!(reason(&mut vu), 3);
    }

    /// Assembles instruction pairs at `at`, ending the last one.
    pub(super) fn program(vu: &mut Vu1, at: usize, pairs: &[(u32, u32)]) {
        for (k, &(upper, lower)) in pairs.iter().enumerate() {
            let e = if k + 1 == pairs.len() { E_BIT } else { 0 };
            vu.write_code(at + k, u64::from(lower) | u64::from(upper | e) << 32);
        }
    }

    pub(super) fn run(vu: &mut Vu1, start: u32) {
        vu.run(Some(start), 0, 0, &mut Gif::default(), &mut Gs::default());
    }

    pub(super) fn f(x: f32) -> u32 {
        x.to_bits()
    }

    pub(super) const NOP: u32 = 0x2FF;
    pub(super) const LNOP: u32 = 0x8000_033C;

    #[test]
    fn vu_floats_have_no_infinities_or_denormals() {
        assert_eq!(float(0x7F80_0000), f32::MAX);
        assert_eq!(float(0xFFFF_FFFF), -f32::MAX);
        assert_eq!(float(1), 0.0);
        let flags = |r: f32| results([r, 0.0, 0.0, 0.0]).1 & 0x8888;
        assert_eq!((result(f32::INFINITY), flags(f32::INFINITY)), (0x7FFF_FFFF, 0x8000));
        assert_eq!((result(-1e-40), flags(-1e-40)), (0x8000_0000, 0x888));
        assert_eq!((result(-0.0), flags(-0.0)), (0x8000_0000, 0x88));
        assert_eq!((result(2.0), flags(2.0)), (f(2.0), 0));
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn sse2_vu_float_load_and_store_match_scalar_bit_for_bit() {
        let scalar_results = |r: [f32; 4]| -> ([u32; 4], u32) {
            let top = |m: [u32; 4]| (m[0] >> 31) << 3 | (m[1] >> 31) << 2 | (m[2] >> 31) << 1 | m[3] >> 31;
            let bits = r.map(f32::to_bits);
            let exp = bits.map(|b| b & 0x7F80_0000);
            let (zero, over) = (exp.map(|e| mask(e == 0)), exp.map(|e| mask(e == 0x7F80_0000)));
            let value = std::array::from_fn(|k| bits[k] & (!(zero[k] | over[k]) | SIGN) | 0x7FFF_FFFF & over[k]);
            let under: [u32; 4] = std::array::from_fn(|k| zero[k] & mask(bits[k] & 0x7F_FFFF != 0));
            (value, top(zero) | top(bits) << 4 | top(under) << 8 | top(over) << 12)
        };
        let raw_cases: &[u32] = &[
            0x0000_0000,
            0x8000_0000,
            0x0000_0001,
            0x8000_0001,
            0x007F_FFFF,
            0x807F_FFFF,
            0x0080_0000,
            0x3F80_0000,
            0xBF80_0000,
            0x7F7F_FFFF,
            0xFF7F_FFFF,
            0x7F80_0000,
            0xFF80_0000,
            0x7FFF_FFFF,
            0xFFFF_FFFF,
        ];
        for i in 0..raw_cases.len() {
            let v = [
                raw_cases[i],
                raw_cases[(i + 3) % raw_cases.len()],
                raw_cases[(i + 7) % raw_cases.len()],
                raw_cases[(i + 11) % raw_cases.len()],
            ];
            let simd = load_vu_f32x4(v);
            let mut got_load = [0.0f32; 4];
            // SAFETY: SSE2 is guaranteed on x86_64.
            unsafe { std::arch::x86_64::_mm_storeu_ps(got_load.as_mut_ptr(), simd) };
            let want_load = v.map(float);
            assert_eq!(got_load.map(f32::to_bits), want_load.map(f32::to_bits), "load mismatch for {v:08X?}");

            let f32_v = v.map(f32::from_bits);
            assert_eq!(results(f32_v), scalar_results(f32_v), "store mismatch for {v:08X?}");
        }
    }

    #[test]
    fn the_instruction_after_the_end_runs_and_mscnt_continues_after_it() {
        let mut vu = Vu1::default();
        // IADDIU vi1, vi0, 1 with E; IADDIU vi2, vi0, 2; then IADDIU vi3, vi0, 3 with E; NOP.
        let iaddiu = |t: u32, imm: u32| 0x1000_0000 | t << 16 | imm;
        vu.write_code(0, u64::from(iaddiu(1, 1)) | u64::from(NOP | E_BIT) << 32);
        vu.write_code(1, u64::from(iaddiu(2, 2)) | u64::from(NOP) << 32);
        vu.write_code(2, u64::from(iaddiu(3, 3)) | u64::from(NOP | E_BIT) << 32);
        vu.write_code(3, u64::from(LNOP) | u64::from(NOP) << 32);
        run(&mut vu, 0);
        assert_eq!(vu.vi[1..4], [1, 2, 0]);
        vu.run(None, 0, 0, &mut Gif::default(), &mut Gs::default());
        assert_eq!(vu.vi[3], 3);
        assert_eq!(vu.tpc, 4);
    }

    #[test]
    fn code_written_over_runs_as_written() {
        let mut vu = Vu1::default();
        let iaddiu = |imm: u32| u64::from(0x1001_0000 | imm) | u64::from(NOP | E_BIT) << 32;
        vu.write_code(0, iaddiu(1));
        run(&mut vu, 0);
        vu.write_code(0, iaddiu(7));
        run(&mut vu, 0);
        assert_eq!(vu.vi[1], 7);
    }

    #[test]
    fn upper_sees_i_from_before_its_own_loi() {
        let mut vu = Vu1::default();
        // ADDi.x vf1, vf0, I with LOI 2.0, twice.
        let addi = 0x0100_0022 | 1 << 6 | I_BIT;
        vu.write_code(0, u64::from(f(5.0)) | u64::from(NOP | I_BIT) << 32);
        vu.write_code(1, u64::from(f(2.0)) | u64::from(addi) << 32);
        vu.write_code(2, u64::from(f(3.0)) | u64::from(addi | E_BIT) << 32);
        vu.write_code(3, u64::from(LNOP) | u64::from(NOP) << 32);
        run(&mut vu, 0);
        assert_eq!(vu.vf[1][0], f(2.0));
        assert_eq!(vu.i, f(3.0));
    }

    #[test]
    fn xgkick_sends_tags_until_eop() {
        use crate::gs::reg;
        let mut vu = Vu1::default();
        // A PACKED tag with one A+D (FOG = 7), then an EOP tag with one more (FOG = 9).
        vu.data[0x10] = [1, 1 << 28, 0xE, 0];
        vu.data[0x11] = [0, 7 << 24, u32::from(reg::FOG), 0];
        vu.data[0x12] = [1 | 1 << 15, 1 << 28, 0xE, 0];
        vu.data[0x13] = [0, 9 << 24, u32::from(reg::FOG), 0];
        let mut gs = Gs::default();
        vu.xgkick(0x10, &mut Gif::default(), &mut gs);
        assert_eq!(gs.reg(reg::FOG), 9 << 56);
    }
}
