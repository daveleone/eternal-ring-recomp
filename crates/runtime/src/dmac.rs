//! DMA controller. A transfer runs to its end on the write that starts it.
//! SIF goes through the kernel's calls instead ([`crate::sif`]).

use crate::Runtime;
use crate::gif::Path;
use crate::mem::Memory;
use std::collections::BTreeSet;

const CHANNELS: [&str; 10] =
    ["VIF0", "VIF1", "GIF", "IPU_FROM", "IPU_TO", "SIF0", "SIF1", "SIF2", "SPR_FROM", "SPR_TO"];
const BASES: [u32; 10] = [
    0x1000_8000,
    0x1000_9000,
    0x1000_A000,
    0x1000_B000,
    0x1000_B400,
    0x1000_C000,
    0x1000_C400,
    0x1000_C800,
    0x1000_D000,
    0x1000_D400,
];
pub const VIF1: usize = 1;
pub const GIF: usize = 2;
pub const CHANNEL_BITS: u32 = 0x3FF;

pub const CTRL: u32 = 0x1000_E000;
pub const STAT: u32 = 0x1000_E010;
const OTHERS: [u32; 5] = [0x1000_E020, 0x1000_E030, 0x1000_E040, 0x1000_E050, 0x1000_E060];
pub const ENABLER: u32 = 0x1000_F520;
pub const ENABLEW: u32 = 0x1000_F590;

const CHCR_DIR: u32 = 1;
const CHCR_MODE: u32 = 3 << 2;
const CHCR_ASP: u32 = 3 << 4;
const CHCR_TTE: u32 = 1 << 6;
const CHCR_TIE: u32 = 1 << 7;
const CHCR_STR: u32 = 1 << 8;
const MODE_CHAIN: u32 = 1 << 2;
/// A chain longer than this is taken to never end.
const MAX_TAGS: u32 = 1 << 20;

pub fn channel_name(channel: u32) -> &'static str {
    CHANNELS.get(channel as usize).copied().unwrap_or("unknown")
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Channel {
    pub chcr: u32,
    pub madr: u32,
    pub qwc: u32,
    pub tadr: u32,
    pub asr: [u32; 2],
    pub sadr: u32,
}

impl Channel {
    fn field(&mut self, offset: u32) -> Option<&mut u32> {
        Some(match offset {
            0x00 => &mut self.chcr,
            0x10 => &mut self.madr,
            0x20 => &mut self.qwc,
            0x30 => &mut self.tadr,
            0x40 => &mut self.asr[0],
            0x50 => &mut self.asr[1],
            0x80 => &mut self.sadr,
            _ => return None,
        })
    }
}

#[derive(Debug)]
pub struct Dmac {
    pub channels: [Channel; 10],
    pub ctrl: u32,
    /// D_STAT's status bits; its mask bits are the kernel's enabled DMAC handlers.
    pub stat: u32,
    /// D_PCR, D_SQWC, D_RBSR, D_RBOR, D_STADR: kept, not acted on.
    others: [u32; 5],
    enable: u32,
    logged: BTreeSet<String>,
    scratch: Vec<u32>,
}

impl Default for Dmac {
    fn default() -> Self {
        Dmac {
            channels: Default::default(),
            ctrl: 0,
            stat: 0,
            others: [0; 5],
            // What the kernel leaves in D_ENABLER: DMA not held.
            enable: 0x1201,
            logged: BTreeSet::new(),
            scratch: Vec::new(),
        }
    }
}

fn channel_register(addr: u32) -> Option<(usize, u32)> {
    BASES.iter().enumerate().find_map(|(ch, &base)| {
        let offset = addr.checked_sub(base)?;
        (offset < 0x400).then_some((ch, offset))
    })
}

impl Dmac {
    pub fn owns(addr: u32) -> bool {
        matches!(addr, CTRL | ENABLER | ENABLEW)
            || OTHERS.contains(&addr)
            || channel_register(addr).is_some_and(|(_, offset)| Channel::default().field(offset).is_some())
    }

    pub fn read(&mut self, addr: u32) -> u32 {
        match addr {
            CTRL => self.ctrl,
            ENABLER | ENABLEW => self.enable,
            _ => *self.register(addr),
        }
    }

    /// Returns the channel whose transfer the write started.
    pub fn write(&mut self, addr: u32, value: u32) -> Option<usize> {
        match addr {
            CTRL => self.ctrl = value,
            ENABLEW => self.enable = value,
            ENABLER => {}
            _ => {
                *self.register(addr) = value;
                return channel_register(addr).filter(|&(_, offset)| offset == 0 && value & CHCR_STR != 0).map(|c| c.0);
            }
        }
        None
    }

    fn register(&mut self, addr: u32) -> &mut u32 {
        if let Some(i) = OTHERS.iter().position(|&a| a == addr) {
            return &mut self.others[i];
        }
        let (ch, offset) = channel_register(addr).expect("a DMAC register");
        self.channels[ch].field(offset).expect("a DMAC register")
    }

    /// With CHCR's TTE set, VIF1's tags send their upper half along.
    pub fn transfer(&mut self, ch: usize, mem: &Memory, sink: &mut dyn FnMut(&[u32])) {
        self.transfer_vif1(ch, mem, &mut |event| {
            if let TransferEvent::Words(words) = event {
                sink(words);
            }
        });
    }

    /// Like [`Dmac::transfer`], also emitting [`TransferEvent::Ref`] on each
    /// `REF`/`REFE`/`REFS` DMA tag after its TTE payload and before its data.
    pub fn transfer_vif1(&mut self, ch: usize, mem: &Memory, sink: &mut dyn FnMut(TransferEvent<'_>)) {
        let c = &mut self.channels[ch];
        let scratch = &mut self.scratch;
        let problem = if c.chcr & CHCR_DIR == 0 {
            Some("transfer to memory: not supported".to_string())
        } else if c.chcr & CHCR_MODE == MODE_CHAIN {
            chain(c, mem, scratch, sink, ch == VIF1).err().map(|e| format!("chain: {e}"))
        } else {
            feed_words(mem, c.madr, c.qwc, scratch, &mut |w| sink(TransferEvent::Words(w)));
            c.madr = c.madr.wrapping_add(c.qwc * 16);
            (c.chcr & CHCR_MODE != 0).then(|| "interleaved transfer: done as a normal one".to_string())
        };
        if let Some(problem) = problem {
            self.log_once(format!("{} {problem}", CHANNELS[ch]));
        }
        self.finish(ch);
    }

    /// Zero-copy byte-slice transfer for channels that consume raw quadwords (GIF).
    pub fn transfer_bytes(&mut self, ch: usize, mem: &Memory, sink: &mut dyn FnMut(&[u8])) {
        let c = &mut self.channels[ch];
        let problem = if c.chcr & CHCR_DIR == 0 {
            Some("transfer to memory: not supported".to_string())
        } else if c.chcr & CHCR_MODE == MODE_CHAIN {
            chain_bytes(c, mem, sink).err().map(|e| format!("chain: {e}"))
        } else {
            feed_bytes(mem, c.madr, c.qwc, sink);
            c.madr = c.madr.wrapping_add(c.qwc * 16);
            (c.chcr & CHCR_MODE != 0).then(|| "interleaved transfer: done as a normal one".to_string())
        };
        if let Some(problem) = problem {
            self.log_once(format!("{} {problem}", CHANNELS[ch]));
        }
        self.finish(ch);
    }

    /// A normal-mode transfer toward memory, of quadwords from `source`.
    pub fn receive(&mut self, ch: usize, mem: &mut Memory, source: &mut dyn FnMut() -> Option<u128>) {
        let c = &mut self.channels[ch];
        let mut problem = (c.chcr & CHCR_MODE != 0)
            .then(|| "chain or interleaved transfer to memory: done as a normal one".to_string());
        for _ in 0..c.qwc {
            let Some(q) = source() else {
                problem = Some("transfer to memory ended early: nothing more to read".into());
                break;
            };
            mem.write128(address(c.madr), q);
            c.madr = c.madr.wrapping_add(16);
        }
        if let Some(problem) = problem {
            self.log_once(format!("{} {problem}", CHANNELS[ch]));
        }
        self.finish(ch);
    }

    pub fn skip(&mut self, ch: usize) {
        self.log_once(format!("{} transfers are not emulated: each ends at once", CHANNELS[ch]));
        self.finish(ch);
    }

    fn finish(&mut self, ch: usize) {
        let c = &mut self.channels[ch];
        c.chcr &= !CHCR_STR;
        c.qwc = 0;
        self.stat |= 1 << ch;
    }

    fn log_once(&mut self, message: String) {
        if !self.logged.contains(&message) {
            eprintln!("[dma] {message}");
            self.logged.insert(message);
        }
    }
}

pub enum TransferEvent<'a> {
    Ref(u32),
    Words(&'a [u32]),
}

fn chain(
    c: &mut Channel,
    mem: &Memory,
    scratch: &mut Vec<u32>,
    sink: &mut dyn FnMut(TransferEvent<'_>),
    vif: bool,
) -> Result<(), String> {
    let tie = c.chcr & CHCR_TIE != 0;
    // Data left from an earlier start goes first. CHCR's TAG is the last
    // tag's upper half: written as 0 (refe) when the game starts a chain
    // with QWC set, which this game does to send one packet.
    if c.qwc > 0 {
        feed_words(mem, c.madr, c.qwc, scratch, &mut |w| sink(TransferEvent::Words(w)));
        c.madr = c.madr.wrapping_add(c.qwc * 16);
        let (id, irq) = ((c.chcr >> 28) & 7, c.chcr & (1 << 31) != 0);
        if id == 0 || id == 7 || (irq && tie) {
            return Ok(());
        }
    }
    for _ in 0..MAX_TAGS {
        let tag = read_tag(mem, c.tadr);
        let (qwc, id, irq, addr) = (tag[0] & 0xFFFF, (tag[0] >> 28) & 7, tag[0] & (1 << 31) != 0, tag[1]);
        c.chcr = (c.chcr & 0xFFFF) | (tag[0] & 0xFFFF_0000);
        if vif && c.chcr & CHCR_TTE != 0 {
            sink(TransferEvent::Words(&tag[2..]));
        }
        let data = c.tadr.wrapping_add(16);
        let after = data.wrapping_add(qwc * 16);
        let asp = (c.chcr & CHCR_ASP) >> 4;
        let (madr, next, end) = match id {
            0 => (addr, data, true),
            1 => (data, after, false),
            2 => (data, addr, false),
            3 | 4 => (addr, data, false),
            5 => {
                if asp == 2 {
                    return Err("call with both return addresses in use".into());
                }
                c.asr[asp as usize] = after;
                c.chcr = (c.chcr & !CHCR_ASP) | (asp + 1) << 4;
                (data, addr, false)
            }
            6 if asp > 0 => {
                c.chcr = (c.chcr & !CHCR_ASP) | (asp - 1) << 4;
                (data, c.asr[asp as usize - 1], false)
            }
            _ => (data, after, true),
        };
        if vif && matches!(id, 0 | 3 | 4) {
            sink(TransferEvent::Ref(addr));
        }
        if qwc > 0 {
            feed_words(mem, madr, qwc, scratch, &mut |w| sink(TransferEvent::Words(w)));
        }
        c.madr = madr.wrapping_add(qwc * 16);
        c.tadr = next;
        if end || (irq && tie) {
            return Ok(());
        }
    }
    Err(format!("no end after {MAX_TAGS} tags"))
}

fn chain_bytes(c: &mut Channel, mem: &Memory, sink: &mut dyn FnMut(&[u8])) -> Result<(), String> {
    let tie = c.chcr & CHCR_TIE != 0;
    if c.qwc > 0 {
        feed_bytes(mem, c.madr, c.qwc, sink);
        c.madr = c.madr.wrapping_add(c.qwc * 16);
        let (id, irq) = ((c.chcr >> 28) & 7, c.chcr & (1 << 31) != 0);
        if id == 0 || id == 7 || (irq && tie) {
            return Ok(());
        }
    }
    for _ in 0..MAX_TAGS {
        let tag = read_tag(mem, c.tadr);
        let (qwc, id, irq, addr) = (tag[0] & 0xFFFF, (tag[0] >> 28) & 7, tag[0] & (1 << 31) != 0, tag[1]);
        c.chcr = (c.chcr & 0xFFFF) | (tag[0] & 0xFFFF_0000);
        let data = c.tadr.wrapping_add(16);
        let after = data.wrapping_add(qwc * 16);
        let asp = (c.chcr & CHCR_ASP) >> 4;
        let (madr, next, end) = match id {
            0 => (addr, data, true),
            1 => (data, after, false),
            2 => (data, addr, false),
            3 | 4 => (addr, data, false),
            5 => {
                if asp == 2 {
                    return Err("call with both return addresses in use".into());
                }
                c.asr[asp as usize] = after;
                c.chcr = (c.chcr & !CHCR_ASP) | (asp + 1) << 4;
                (data, addr, false)
            }
            6 if asp > 0 => {
                c.chcr = (c.chcr & !CHCR_ASP) | (asp - 1) << 4;
                (data, c.asr[asp as usize - 1], false)
            }
            _ => (data, after, true),
        };
        if qwc > 0 {
            feed_bytes(mem, madr, qwc, sink);
        }
        c.madr = madr.wrapping_add(qwc * 16);
        c.tadr = next;
        if end || (irq && tie) {
            return Ok(());
        }
    }
    Err(format!("no end after {MAX_TAGS} tags"))
}

/// Bit 31 of a DMA address selects scratchpad.
fn address(addr: u32) -> u32 {
    if addr & (1 << 31) != 0 { 0x7000_0000 | (addr & 0x3FF0) } else { addr & 0x01FF_FFF0 }
}

fn read_tag(mem: &Memory, addr: u32) -> [u32; 4] {
    let a = address(addr);
    if let Some(s) = mem.slice(a, 16) {
        let chunks = s.as_chunks::<4>().0;
        [
            u32::from_le_bytes(chunks[0]),
            u32::from_le_bytes(chunks[1]),
            u32::from_le_bytes(chunks[2]),
            u32::from_le_bytes(chunks[3]),
        ]
    } else {
        [mem.read32(a), mem.read32(a + 4), mem.read32(a + 8), mem.read32(a + 12)]
    }
}

fn feed_words(mem: &Memory, addr: u32, qwc: u32, scratch: &mut Vec<u32>, sink: &mut dyn FnMut(&[u32])) {
    let words = qwc as usize * 4;
    let len = words * 4;
    #[cfg(target_endian = "little")]
    if let Some(bytes) = mem.slice(address(addr), len)
        && (bytes.as_ptr() as usize).is_multiple_of(std::mem::align_of::<u32>())
    {
        // SAFETY: `bytes` is 4-byte aligned, has `words * 4` bytes, and target is little-endian.
        let slice = unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast::<u32>(), words) };
        sink(slice);
        return;
    }
    read_into(mem, addr, qwc, scratch);
    sink(scratch);
}

fn read_into(mem: &Memory, addr: u32, qwc: u32, out: &mut Vec<u32>) {
    let words = qwc as usize * 4;
    let len = words * 4;
    out.clear();
    if let Some(bytes) = mem.slice(address(addr), len) {
        out.resize(words, 0);
        #[cfg(target_endian = "little")]
        {
            // SAFETY: `out` has `words` initialized `u32`s (`len` bytes) on little-endian.
            let dst = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<u8>(), len) };
            dst.copy_from_slice(bytes);
        }
        #[cfg(not(target_endian = "little"))]
        {
            for (dst, &w) in out.iter_mut().zip(bytes.as_chunks::<4>().0) {
                *dst = u32::from_le_bytes(w);
            }
        }
    } else {
        let bytes = mem.read_bytes(address(addr), len);
        out.extend(bytes.as_chunks::<4>().0.iter().map(|&w| u32::from_le_bytes(w)));
    }
}

fn feed_bytes(mem: &Memory, addr: u32, qwc: u32, sink: &mut dyn FnMut(&[u8])) {
    let len = qwc as usize * 16;
    if let Some(bytes) = mem.slice(address(addr), len) {
        sink(bytes);
    } else {
        let bytes = mem.read_bytes(address(addr), len);
        sink(&bytes);
    }
}

impl Runtime {
    pub(crate) fn run_dma(&mut self, ch: usize) {
        let timed = crate::gs::stats_enabled().then(std::time::Instant::now);
        let Runtime { dmac, mem, gif, vif, vu1, gs, interp_capture, .. } = self;
        match ch {
            // FDR has turned VIF1's FIFO around: a download from the GS.
            VIF1 if dmac.channels[VIF1].chcr & CHCR_DIR == 0 => dmac.receive(ch, mem, &mut || gs.read_fifo()),
            GIF => dmac.transfer_bytes(ch, mem, &mut |bytes| gif.write_bytes(Path::Three, gs, bytes)),
            VIF1 => {
                vif.set_vu1_provenance(interp_capture.current_provenance());
                dmac.transfer_vif1(ch, mem, &mut |event| match event {
                    TransferEvent::Ref(addr) => {
                        if let Some(prov) = interp_capture.lookup_part_matrix_addr(addr) {
                            vif.set_vu1_provenance(prov);
                        }
                    }
                    TransferEvent::Words(words) => vif.vif1(gif, gs, vu1, words),
                });
                interp_capture.set_current_provenance(crate::interp::PROV_CAMERA);
                vif.set_vu1_provenance(crate::interp::PROV_CAMERA);
            }
            _ => dmac.skip(ch),
        }
        if let Some(t0) = timed {
            let ns = t0.elapsed().as_nanos() as u64;
            match ch {
                VIF1 => crate::fibers::add_vif_ns(ns),
                GIF => crate::fibers::add_gif_ns(ns),
                _ => {}
            }
        }
        self.gs_events();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAGS: u32 = 0x0010_0000;

    fn dmatag(qwc: u32, id: u32, irq: bool, addr: u32) -> u64 {
        u64::from(qwc) | u64::from(id) << 28 | u64::from(irq) << 31 | u64::from(addr) << 32
    }

    fn put(mem: &mut Memory, at: u32, tag: u64) {
        mem.write64(at, tag);
        mem.write64(at + 8, 0);
    }

    fn data(mem: &mut Memory, at: u32, values: &[u32]) {
        for (i, &v) in values.iter().enumerate() {
            mem.write128(at + 16 * i as u32, u128::from(v));
        }
    }

    fn run(dmac: &mut Dmac, mem: &Memory, ch: usize) -> Vec<u32> {
        let mut got = vec![];
        dmac.transfer(ch, mem, &mut |w| got.extend(w.as_chunks::<4>().0.iter().map(|q| q[0])));
        got
    }

    #[test]
    fn normal_transfer_moves_madr_and_raises_cis() {
        let mut mem = Memory::new();
        data(&mut mem, 0x2000, &[1, 2, 3]);
        let mut dmac = Dmac::default();
        dmac.write(0x1000_A010, 0x2000);
        dmac.write(0x1000_A020, 3);
        assert_eq!(dmac.write(0x1000_A000, 0x101), Some(GIF));
        assert_eq!(run(&mut dmac, &mem, GIF), [1, 2, 3]);
        let c = dmac.channels[GIF];
        assert_eq!((c.chcr, c.madr, c.qwc), (0x1, 0x2030, 0));
        assert_eq!(dmac.stat, 1 << GIF);
    }

    #[test]
    fn transfer_to_memory_stops_when_the_source_runs_dry() {
        let mut mem = Memory::new();
        let mut dmac = Dmac::default();
        dmac.write(0x1000_9010, 0x8000_0100);
        dmac.write(0x1000_9020, 3);
        assert_eq!(dmac.write(0x1000_9000, 0x100), Some(VIF1));
        let mut left = vec![7u128, 8];
        dmac.receive(VIF1, &mut mem, &mut || (!left.is_empty()).then(|| left.remove(0)));
        assert_eq!([mem.read128(0x7000_0100), mem.read128(0x7000_0110)], [7, 8], "into scratchpad");
        let c = dmac.channels[VIF1];
        assert_eq!((c.chcr, c.madr, c.qwc), (0, 0x8000_0120, 0));
        assert_eq!(dmac.stat, 1 << VIF1);
    }

    #[test]
    fn chain_follows_cnt_next_ref_call_ret_end() {
        let mut mem = Memory::new();
        put(&mut mem, TAGS, dmatag(1, 1, false, 0)); // cnt: 1 qw, then the next tag
        data(&mut mem, TAGS + 0x10, &[1]);
        put(&mut mem, TAGS + 0x20, dmatag(1, 2, false, TAGS + 0x100)); // next
        data(&mut mem, TAGS + 0x30, &[2]);
        put(&mut mem, TAGS + 0x100, dmatag(2, 3, false, 0x3000)); // ref
        data(&mut mem, 0x3000, &[3, 4]);
        put(&mut mem, TAGS + 0x110, dmatag(0, 5, false, TAGS + 0x200)); // call
        put(&mut mem, TAGS + 0x200, dmatag(1, 6, false, 0)); // ret
        data(&mut mem, TAGS + 0x210, &[5]);
        put(&mut mem, TAGS + 0x120, dmatag(1, 7, false, 0)); // end
        data(&mut mem, TAGS + 0x130, &[6]);
        let mut dmac = Dmac::default();
        dmac.channels[GIF].tadr = TAGS;
        dmac.write(0x1000_A000, 0x105);
        assert_eq!(run(&mut dmac, &mem, GIF), [1, 2, 3, 4, 5, 6]);
        let c = dmac.channels[GIF];
        assert_eq!(c.chcr, 0x7000_0005, "TAG holds the end tag; STR and ASP clear");
        assert_eq!(c.tadr, TAGS + 0x140);
    }

    #[test]
    fn irq_ends_the_chain_when_tie_is_set() {
        let mut mem = Memory::new();
        put(&mut mem, TAGS, dmatag(0, 1, true, 0));
        put(&mut mem, TAGS + 0x10, dmatag(0, 7, false, 0));
        let mut dmac = Dmac::default();
        dmac.channels[GIF].tadr = TAGS;
        dmac.write(0x1000_A000, 0x185);
        run(&mut dmac, &mem, GIF);
        assert_eq!(dmac.channels[GIF].tadr, TAGS + 0x10);
    }

    /// The game's single-packet sends: chain mode, QWC set, TAG written as 0.
    #[test]
    fn chain_started_with_qwc_and_a_refe_tag_sends_only_that() {
        let mut mem = Memory::new();
        data(&mut mem, 0x7000_2000, &[7, 8]);
        let mut dmac = Dmac::default();
        dmac.write(0x1000_A010, 0xF000_2000);
        dmac.write(0x1000_A020, 2);
        dmac.write(0x1000_A000, 0x105);
        assert_eq!(run(&mut dmac, &mem, GIF), [7, 8]);
        assert_eq!(dmac.channels[GIF].madr, 0xF000_2020);
    }

    #[test]
    fn tte_sends_the_upper_half_of_vif_tags() {
        let mut mem = Memory::new();
        mem.write64(TAGS, dmatag(0, 7, false, 0));
        mem.write64(TAGS + 8, 0x5000_0000_0000_0000);
        let mut dmac = Dmac::default();
        dmac.channels[VIF1].tadr = TAGS;
        dmac.write(0x1000_9000, 0x145);
        let mut got = vec![];
        dmac.transfer(VIF1, &mem, &mut |w| got.extend_from_slice(w));
        assert_eq!(got, [0, 0x5000_0000]);
    }

    #[test]
    fn registers_by_address() {
        let mut dmac = Dmac::default();
        assert!(Dmac::owns(0x1000_A030) && Dmac::owns(0x1000_D480) && Dmac::owns(0x1000_E050));
        assert!(!Dmac::owns(0x1000_A060) && !Dmac::owns(STAT) && !Dmac::owns(0x1000_A004));
        dmac.write(0x1000_D480, 0x40);
        assert_eq!(dmac.read(0x1000_D480), 0x40);
        assert_eq!(dmac.write(0x1000_A000, 0x100), Some(GIF));
        assert_eq!(dmac.write(0x1000_A010, 0x100), None);
        assert_eq!(dmac.read(ENABLER), 0x1201);
    }
}
