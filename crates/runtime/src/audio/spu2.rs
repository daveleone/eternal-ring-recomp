//! The SPU2: two cores of 24 voices each, playing ADPCM out of 2 MB of sound
//! RAM at 48 kHz with per-core hardware reverb. Core 0 mixes into core 1's
//! external input, and what core 1 mixes is what the console plays; see
//! [`Spu2::step_sample`].
//!
//! Registers are kept as they were written, a halfword at a time, so reads
//! see what was written to them even for unemulated fields such as SPDIF
//! control. What the hardware moves on its own, a voice's position and
//! envelope or a core's status, is read back from the state here instead.

use super::adpcm::{self, Decoder};
use super::envelope::{Adsr, Volume};
use super::reverb::Reverb;
use std::collections::VecDeque;
use std::fmt;

/// The rate the SPU2 plays at.
pub const SAMPLE_RATE: u32 = 48_000;
/// Sound RAM, in bytes; it is addressed as halfwords.
pub const RAM_SIZE: usize = 2 << 20;

const HALFWORDS: usize = RAM_SIZE / 2;
/// Addresses are 20 bits, counting halfwords.
const ADDR_MASK: u32 = HALFWORDS as u32 - 1;
/// A block of sample data, in halfwords.
const BLOCK: u32 = adpcm::BLOCK_BYTES as u32 / 2;
const VOICES: usize = 24;
/// The registers at 0x1F90_0000 to 0x1F90_07FF, as halfwords.
const REGS: usize = 0x400;
/// Core 1's registers are this far past core 0's.
const CORE: u32 = 0x400;

/// Voice registers: 24 sets of eight, from a core's base.
const VOICE: u32 = 0x000;
const VOICE_REGS: u32 = 0x10;
const VOICE_END: u32 = VOICE + VOICES as u32 * VOICE_REGS - 1;
const VOL_L: u32 = 0x0;
const VOL_R: u32 = 0x2;
const PITCH: u32 = 0x4;
const ADSR1: u32 = 0x6;
const ADSR2: u32 = 0x8;
const ENVX: u32 = 0xA;
const VOLXL: u32 = 0xC;
const VOLXR: u32 = 0xE;
/// Which voices do what, how the core mixes, and the address it watches.
const PMON: u32 = 0x180;
const NON: u32 = 0x184;
const VMIXL: u32 = 0x188;
const VMIXEL: u32 = 0x18C;
const VMIXR: u32 = 0x190;
const VMIXER: u32 = 0x194;
const MMIX: u32 = 0x198;
const ATTR: u32 = 0x19A;
const IRQA: u32 = 0x19C;
/// Keying voices on and off, and transfers to and from sound RAM.
const KON: u32 = 0x1A0;
const KON_HIGH: u32 = 0x1A2;
const KOFF: u32 = 0x1A4;
const KOFF_HIGH: u32 = 0x1A6;
const TSA: u32 = 0x1A8;
const TSA_LOW: u32 = 0x1AA;
const DATA: u32 = 0x1AC;
const ADMA: u32 = 0x1B0;
/// Voice addresses: 24 sets of three, each a high word then a low word.
const VOICE_ADDR: u32 = 0x1C0;
const VOICE_ADDRS: u32 = 0xC;
const VOICE_ADDR_END: u32 = VOICE_ADDR + VOICES as u32 * VOICE_ADDRS - 1;
const SSA: u32 = 0x0;
const LSA: u32 = 0x4;
/// Reverb work-area and delay-line address registers.
const REVERB_START: u32 = 0x2E0;
const REVERB_END: u32 = 0x33C;
/// Which voices have played to the end of their data, and the core's status.
const ENDX: u32 = 0x340;
const ENDX_HIGH: u32 = 0x342;
const STATX: u32 = 0x344;

/// Core 0 volumes (0x760..0x773) and reverb coefficients (0x774..0x787),
/// followed by core 1's 0x28 bytes further on (0x788..0x7AF).
const GLOBALS: u32 = 0x760;
const GLOBAL_REGS: u32 = 0x28;
const REVERB_COEFS: u32 = 0x14;
const MVOLL: u32 = 0x00;
const MVOLR: u32 = 0x02;
const EVOLL: u32 = 0x04;
const AVOLL: u32 = 0x08;
const BVOLL: u32 = 0x0C;
const MVOLXL: u32 = 0x10;
const MVOLXR: u32 = 0x12;
/// Which cores have an interrupt pending, in bits 2 and 3.
const IRQINFO: u32 = 0x7C0;

/// ATTR: the core interrupts at IRQA, writes reverb to RAM, and is not muted.
const IRQ_ENABLE: u16 = 1 << 6;
const REVERB_WRITE: u16 = 1 << 7;
const UNMUTE: u16 = 1 << 14;
/// STATX: the core's DMA transfer has ended. Its low bits mirror ATTR's.
const DMA_DONE: u16 = 0x80;
const STATUS_ATTR: u16 = 0x3F;
/// MMIX: the dry and wet gates for voices, sound data input, and the other
/// core; each is the left channel's, with the right channel's next to it.
const DRY_VOICES: u16 = 0x800;
const WET_VOICES: u16 = 0x200;
const DRY_INPUT: u16 = 0x080;
const WET_INPUT: u16 = 0x020;
const DRY_EXTERNAL: u16 = 0x008;
const WET_EXTERNAL: u16 = 0x002;

/// Samples in each half of an auto-DMA block.
const ADMA_HALF: usize = 256;

pub struct Spu2 {
    ram: Box<[u16]>,
    regs: Box<[u16]>,
    cores: [Core; 2],
    irq: bool,
    /// Loudest output sample since the last [`Spu2::debug_summary`].
    peak: u16,
}

#[derive(Debug, Default)]
struct Core {
    voices: [Voice; VOICES],
    mvol: [Volume; 2],
    reverb: Reverb,
    noise: Noise,
    input: Input,
    /// Voices that have played a block flagged as the end of their data.
    endx: u32,
    /// Voices to key on and off at the next sample.
    kon: u32,
    koff: u32,
    /// Where the next halfword transferred goes, from TSA.
    transfer: u32,
    /// The transfer the IOP last started has ended.
    dma_done: bool,
}

#[derive(Debug, Default)]
struct Voice {
    vol: [Volume; 2],
    adsr: Adsr,
    decoder: Decoder,
    /// Where the voice starts, where it loops back to, and the block it
    /// decodes next, in halfwords.
    ssa: u32,
    lsa: u32,
    nax: u32,
    /// The game set the loop address itself, so the data does not.
    loop_set: bool,
    /// The block being played, its loop flags, and the sample in it the
    /// voice has reached.
    block: [i16; adpcm::BLOCK_SAMPLES],
    flags: u8,
    index: usize,
    /// The four samples the filter interpolates between, oldest first, and
    /// how far past the second of them the voice is, in 4096ths.
    taps: [i16; 4],
    phase: u32,
    /// What it last put out, which the voice after it modulates its pitch by.
    out: i32,
}

/// What one of a voice's samples came to.
struct Step {
    /// Scaled by the envelope and the voice's volumes, left and right.
    mix: [i32; 2],
    /// Scaled by the envelope alone, which modulates the voice after it.
    out: i32,
    /// It played a block flagged as the end of its data.
    ended: bool,
    /// The block it moved on to, which a core may watch for.
    block: Option<u32>,
}

/// A core's noise source: a shift register, clocked by ATTR's noise clock.
#[derive(Debug, Default)]
struct Noise {
    level: u16,
    timer: i32,
}

/// What the IOP sends a core in auto-DMA, in blocks of [`ADMA_HALF`] left
/// samples followed by as many right ones.
#[derive(Debug, Default)]
struct Input {
    /// Bytes of a half block that has not all arrived yet.
    partial: Vec<u8>,
    /// A left half waiting for the right half to go with it.
    left: Vec<i16>,
    samples: VecDeque<[i16; 2]>,
}

impl Default for Spu2 {
    fn default() -> Self {
        Spu2 {
            ram: vec![0; HALFWORDS].into_boxed_slice(),
            regs: vec![0; REGS].into_boxed_slice(),
            cores: Default::default(),
            irq: false,
            peak: 0,
        }
    }
}

impl fmt::Debug for Spu2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Spu2").field("cores", &self.cores).field("irq", &self.irq).finish_non_exhaustive()
    }
}

impl Spu2 {
    /// A register read, from the address's low 11 bits.
    pub fn read16(&mut self, offset: u32) -> u16 {
        let offset = offset & 0x7FE;
        if offset >= GLOBALS {
            return match global(offset) {
                (Some(core), MVOLXL) => self.cores[core].mvol[0].level() as u16,
                (Some(core), MVOLXR) => self.cores[core].mvol[1].level() as u16,
                (Some(core), at) if at >= REVERB_COEFS => {
                    self.cores[core].reverb.read_coef(((at - REVERB_COEFS) / 2) as usize)
                }
                _ => self.reg(offset),
            };
        }
        let (core, at) = (offset as usize / CORE as usize, offset % CORE);
        match at {
            VOICE..=VOICE_END => {
                let voice = &self.cores[core].voices[(at / VOICE_REGS) as usize];
                match at % VOICE_REGS {
                    ENVX => voice.adsr.level() as u16,
                    VOLXL => voice.vol[0].level() as u16,
                    VOLXR => voice.vol[1].level() as u16,
                    _ => self.reg(offset),
                }
            }
            VOICE_ADDR..=VOICE_ADDR_END => {
                let at = at - VOICE_ADDR;
                let voice = &self.cores[core].voices[(at / VOICE_ADDRS) as usize];
                let addr = match (at % VOICE_ADDRS) & !3 {
                    SSA => voice.ssa,
                    LSA => voice.lsa,
                    _ => voice.nax,
                };
                if at.is_multiple_of(4) { (addr >> 16) as u16 } else { addr as u16 }
            }
            REVERB_START..=REVERB_END => self.cores[core].reverb.read_addr_reg(at),
            DATA => self.transfer_read(core),
            ENDX => self.cores[core].endx as u16,
            ENDX_HIGH => (self.cores[core].endx >> 16) as u16,
            STATX => {
                let status = self.reg(offset - STATX + ATTR) & STATUS_ATTR;
                status | if self.cores[core].dma_done { DMA_DONE } else { 0 }
            }
            _ => self.reg(offset),
        }
    }

    /// A register write, from the address's low 11 bits.
    pub fn write16(&mut self, offset: u32, value: u16) {
        let offset = offset & 0x7FE;
        self.set_reg(offset, value);
        if offset >= GLOBALS {
            match global(offset) {
                (Some(core), at @ (MVOLL | MVOLR)) => self.cores[core].mvol[(at / 2) as usize].set(value),
                (Some(core), at) if at >= REVERB_COEFS => {
                    self.cores[core].reverb.write_coef(((at - REVERB_COEFS) / 2) as usize, value);
                }
                _ => {}
            }
            return;
        }
        let (core, at) = (offset as usize / CORE as usize, offset % CORE);
        let base = offset - at;
        match at {
            VOICE..=VOICE_END => {
                let voice_base = offset - at % VOICE_REGS;
                let adsr = (self.reg(voice_base + ADSR1), self.reg(voice_base + ADSR2));
                let voice = &mut self.cores[core].voices[(at / VOICE_REGS) as usize];
                match at % VOICE_REGS {
                    VOL_L => voice.vol[0].set(value),
                    VOL_R => voice.vol[1].set(value),
                    ADSR1 | ADSR2 => voice.adsr.set(adsr.0, adsr.1),
                    ENVX => voice.adsr.set_level(i32::from(value & 0x7FFF)),
                    _ => {}
                }
            }
            VOICE_ADDR..=VOICE_ADDR_END => {
                let at = at - VOICE_ADDR;
                let (v, which) = (at / VOICE_ADDRS, (at % VOICE_ADDRS) & !3);
                let addr = self.addr(base + VOICE_ADDR + VOICE_ADDRS * v + which);
                let voice = &mut self.cores[core].voices[v as usize];
                match which {
                    SSA => (voice.ssa, voice.loop_set) = (addr, false),
                    LSA => (voice.lsa, voice.loop_set) = (addr, true),
                    _ => voice.nax = addr,
                }
            }
            REVERB_START..=REVERB_END => self.cores[core].reverb.write_addr_reg(at, value),
            KON | KON_HIGH => {
                let mask = half(value, at == KON_HIGH);
                self.cores[core].kon |= mask;
                self.cores[core].koff &= !mask;
            }
            KOFF | KOFF_HIGH => {
                let mask = half(value, at == KOFF_HIGH);
                self.cores[core].koff |= mask;
                self.cores[core].kon &= !mask;
            }
            TSA | TSA_LOW => self.cores[core].transfer = self.addr(base + TSA),
            DATA => self.transfer_write(core, value),
            ADMA => {
                if value & (1 << core) == 0 {
                    self.cores[core].input.clear();
                }
            }
            ATTR => {
                self.cores[core].dma_done = false;
                if value & IRQ_ENABLE == 0 {
                    let info = self.reg(IRQINFO) & !(1 << (core + 2));
                    self.set_reg(IRQINFO, info);
                }
            }
            ENDX | ENDX_HIGH => self.cores[core].endx &= !half(0xFFFF, at == ENDX_HIGH),
            _ => {}
        }
    }

    /// Data from the IOP: sample data for sound RAM, or, in auto-DMA, sound
    /// to play as it comes.
    pub fn dma_write(&mut self, core: usize, data: &[u8]) {
        if self.is_auto_dma(core) {
            self.cores[core].input.write(data);
            return;
        }
        for bytes in data.as_chunks::<2>().0 {
            self.transfer_write(core, u16::from_le_bytes(*bytes));
        }
    }

    /// Sound RAM back to the IOP, from where the last transfer left off.
    pub fn dma_read(&mut self, core: usize, dst: &mut [u8]) {
        for bytes in dst.as_chunks_mut::<2>().0 {
            *bytes = self.transfer_read(core).to_le_bytes();
        }
    }

    /// The core's transfer has ended, which is what LIBSD waits on STATX for.
    pub fn end_dma(&mut self, core: usize) {
        self.cores[core].dma_done = true;
    }

    /// The core plays what is sent to it instead of storing it.
    pub fn is_auto_dma(&self, core: usize) -> bool {
        self.reg(core as u32 * CORE + ADMA) & (1 << core) != 0
    }

    /// One sample of what the console plays, at [`SAMPLE_RATE`].
    pub fn step_sample(&mut self) -> [i16; 2] {
        let external = self.step_core(0, [0; 2]);
        let out = self.step_core(1, external);
        let out = [clamp16(out[0]) as i16, clamp16(out[1]) as i16];
        self.peak = self.peak.max(out[0].unsigned_abs()).max(out[1].unsigned_abs());
        out
    }

    /// Per-core state for `ER_AUDIO_DEBUG`: voices playing, ATTR, master
    /// volume, auto-DMA and queued input, then the output peak since last time.
    pub fn debug_summary(&mut self) -> String {
        let mut s = String::new();
        for core in 0..2 {
            let base = core as u32 * CORE;
            let c = &self.cores[core];
            let on = c.voices.iter().filter(|v| v.adsr.on()).count();
            s += &format!(
                "c{core}[on={on} attr={:04X} mvol=({},{}) adma={} in={}] ",
                self.reg(base + ATTR),
                c.mvol[0].level(),
                c.mvol[1].level(),
                u8::from(self.is_auto_dma(core)),
                c.input.samples.len(),
            );
        }
        s += &format!("peak={}", std::mem::take(&mut self.peak));
        s
    }

    /// Whether a core's interrupt address has been touched since the last ask.
    pub fn take_irq(&mut self) -> bool {
        std::mem::take(&mut self.irq)
    }

    pub fn ram(&self) -> &[u16] {
        &self.ram
    }

    /// Mixes one core's voices with its own input and what the core before it
    /// put out.
    fn step_core(&mut self, core: usize, external: [i32; 2]) -> [i32; 2] {
        let base = core as u32 * CORE;
        let globals = GLOBALS + core as u32 * GLOBAL_REGS;
        self.keys(core);
        let attr = self.reg(base + ATTR);
        let noise = self.cores[core].noise.step(u32::from(attr >> 8) & 0x3F);
        let pmon = self.mask(base + PMON);
        let non = self.mask(base + NON);
        let vmix = [self.mask(base + VMIXL), self.mask(base + VMIXR)];
        let vmixe = [self.mask(base + VMIXEL), self.mask(base + VMIXER)];
        let irq_any = (self.reg(ATTR) | self.reg(CORE + ATTR)) & IRQ_ENABLE != 0;
        let mut dry = [0; 2];
        let mut wet = [0; 2];
        let mut modulator = 0;
        for v in 0..VOICES {
            let modulated = (pmon >> v & 1 != 0).then_some(modulator);
            let pitch = self.reg(base + VOICE + VOICE_REGS * v as u32 + PITCH);
            let step = pitch_step(pitch, modulated);
            let voice = &mut self.cores[core].voices[v];
            if !voice.adsr.on()
                && !voice.vol[0].is_sweeping()
                && !voice.vol[1].is_sweeping()
                && (step == 0 || (!irq_any && self.cores[core].endx >> v & 1 != 0))
            {
                voice.out = 0;
                modulator = 0;
                continue;
            }
            let played = voice.step(&self.ram, step, (non >> v & 1 != 0).then_some(noise));
            if played.ended {
                self.cores[core].endx |= 1 << v;
            }
            if irq_any && let Some(at) = played.block {
                self.check_irq(at);
            }
            modulator = played.out;
            for channel in 0..2 {
                if vmix[channel] >> v & 1 != 0 {
                    dry[channel] += played.mix[channel];
                }
                if vmixe[channel] >> v & 1 != 0 {
                    wet[channel] += played.mix[channel];
                }
            }
        }
        let mmix = self.reg(base + MMIX);
        let input = self.cores[core].input.next();
        let mut out = [0; 2];
        let mut rev_in = [0; 2];
        for channel in 0..2 {
            let gated = |gate: u16| mmix & (gate >> channel) != 0;
            let volume = 2 * channel as u32;
            let input_scaled = (i32::from(input[channel]) * self.volume(globals + BVOLL + volume)) >> 15;
            let external_scaled = (external[channel] * self.volume(globals + AVOLL + volume)) >> 15;
            if gated(DRY_VOICES) {
                out[channel] += clamp16(dry[channel]);
            }
            if gated(DRY_INPUT) {
                out[channel] += input_scaled;
            }
            if gated(DRY_EXTERNAL) {
                out[channel] += external_scaled;
            }
            if gated(WET_VOICES) {
                rev_in[channel] += clamp16(wet[channel]);
            }
            if gated(WET_INPUT) {
                rev_in[channel] += input_scaled;
            }
            if gated(WET_EXTERNAL) {
                rev_in[channel] += external_scaled;
            }
        }
        let evol = [self.volume(globals + EVOLL), self.volume(globals + EVOLL + 2)];
        let rev_write = attr & REVERB_WRITE != 0;
        if rev_write || evol != [0, 0] {
            let rev = self.cores[core].reverb.step(&mut self.ram, rev_in, rev_write);
            for channel in 0..2 {
                out[channel] += (rev[channel] * evol[channel]) >> 15;
            }
        }
        for (channel, sum) in out.iter_mut().enumerate() {
            // The master volume sweeps whether or not the core is heard.
            let master = self.cores[core].mvol[channel].step();
            *sum = if attr & UNMUTE != 0 { (clamp16(*sum) * master) >> 15 } else { 0 };
        }
        out
    }

    /// Keys voices on and off, as the hardware does at the start of a sample.
    fn keys(&mut self, core: usize) {
        let kon = std::mem::take(&mut self.cores[core].kon);
        let koff = std::mem::take(&mut self.cores[core].koff);
        if kon | koff == 0 {
            return;
        }
        self.cores[core].endx &= !kon;
        for (v, voice) in self.cores[core].voices.iter_mut().enumerate() {
            if kon >> v & 1 != 0 {
                voice.key_on();
            }
            if koff >> v & 1 != 0 {
                voice.adsr.key_off();
            }
        }
    }

    /// Either core interrupts when anything touches the address it watches.
    fn check_irq(&mut self, at: u32) {
        for core in 0..2 {
            let base = core as u32 * CORE;
            if self.reg(base + ATTR) & IRQ_ENABLE != 0 && self.addr(base + IRQA) == at {
                let info = self.reg(IRQINFO) | 1 << (core + 2);
                self.set_reg(IRQINFO, info);
                self.irq = true;
            }
        }
    }

    fn transfer_write(&mut self, core: usize, value: u16) {
        let at = self.cores[core].transfer;
        self.ram[at as usize] = value;
        self.check_irq(at);
        self.cores[core].transfer = (at + 1) & ADDR_MASK;
    }

    fn transfer_read(&mut self, core: usize) -> u16 {
        let at = self.cores[core].transfer;
        self.check_irq(at);
        self.cores[core].transfer = (at + 1) & ADDR_MASK;
        self.ram[at as usize]
    }

    fn reg(&self, offset: u32) -> u16 {
        self.regs[(offset >> 1) as usize]
    }

    fn set_reg(&mut self, offset: u32, value: u16) {
        self.regs[(offset >> 1) as usize] = value;
    }

    /// A 20-bit address: its high word comes first, its low word second.
    fn addr(&self, offset: u32) -> u32 {
        ((u32::from(self.reg(offset)) << 16) | u32::from(self.reg(offset + 2))) & ADDR_MASK
    }

    /// A pair of registers holding a bit per voice, the low half first.
    fn mask(&self, offset: u32) -> u32 {
        u32::from(self.reg(offset)) | (u32::from(self.reg(offset + 2)) << 16)
    }

    /// AVOL, BVOL and EVOL hold a level and nothing else.
    fn volume(&self, offset: u32) -> i32 {
        i32::from(self.reg(offset) as i16)
    }
}

impl Voice {
    fn key_on(&mut self) {
        self.adsr.key_on();
        self.decoder.reset();
        self.nax = self.ssa;
        self.flags = 0;
        self.taps = [0; 4];
        self.phase = 0;
        self.out = 0;
        // Nothing is decoded yet: the first sample moves on to the first block.
        self.index = adpcm::BLOCK_SAMPLES;
    }

    /// One sample: `step` is how far through its data the voice moves, and
    /// `noise` what it plays instead of it.
    fn step(&mut self, ram: &[u16], step: u32, noise: Option<i16>) -> Step {
        let level = self.adsr.step();
        // A voice whose envelope is off is silent, but still moves through its
        // data, so that it goes on interrupting at an address a core watches.
        let sample = match (self.adsr.on(), noise) {
            (false, _) => 0,
            (true, Some(noise)) => i32::from(noise),
            (true, None) => adpcm::gauss_interpolate(&self.taps, self.phase >> 4),
        };
        self.out = clamp16((sample * level) >> 15);
        let mut played = Step {
            mix: [(self.out * self.vol[0].step()) >> 15, (self.out * self.vol[1].step()) >> 15],
            out: self.out,
            ended: false,
            block: None,
        };
        self.phase += step;
        while self.phase >= 0x1000 {
            self.phase -= 0x1000;
            self.next(ram, &mut played);
        }
        played
    }

    /// Takes the next sample into the filter's taps, with the next block when
    /// the one playing runs out.
    fn next(&mut self, ram: &[u16], played: &mut Step) {
        if self.index >= adpcm::BLOCK_SAMPLES {
            self.load(ram, played);
        }
        self.taps = [self.taps[1], self.taps[2], self.taps[3], self.block[self.index]];
        self.index += 1;
    }

    /// Decodes the block the voice has reached, looping back first if the one
    /// before it ended.
    fn load(&mut self, ram: &[u16], played: &mut Step) {
        if self.flags & adpcm::LOOP_END != 0 {
            played.ended = true;
            self.nax = self.lsa;
            if self.flags & adpcm::LOOP_REPEAT == 0 {
                self.adsr.stop();
            }
        }
        let at = self.nax & !(BLOCK - 1);
        played.block = Some(at);
        if self.adsr.on() {
            let mut block = [0; adpcm::BLOCK_BYTES];
            for (bytes, i) in block.as_chunks_mut::<2>().0.iter_mut().zip(0..BLOCK) {
                *bytes = ram[((at + i) & ADDR_MASK) as usize].to_le_bytes();
            }
            (self.block, self.flags) = self.decoder.decode(&block);
        } else {
            self.flags = (ram[(at & ADDR_MASK) as usize] >> 8) as u8;
        }
        if self.flags & adpcm::LOOP_START != 0 && !self.loop_set {
            self.lsa = at;
        }
        self.nax = (at + BLOCK) & ADDR_MASK;
        self.index = 0;
    }
}

impl Noise {
    /// One sample of noise, with ATTR's six-bit noise clock.
    fn step(&mut self, clock: u32) -> i16 {
        self.timer -= 4 + (clock & 3) as i32;
        if self.timer < 0 {
            let level = self.level;
            let parity = (level >> 15 ^ level >> 12 ^ level >> 11 ^ level >> 10 ^ 1) & 1;
            self.level = (level << 1) | parity;
            let period = 0x2_0000 >> (clock >> 2);
            self.timer += period;
            if self.timer < 0 {
                self.timer += period;
            }
        }
        self.level as i16
    }
}

impl Input {
    fn write(&mut self, data: &[u8]) {
        self.partial.extend_from_slice(data);
        while self.partial.len() >= 2 * ADMA_HALF {
            let (bytes, _) = self.partial[..2 * ADMA_HALF].as_chunks::<2>();
            let half: Vec<i16> = bytes.iter().map(|&bytes| i16::from_le_bytes(bytes)).collect();
            self.partial.drain(..2 * ADMA_HALF);
            if self.left.is_empty() {
                self.left = half;
            } else {
                let left = std::mem::take(&mut self.left);
                self.samples.extend(left.into_iter().zip(half).map(|(l, r)| [l, r]));
            }
        }
    }

    fn clear(&mut self) {
        self.partial.clear();
        self.left.clear();
        self.samples.clear();
    }

    fn next(&mut self) -> [i16; 2] {
        self.samples.pop_front().unwrap_or([0; 2])
    }
}

/// The core a global volume register belongs to, and where it is in that
/// core's set; the registers past the two cores' belong to neither.
fn global(offset: u32) -> (Option<usize>, u32) {
    let (core, at) = ((offset - GLOBALS) / GLOBAL_REGS, (offset - GLOBALS) % GLOBAL_REGS);
    ((core < 2).then_some(core as usize), at)
}

/// One half of a register pair, as the bits of the whole it stands for.
fn half(value: u16, high: bool) -> u32 {
    u32::from(value) << if high { 16 } else { 0 }
}

/// How far a voice moves through its samples in a tick, 0x1000 being one
/// sample: at most four, and scaled by the voice before it when modulated.
fn pitch_step(pitch: u16, modulator: Option<i32>) -> u32 {
    let mut step = u32::from(pitch);
    if let Some(modulator) = modulator {
        step = ((step * (modulator + 0x8000) as u32) >> 15) & 0xFFFF;
    }
    step.min(0x3FFF)
}

/// Saturates to the 16 bits samples and mixes are kept in.
fn clamp16(value: i32) -> i32 {
    value.clamp(-0x8000, 0x7FFF)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block of sample data: every sample the nibble `level` shifted to the
    /// top of a 16-bit sample, with the loop `flags`.
    fn block(flags: u8, level: u8) -> [u8; adpcm::BLOCK_BYTES] {
        let mut block = [(level << 4) | level; adpcm::BLOCK_BYTES];
        block[0] = 0;
        block[1] = flags;
        block
    }

    /// Stores `data` in sound RAM at the halfword `at`, through `core`.
    fn store(spu2: &mut Spu2, core: usize, at: u32, data: &[u8]) {
        let base = core as u32 * CORE;
        spu2.write16(base + TSA, (at >> 16) as u16);
        spu2.write16(base + TSA + 2, at as u16);
        spu2.dma_write(core, data);
    }

    /// Keys voice `v` of `core` on to play the block at `at`, a sample a tick
    /// at full volume, with an envelope that climbs to full and stays there.
    fn play(spu2: &mut Spu2, core: usize, v: u32, at: u32) {
        let base = core as u32 * CORE;
        let voice = base + VOICE + VOICE_REGS * v;
        spu2.write16(voice + VOL_L, 0x3FFF);
        spu2.write16(voice + VOL_R, 0x3FFF);
        spu2.write16(voice + PITCH, 0x1000);
        spu2.write16(voice + ADSR1, 0x000F);
        spu2.write16(voice + ADSR2, 0x0000);
        let addr = base + VOICE_ADDR + VOICE_ADDRS * v;
        spu2.write16(addr + SSA, (at >> 16) as u16);
        spu2.write16(addr + SSA + 2, at as u16);
        spu2.write16(base + KON + if v < 16 { 0 } else { 2 }, 1 << (v % 16));
    }

    /// A core mixing its voices and inputs to both channels, unmuted.
    fn mix(spu2: &mut Spu2, core: usize) {
        let base = core as u32 * CORE;
        for mask in [VMIXL, VMIXR] {
            spu2.write16(base + mask, 0xFFFF);
            spu2.write16(base + mask + 2, 0xFF);
        }
        spu2.write16(base + MMIX, 0xFFF);
        spu2.write16(base + ATTR, UNMUTE);
        let globals = GLOBALS + core as u32 * GLOBAL_REGS;
        spu2.write16(globals + MVOLL, 0x3FFF);
        spu2.write16(globals + MVOLR, 0x3FFF);
    }

    /// Plays `n` samples, and gives back the last.
    fn steps(spu2: &mut Spu2, n: usize) -> [i16; 2] {
        (0..n).map(|_| spu2.step_sample()).last().unwrap()
    }

    #[test]
    fn registers_read_back_what_was_written() {
        let mut spu2 = Spu2::default();
        for offset in [0x2E2, 0x33E, 0x760, 0x788, 0x79C, CORE + MMIX, CORE + 0x2E2, IRQINFO, 0x7C8] {
            spu2.write16(offset, 0xABCD);
            assert_eq!(spu2.read16(offset), 0xABCD, "{offset:#X}");
        }
        // Only the halfword the address is in matters.
        spu2.write16(0x1F90_02E3, 0x1234);
        assert_eq!(spu2.read16(0x2E2), 0x1234);
    }

    #[test]
    fn addresses_take_their_high_word_first() {
        let mut spu2 = Spu2::default();
        let voice = CORE + VOICE_ADDR + VOICE_ADDRS * 23;
        spu2.write16(voice + SSA, 0xFFFF);
        spu2.write16(voice + SSA + 2, 0x8008);
        assert_eq!(spu2.cores[1].voices[23].ssa, 0xF8008);
        assert_eq!(spu2.read16(voice + SSA), 0xF, "an address is 20 bits");
        assert_eq!(spu2.read16(voice + SSA + 2), 0x8008);
        spu2.write16(voice + LSA, 0x1);
        spu2.write16(voice + LSA + 2, 0x2);
        assert_eq!(spu2.cores[1].voices[23].lsa, 0x1_0002);
        assert!(spu2.cores[1].voices[23].loop_set, "the game set the loop itself");
        // NAX, the block the voice plays next.
        spu2.write16(voice + 0x8, 0x3);
        spu2.write16(voice + 0xA, 0x4);
        assert_eq!(spu2.cores[1].voices[23].nax, 0x3_0004);
        assert_eq!((spu2.read16(voice + 0x8), spu2.read16(voice + 0xA)), (3, 4));
    }

    #[test]
    fn transfers_and_interrupts_take_their_address_the_same_way() {
        let mut spu2 = Spu2::default();
        spu2.write16(TSA, 0x5);
        spu2.write16(TSA + 2, 0x4321);
        assert_eq!(spu2.cores[0].transfer, 0x5_4321);
        spu2.write16(CORE + IRQA, 0x7);
        spu2.write16(CORE + IRQA + 2, 0x1000);
        assert_eq!(spu2.addr(CORE + IRQA), 0x7_1000);
    }

    #[test]
    fn transfers_store_halfwords_and_read_them_back() {
        let mut spu2 = Spu2::default();
        store(&mut spu2, 1, 0x2000, &[1, 2, 3, 4, 5, 6]);
        assert_eq!(spu2.ram()[0x2000..0x2003], [0x0201, 0x0403, 0x0605]);
        assert_eq!(spu2.cores[1].transfer, 0x2003);
        // A write through DATA goes on from where the transfer left off.
        spu2.write16(CORE + DATA, 0x1234);
        assert_eq!(spu2.ram()[0x2003], 0x1234);
        spu2.write16(CORE + TSA, 0);
        spu2.write16(CORE + TSA + 2, 0x2000);
        let mut read = [0; 8];
        spu2.dma_read(1, &mut read);
        assert_eq!(read, [1, 2, 3, 4, 5, 6, 0x34, 0x12]);
        assert_eq!(spu2.read16(CORE + DATA), 0, "the halfword after those");
        assert_eq!(spu2.cores[1].transfer, 0x2005);
    }

    #[test]
    fn a_core_says_when_its_transfer_is_done() {
        let mut spu2 = Spu2::default();
        spu2.write16(CORE + ATTR, 0x20);
        assert_eq!(spu2.read16(CORE + STATX), 0x20, "the low bits mirror ATTR");
        spu2.end_dma(1);
        assert_eq!(spu2.read16(CORE + STATX), 0x20 | DMA_DONE);
        assert_eq!(spu2.read16(STATX), 0, "the other core");
        spu2.write16(CORE + ATTR, 0x20);
        assert_eq!(spu2.read16(CORE + STATX), 0x20, "writing ATTR starts over");
        assert!(!spu2.is_auto_dma(1));
        spu2.write16(CORE + ADMA, 2);
        assert!(spu2.is_auto_dma(1));
        assert!(!spu2.is_auto_dma(0), "core 0's bit is clear");
    }

    #[test]
    fn auto_dma_plays_a_block_as_a_left_half_and_a_right_half() {
        let mut spu2 = Spu2::default();
        mix(&mut spu2, 1);
        let globals = GLOBALS + GLOBAL_REGS;
        spu2.write16(globals + BVOLL, 0x7FFF);
        spu2.write16(globals + BVOLL + 2, 0x7FFF);
        spu2.write16(CORE + ADMA, 2);
        let half = |level: i16| (0..ADMA_HALF).flat_map(move |_| level.to_le_bytes());
        let left: Vec<u8> = half(0x4000).collect();
        spu2.dma_write(1, &left);
        assert_eq!(spu2.step_sample(), [0, 0], "a left half on its own plays nothing");
        spu2.dma_write(1, &half(-0x4000).collect::<Vec<u8>>());
        assert_eq!(spu2.cores[1].input.samples.len(), ADMA_HALF);
        let out = spu2.step_sample();
        assert!((i32::from(out[0]) - 0x4000).abs() <= 4, "{out:?}");
        assert!((i32::from(out[1]) + 0x4000).abs() <= 4, "{out:?}");
        assert_eq!(steps(&mut spu2, ADMA_HALF - 1), out, "every sample of the block");
        assert_eq!(spu2.step_sample(), [0, 0], "and nothing after it");
        // Turning auto-DMA off throws away what has not played.
        spu2.dma_write(1, &left);
        spu2.write16(CORE + ADMA, 0);
        assert!(spu2.cores[1].input.left.is_empty());
        spu2.dma_write(1, &left);
        assert_eq!(spu2.ram()[0], 0x4000, "it is stored instead");
    }

    #[test]
    fn a_voice_plays_its_data_from_when_it_is_keyed_on() {
        let mut spu2 = Spu2::default();
        let flags = adpcm::LOOP_START | adpcm::LOOP_END | adpcm::LOOP_REPEAT;
        store(&mut spu2, 1, 0x1000, &block(flags, 4));
        mix(&mut spu2, 1);
        assert_eq!(spu2.step_sample(), [0, 0], "nothing is playing yet");
        play(&mut spu2, 1, 3, 0x1000);
        let out = steps(&mut spu2, 16);
        assert!((i32::from(out[0]) - 0x3FC0).abs() < 64, "{out:?}");
        assert_eq!(out[0], out[1]);
        assert_eq!(spu2.read16(CORE + ENDX), 0, "it has not reached the end");
        // A block is 28 samples, one a tick: it loops, and says it has.
        steps(&mut spu2, 28);
        assert_eq!(spu2.read16(CORE + ENDX), 1 << 3);
        assert_eq!(spu2.cores[1].voices[3].lsa, 0x1000, "where the data says to loop");
        assert!(spu2.cores[1].voices[3].adsr.on(), "and it keeps playing");
        spu2.write16(CORE + ENDX, 0xFFFF);
        assert_eq!(spu2.read16(CORE + ENDX), 0);
        spu2.write16(CORE + KOFF, 1 << 3);
        assert_eq!(steps(&mut spu2, 8), [0, 0], "keying it off releases it");
    }

    #[test]
    fn a_voice_whose_data_ends_without_a_loop_stops() {
        let mut spu2 = Spu2::default();
        store(&mut spu2, 0, 0x1000, &block(adpcm::LOOP_START | adpcm::LOOP_END, 4));
        mix(&mut spu2, 0);
        mix(&mut spu2, 1);
        spu2.write16(GLOBALS + GLOBAL_REGS + AVOLL, 0x7FFF);
        spu2.write16(GLOBALS + GLOBAL_REGS + AVOLL + 2, 0x7FFF);
        play(&mut spu2, 0, 20, 0x1000);
        assert_eq!(spu2.cores[0].kon, 1 << 20, "keyed from the high half of KON");
        assert_ne!(steps(&mut spu2, 16), [0, 0]);
        steps(&mut spu2, 28);
        assert_eq!(spu2.read16(ENDX_HIGH), 1 << 4);
        assert!(!spu2.cores[0].voices[20].adsr.on());
        assert_eq!(spu2.step_sample(), [0, 0]);
        spu2.write16(ENDX_HIGH, 0xFFFF);
        assert_eq!(spu2.read16(ENDX_HIGH), 0);
    }

    #[test]
    fn core_zero_mixes_into_core_ones_external_input() {
        let mut spu2 = Spu2::default();
        let flags = adpcm::LOOP_START | adpcm::LOOP_END | adpcm::LOOP_REPEAT;
        store(&mut spu2, 0, 0x1000, &block(flags, 4));
        mix(&mut spu2, 0);
        mix(&mut spu2, 1);
        let globals = GLOBALS + GLOBAL_REGS;
        spu2.write16(globals + AVOLL, 0x7FFF);
        spu2.write16(globals + AVOLL + 2, 0x4000);
        play(&mut spu2, 0, 0, 0x1000);
        let out = steps(&mut spu2, 16);
        assert!((i32::from(out[0]) - 0x3FC0).abs() < 64, "{out:?}");
        assert!((i32::from(out[1]) - 0x1FE0).abs() < 64, "core 1 halves the right: {out:?}");
        // Core 1 can leave the other core out of its mix.
        spu2.write16(CORE + MMIX, 0xFFF & !(DRY_EXTERNAL | (DRY_EXTERNAL >> 1)));
        assert_eq!(steps(&mut spu2, 2), [0, 0]);
        spu2.write16(CORE + MMIX, 0xFFF);
        assert_ne!(steps(&mut spu2, 2), [0, 0]);
        // Either core being muted is silence.
        spu2.write16(ATTR, 0);
        assert_eq!(steps(&mut spu2, 2), [0, 0]);
        spu2.write16(ATTR, UNMUTE);
        assert_ne!(steps(&mut spu2, 2), [0, 0]);
        spu2.write16(CORE + ATTR, 0);
        assert_eq!(steps(&mut spu2, 2), [0, 0]);
    }

    #[test]
    fn the_voice_masks_say_which_channels_a_voice_goes_to() {
        let mut spu2 = Spu2::default();
        let flags = adpcm::LOOP_START | adpcm::LOOP_END | adpcm::LOOP_REPEAT;
        store(&mut spu2, 1, 0x1000, &block(flags, 4));
        mix(&mut spu2, 1);
        spu2.write16(CORE + VMIXR, 0);
        play(&mut spu2, 1, 2, 0x1000);
        let out = steps(&mut spu2, 16);
        assert!(out[0] > 0x3F00);
        assert_eq!(out[1], 0, "the right channel is not mixed");
        spu2.write16(CORE + MMIX, 0xFFF & !DRY_VOICES);
        assert_eq!(steps(&mut spu2, 2), [0, 0], "nor are the voices at all");
    }

    #[test]
    fn a_core_interrupts_when_the_address_it_watches_is_touched() {
        let mut spu2 = Spu2::default();
        spu2.write16(CORE + IRQA, 0);
        spu2.write16(CORE + IRQA + 2, 0x2000);
        spu2.write16(CORE + ATTR, IRQ_ENABLE);
        store(&mut spu2, 0, 0x1FFF, &[1, 2, 3, 4]);
        assert!(spu2.take_irq());
        assert_eq!(spu2.read16(IRQINFO), 1 << 3, "core 1's flag");
        assert!(!spu2.take_irq(), "it is taken once");
        spu2.write16(CORE + ATTR, 0);
        assert_eq!(spu2.read16(IRQINFO), 0, "and cleared with the interrupt");
        // A voice reading the block a core watches interrupts as well.
        store(&mut spu2, 0, 0x1000, &block(adpcm::LOOP_START, 4));
        spu2.write16(IRQA, 0);
        spu2.write16(IRQA + 2, 0x1000);
        spu2.write16(ATTR, IRQ_ENABLE);
        play(&mut spu2, 0, 0, 0x1000);
        steps(&mut spu2, 2);
        assert!(spu2.take_irq());
        assert_eq!(spu2.read16(IRQINFO), 1 << 2, "core 0's flag");
    }

    #[test]
    fn a_noise_voice_plays_the_shift_register() {
        let mut spu2 = Spu2::default();
        mix(&mut spu2, 1);
        // The fastest noise clock: the register moves every sample.
        spu2.write16(CORE + ATTR, UNMUTE | (0x3F << 8));
        spu2.write16(CORE + NON, 1);
        play(&mut spu2, 1, 0, 0);
        // Sound RAM is empty, so anything that comes out is noise.
        let out: Vec<i16> = (0..256).map(|_| spu2.step_sample()[0]).collect();
        assert!(out.iter().any(|&s| s > 0), "{out:?}");
        assert!(out.iter().any(|&s| s < 0), "it swings both ways: {out:?}");
    }

    #[test]
    fn pitch_modulation_scales_the_step_by_the_voice_before() {
        assert_eq!(pitch_step(0x1000, None), 0x1000);
        assert_eq!(pitch_step(0x8000, None), 0x3FFF, "four samples a tick at most");
        assert_eq!(pitch_step(0x1000, Some(0)), 0x1000, "a silent voice changes nothing");
        assert_eq!(pitch_step(0x1000, Some(-0x8000)), 0);
        assert_eq!(pitch_step(0x1000, Some(0x7FFF)), 0x1FFF);
    }

    #[test]
    fn a_modulated_voice_moves_at_the_pace_the_voice_before_it_sets() {
        let mut spu2 = Spu2::default();
        // A block of the lowest samples there are: it slows voice 1 down.
        store(&mut spu2, 0, 0x1000, &block(adpcm::LOOP_START, 8));
        mix(&mut spu2, 0);
        play(&mut spu2, 0, 0, 0x1000);
        play(&mut spu2, 0, 1, 0x1000);
        spu2.write16(PMON, 1 << 1);
        steps(&mut spu2, 16);
        assert!(spu2.cores[0].voices[0].index > 8, "voice 0 plays at its own pitch");
        assert!(spu2.cores[0].voices[1].index < 4, "{}", spu2.cores[0].voices[1].index);
    }

    #[test]
    fn the_master_volume_scales_what_a_core_puts_out() {
        let mut spu2 = Spu2::default();
        let flags = adpcm::LOOP_START | adpcm::LOOP_END | adpcm::LOOP_REPEAT;
        store(&mut spu2, 1, 0x1000, &block(flags, 4));
        mix(&mut spu2, 1);
        play(&mut spu2, 1, 0, 0x1000);
        let full = steps(&mut spu2, 16);
        let globals = GLOBALS + GLOBAL_REGS;
        spu2.write16(globals + MVOLL, 0x2000);
        let half = steps(&mut spu2, 2);
        assert!((i32::from(full[0]) / 2 - i32::from(half[0])).abs() < 64, "{full:?} {half:?}");
        assert_eq!(spu2.read16(globals + MVOLXL), 0x4000, "the level it is at now");
        // A sweep up from nothing takes the volume with it.
        spu2.write16(globals + MVOLR, 0x8000);
        assert_eq!(spu2.read16(globals + MVOLXR), 0x7FFE, "where it was");
        steps(&mut spu2, 2);
        assert_eq!(spu2.read16(globals + MVOLXR), 0x7FFF, "swept to the top");
    }

    #[test]
    fn key_on_after_key_off_in_the_same_sample_restarts_the_voice() {
        let mut spu2 = Spu2::default();
        let flags = adpcm::LOOP_START | adpcm::LOOP_END | adpcm::LOOP_REPEAT;
        store(&mut spu2, 1, 0x1000, &block(flags, 4));
        mix(&mut spu2, 1);
        play(&mut spu2, 1, 0, 0x1000);
        steps(&mut spu2, 16);
        // Voice stealing within a single sample: KOFF followed immediately by KON.
        spu2.write16(CORE + KOFF, 1);
        spu2.write16(CORE + KON, 1);
        let out = steps(&mut spu2, 16);
        assert!(out[0] > 0x3000, "voice should keep playing after KOFF+KON: {out:?}");
    }

    #[test]
    fn game_written_lsa_survives_key_on() {
        let mut spu2 = Spu2::default();
        let flags = adpcm::LOOP_START | adpcm::LOOP_END | adpcm::LOOP_REPEAT;
        store(&mut spu2, 1, 0x1000, &block(flags, 4));
        let addr = CORE + VOICE_ADDR;
        spu2.write16(addr + SSA, 0);
        spu2.write16(addr + SSA + 2, 0x1000);
        spu2.write16(addr + LSA, 0);
        spu2.write16(addr + LSA + 2, 0x1200);
        spu2.write16(CORE + VOICE + PITCH, 0x1000);
        spu2.write16(CORE + VOICE + ADSR1, 0x000F);
        spu2.write16(CORE + KON, 1);
        steps(&mut spu2, 8);
        assert_eq!(spu2.cores[1].voices[0].lsa, 0x1200);
    }

    #[test]
    fn reverb_mixes_wet_voices_into_core_output() {
        let mut spu2 = Spu2::default();
        let flags = adpcm::LOOP_START | adpcm::LOOP_END | adpcm::LOOP_REPEAT;
        store(&mut spu2, 1, 0x1000, &block(flags, 4));
        mix(&mut spu2, 1);
        // Mute dry voices; route voice 0 exclusively through reverb.
        spu2.write16(CORE + VMIXL, 0);
        spu2.write16(CORE + VMIXR, 0);
        spu2.write16(CORE + VMIXEL, 1);
        spu2.write16(CORE + VMIXER, 1);
        spu2.write16(CORE + ATTR, UNMUTE | REVERB_WRITE);
        spu2.write16(CORE + 0x2E0, 0x000E);
        spu2.write16(CORE + 0x2E2, 0x0000);
        spu2.write16(CORE + 0x33C, 0x000F);
        // IIR_DEST_A0/A1 at offset 32, ACC_SRC_A0/A1 at offset 8.
        spu2.write16(CORE + 0x2EE, 32);
        spu2.write16(CORE + 0x2F2, 32);
        spu2.write16(CORE + 0x2F6, 8);
        spu2.write16(CORE + 0x2FA, 8);
        let globals = GLOBALS + GLOBAL_REGS;
        spu2.write16(globals + EVOLL, 0x7FFF);
        spu2.write16(globals + EVOLL + 2, 0x7FFF);
        spu2.write16(globals + REVERB_COEFS, 0x7FFF); // IIR_ALPHA
        spu2.write16(globals + REVERB_COEFS + 2, 0x7FFF); // ACC_A
        spu2.write16(globals + REVERB_COEFS + 16, 0x7FFF); // IN_L
        spu2.write16(globals + REVERB_COEFS + 18, 0x7FFF); // IN_R
        play(&mut spu2, 1, 0, 0x1000);
        let peak = (0..200).map(|_| spu2.step_sample()).fold(0i32, |p, s| p.max(i32::from(s[0]).abs()));
        assert!(peak > 500, "expected audible wet reverb output, got peak {peak}");
    }
}
