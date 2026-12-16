//! The I/O processor, for the game's sound modules: LIBSD, MODMIDI, MODHSYN,
//! SDRDRV and FSIOPSND run on an interpreted R3000A, and the IOP kernel
//! they call into is written here, in Rust.
//!
//! * Modules load where the game asks for them, relocated, and their calls
//!   into each other are linked as the IOP's loader links them. Calls into
//!   the kernel's libraries end in a `syscall` that the kernel answers.
//! * Threads are scheduled by priority, as the IOP's are, and interrupt
//!   handlers run between instructions. Hardware timers, and DMA transfers
//!   as they end, raise interrupts as IOP time passes; time passes as
//!   instructions run, or at once when every thread waits.
//! * The game's RPC calls to a module's server run the server's function on
//!   its thread, and return what it returns. What modules send to EE memory
//!   waits in [`Iop::take_ee_writes`] until the runtime copies it there.

pub mod cpu;
mod heap;
mod kernel;
pub mod memory;
mod printf;
mod threads;

use crate::audio::buffer::AudioBuffer;
use crate::disc::Disc;
use anyhow::{Context, Result};
use cpu::{Cpu, Stop, reg};
use formats::irx::Irx;
use heap::{Heap, Place};
use memory::{Memory, RAM_SIZE};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::Arc;
use threads::{Interrupts, State, Thread, Timer};

/// The IOP's clock: one instruction a cycle, here.
pub const CLOCK_HZ: u64 = 36_864_000;
/// IOP cycles per 48 kHz SPU2 sample (exact integer: 36,864,000 / 48,000).
const SPU2_CYCLES_PER_SAMPLE: u64 = CLOCK_HZ / crate::audio::spu2::SAMPLE_RATE as u64;
/// Interrupt line for the SPU2's IRQA watchpoint.
pub(super) const SPU2_IRQ: u32 = 9;

/// The kernel's return addresses: each holds a `syscall`, so the kernel
/// hears when a function it called returns.
const THREAD_EXIT: u32 = 0x100;
const START_RETURN: u32 = 0x104;
const RPC_RETURN: u32 = 0x108;
const INTERRUPT_RETURN: u32 = 0x10C;
const SYSCALL: u32 = 0x0000_000C;
/// RAM below this is the kernel's.
const HEAP_START: u32 = 0x1_0000;
/// The most cycles a module's start, or a server's reply, may take.
const LIMIT: u64 = 100_000_000;
/// The most cycles a new module's threads run before the game goes on.
const SETTLE: u64 = 1_000_000;

pub struct Iop {
    pub cpu: Cpu,
    pub mem: Memory,
    heap: Heap,
    /// Kernel functions, by the address of the stub a module calls them through.
    stubs: HashMap<u32, (&'static str, u16)>,
    /// Libraries modules export, with their functions' addresses.
    libraries: BTreeMap<String, Vec<u32>>,
    modules: Vec<Module>,
    threads: Vec<Thread>,
    current: Option<usize>,
    irq: Interrupts,
    timers: [Timer; 6],
    /// When each DMA channel's transfer ends.
    dma_end: [Option<u64>; 14],
    servers: Vec<Server>,
    /// Thread waiting for each queue's requests, by the queue's address.
    queues: BTreeMap<u32, usize>,
    /// What a module's start returned, once it has.
    started: Option<u32>,
    /// What the server function returned, once it has.
    reply: Option<u32>,
    /// IOP cycles since it started.
    now: u64,
    /// Wall-clock target at the last vblank, including time spent in RPCs.
    vblank_cycle: u64,
    /// IOP cycle up to which the SPU2 has been stepped.
    spu2_cycle: u64,
    /// Modules' SIF DMA to the EE: address, data.
    ee_writes: Vec<(u32, Vec<u8>)>,
    dma_id: u32,
    /// What cdvdman reads.
    disc: Rc<Disc>,
    /// Where rendered 48 kHz stereo audio goes when output is enabled.
    audio: Option<Arc<AudioBuffer>>,
    pending_audio: Vec<[i16; 2]>,
    logged: BTreeSet<(&'static str, u16)>,
    debug: DebugStats,
}

/// `ER_AUDIO_DEBUG=1`: what the IOP did, reported once a second of IOP time.
#[derive(Debug, Default)]
struct DebugStats {
    enabled: bool,
    last_report: u64,
    rpc_ok: u32,
    rpc_timeout: u32,
    /// Calls dropped because the server's thread was still in an earlier call.
    rpc_busy: u32,
    last_failed: Option<(u32, u32)>,
    cd_reads: u32,
    cd_errors: u32,
}

struct Module {
    name: String,
    base: u32,
    size: u32,
}

#[derive(Debug, Clone, Copy)]
struct Server {
    id: u32,
    function: u32,
    buffer: u32,
    queue: u32,
}

impl std::fmt::Debug for Iop {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let modules: Vec<&str> = self.modules.iter().map(|m| m.name.as_str()).collect();
        f.debug_struct("Iop").field("modules", &modules).field("now", &self.now).finish_non_exhaustive()
    }
}

impl Default for Iop {
    fn default() -> Self {
        let mut mem = Memory::default();
        for at in [THREAD_EXIT, START_RETURN, RPC_RETURN, INTERRUPT_RETURN] {
            mem.write32(at, SYSCALL);
        }
        let mut heap = Heap::new(HEAP_START, RAM_SIZE as u32);
        let stack = heap.alloc(Place::Highest, 0x2000, 0).unwrap();
        Iop {
            cpu: Cpu::default(),
            mem,
            heap,
            stubs: HashMap::new(),
            libraries: BTreeMap::new(),
            modules: Vec::new(),
            threads: Vec::new(),
            current: None,
            irq: Interrupts::new(stack + 0x2000 - 16),
            timers: Default::default(),
            dma_end: [None; 14],
            servers: Vec::new(),
            queues: BTreeMap::new(),
            started: None,
            reply: None,
            now: 0,
            vblank_cycle: 0,
            spu2_cycle: 0,
            ee_writes: Vec::new(),
            dma_id: 0,
            disc: Rc::default(),
            audio: None,
            pending_audio: Vec::new(),
            logged: BTreeSet::new(),
            debug: DebugStats {
                enabled: std::env::var_os("ER_AUDIO_DEBUG").is_some_and(|v| v != "0"),
                ..Default::default()
            },
        }
    }
}

impl Iop {
    /// Synchronous calls and module startup already advance the IOP and
    /// produce audio between blanks. Charge those cycles against elapsed
    /// time instead of synthesizing them again. Limit catch-up after a very
    /// long blocking call so timers cannot remain frozen indefinitely.
    pub(crate) fn run_vblank(&mut self, elapsed: u64) {
        self.vblank_cycle = (self.vblank_cycle + elapsed).max(self.now.saturating_sub(CLOCK_HZ / 2));
        self.run(self.vblank_cycle.saturating_sub(self.now));
    }

    /// Runs the IOP for `cycles` of its clock.
    pub fn run(&mut self, cycles: u64) {
        let until = self.now + cycles;
        self.run_until(until, |_| false);
        self.flush_audio();
        if self.debug.enabled && self.now - self.debug.last_report >= CLOCK_HZ {
            self.debug.last_report = self.now;
            self.report();
        }
    }

    fn report(&mut self) {
        let threads: Vec<String> = self
            .threads
            .iter()
            .enumerate()
            .filter(|(_, t)| t.state != State::Deleted)
            .map(|(k, t)| {
                let pc = if self.current == Some(k) { self.cpu.pc } else { t.cpu.pc };
                format!("{}:p{}:{:?}@{}", k + 1, t.priority, t.state, self.module_at(pc))
            })
            .collect();
        let d = &mut self.debug;
        let failed = d.last_failed.map_or(String::new(), |(s, f)| format!(" last_failed=0x{s:X}#{f}"));
        let ring_info = match &self.audio {
            Some(a) => {
                let s = a.take_stats();
                format!(
                    "{}({}..{}) und={}/{} evict={}/{} skew={:+}ppm",
                    a.len(),
                    s.min_ring,
                    s.max_ring,
                    s.underrun_events,
                    s.underrun_frames,
                    s.eviction_events,
                    s.evicted_frames,
                    s.skew_ppm,
                )
            }
            None => "0".into(),
        };
        let line = format!(
            "[audio] rpc ok={} timeout={} busy={}{failed} cd={}/{}err | {} | host_ring={} | threads {}",
            d.rpc_ok,
            d.rpc_timeout,
            d.rpc_busy,
            d.cd_reads,
            d.cd_errors,
            self.mem.spu2.debug_summary(),
            ring_info,
            threads.join(" "),
        );
        let d = &mut self.debug;
        (d.rpc_ok, d.rpc_timeout, d.rpc_busy, d.cd_reads, d.cd_errors) = (0, 0, 0, 0, 0);
        eprintln!("{line}");
    }

    /// Runs until `done` or `until`; returns whether `done` became true.
    fn run_until(&mut self, until: u64, done: fn(&Iop) -> bool) -> bool {
        while self.now < until {
            self.step_spu2();
            if done(self) {
                return true;
            }
            self.fire_timers();
            self.start_dma();
            self.finish_dma();
            if self.mem.spu2.take_irq() {
                self.irq.pending |= 1 << SPU2_IRQ;
            }
            self.take_interrupt();
            let next = self.next_event().unwrap_or(u64::MAX).min(until);
            if self.irq.running.is_none() && self.current.is_none() {
                // Every thread waits: time passes until something happens.
                self.now = next.max(self.now);
                continue;
            }
            let (stop, n) = self.cpu.run(&mut self.mem, next.saturating_sub(self.now).max(1));
            self.now += n;
            match stop {
                Stop::Done => {}
                Stop::Syscall(pc) => self.syscall(pc),
                Stop::Break(pc) => self.fault(&format!("break at 0x{pc:08X}")),
                Stop::Invalid(pc, w) => self.fault(&format!("invalid instruction 0x{w:08X} at 0x{pc:08X}")),
            }
        }
        self.step_spu2();
        done(self)
    }

    /// Advances the SPU2 to match [`Self::now`] at 48 kHz.
    fn step_spu2(&mut self) {
        let samples = self.now.saturating_sub(self.spu2_cycle) / SPU2_CYCLES_PER_SAMPLE;
        if samples == 0 {
            return;
        }
        self.spu2_cycle += samples * SPU2_CYCLES_PER_SAMPLE;
        let collect = self.audio.is_some();
        for _ in 0..samples {
            let sample = self.mem.spu2.step_sample();
            if collect {
                self.pending_audio.push(sample);
            }
        }
        if self.mem.spu2.take_irq() {
            self.irq.pending |= 1 << SPU2_IRQ;
        }
    }

    fn flush_audio(&mut self) {
        if let Some(buffer) = &self.audio
            && !self.pending_audio.is_empty()
        {
            // Boot and sound-bank init can run hundreds of milliseconds of
            // silent IOP RPCs in a single frame; drop excess pure silence once
            // already well ahead of wall time instead of flooding the ring.
            // Credit only the dropped samples to `vblank_cycle` so any earlier
            // non-silent audio still waits for real time to catch up.
            let silence_lead = CLOCK_HZ / 10;
            if self.now > self.vblank_cycle + silence_lead && self.pending_audio.iter().all(|&s| s == [0, 0]) {
                let dropped = self.pending_audio.len() as u64 * SPU2_CYCLES_PER_SAMPLE;
                self.vblank_cycle = (self.vblank_cycle + dropped).min(self.now);
                self.pending_audio.clear();
                return;
            }
            buffer.push(&self.pending_audio);
            self.pending_audio.clear();
        }
    }

    fn syscall(&mut self, pc: u32) {
        match pc {
            THREAD_EXIT => self.exit_thread(),
            START_RETURN => {
                self.started = Some(self.cpu.r[reg::V0]);
                if let Some(t) = self.current {
                    self.threads[t].state = State::Deleted;
                    self.heap.free(self.threads[t].stack);
                }
                self.schedule();
            }
            RPC_RETURN => self.rpc_return(),
            INTERRUPT_RETURN => self.interrupt_return(),
            _ => {
                let ra = self.cpu.r[reg::RA];
                self.cpu.jump(ra);
                let Some(&(library, index)) = self.stubs.get(&pc) else {
                    return self.fault(&format!("syscall at 0x{pc:08X}"));
                };
                match self.kernel(library, index) {
                    Some(v) => self.cpu.r[reg::V0] = v,
                    // The thread waits; it gets 0 when it runs again.
                    None => self.cpu.r[reg::V0] = 0,
                }
                self.schedule();
            }
        }
    }

    /// A thread did something the IOP would stop it for: it stops.
    fn fault(&mut self, what: &str) {
        eprintln!("[iop] {what} ({}): the thread stops", self.module_at(self.cpu.pc));
        if self.irq.running.is_some() {
            self.interrupt_return();
        } else {
            self.exit_thread();
        }
    }

    fn module_at(&self, addr: u32) -> String {
        match self.modules.iter().find(|m| (m.base..m.base + m.size).contains(&(addr & 0x1F_FFFF))) {
            Some(m) => format!("{} + 0x{:X}", m.name, (addr & 0x1F_FFFF) - m.base),
            None => format!("0x{addr:08X}"),
        }
    }

    /// A module the game loads that is replaced by Rust: it gets an ID, and
    /// nothing of it runs.
    pub fn replaced(&mut self, name: &str) -> u32 {
        self.modules.push(Module { name: name.into(), base: 0, size: 0 });
        self.modules.len() as u32
    }

    /// Loads a module, links it, and runs its start function with `args`
    /// (NUL-separated). Returns the module's ID.
    pub fn load(&mut self, path: &str, data: &[u8], args: &[u8]) -> Result<u32> {
        let irx = Irx::parse(data).with_context(|| format!("reading {path}"))?;
        let base = self.heap.alloc(Place::Lowest, irx.size(), 0x1_0000).context("no IOP memory left for the module")?;
        self.mem.write_bytes(base, &irx.load(base));
        for import in irx.imports() {
            let exported = self.libraries.get(&import.library);
            let library = kernel::library(&import.library);
            for (stub, index) in import.stubs {
                let at = base + stub;
                match exported.and_then(|f| f.get(usize::from(index))) {
                    Some(&f) => self.mem.write32(at, 0x0800_0000 | ((f >> 2) & 0x03FF_FFFF)),
                    None => {
                        self.mem.write32(at, SYSCALL);
                        self.stubs.insert(at, (library, index));
                    }
                }
            }
        }
        self.modules.push(Module { name: irx.name.clone(), base, size: irx.size() });
        let id = self.modules.len() as u32;
        eprintln!(
            "[iop] {path}: {} version {:X}.{:02X} at 0x{base:05X}",
            irx.name,
            irx.version >> 8,
            irx.version & 0xFF
        );

        // argv: the path, then the arguments.
        let words: Vec<&[u8]> =
            std::iter::once(path.as_bytes()).chain(args.split(|&b| b == 0).filter(|a| !a.is_empty())).collect();
        let strings: usize = words.iter().map(|w| w.len() + 1).sum();
        let argv = self
            .heap
            .alloc(Place::Lowest, (4 * (words.len() + 1) + strings) as u32, 0)
            .context("no IOP memory left")?;
        let mut text = argv + 4 * (words.len() as u32 + 1);
        for (k, w) in words.iter().enumerate() {
            self.mem.write32(argv + 4 * k as u32, text);
            self.mem.write_bytes(text, w);
            self.mem.write_bytes(text + w.len() as u32, &[0]);
            text += w.len() as u32 + 1;
        }
        self.mem.write32(argv + 4 * words.len() as u32, 0);

        let t = self.new_thread(base + irx.entry, 8, 0x1000, base + irx.gp)?;
        let cpu = &mut self.threads[t].cpu;
        cpu.r[reg::A0] = words.len() as u32;
        cpu.r[reg::A0 + 1] = argv;
        cpu.r[reg::RA] = START_RETURN;
        self.ready(t);
        self.schedule();
        self.started = None;
        if !self.run_until(self.now + LIMIT, |iop| iop.started.is_some()) {
            anyhow::bail!("{path}: its start function did not return");
        }
        // Not resident: the module is gone.
        if self.started.unwrap_or(0) & 3 == 1 {
            self.heap.free(base);
            self.modules.last_mut().unwrap().size = 0;
        }
        // Threads it started get going, so its RPC servers are there when
        // the game binds them.
        self.run_until(self.now + SETTLE, Iop::idle);
        // Boot-time module initialization synthesizes silent settle cycles
        // before the game starts playing; drop pure silence so the host ring
        // does not start pre-filled with stale latency.
        if self.pending_audio.iter().all(|&s| s == [0, 0]) {
            self.pending_audio.clear();
            self.vblank_cycle = self.vblank_cycle.max(self.now);
        } else {
            self.flush_audio();
        }
        Ok(id)
    }

    /// Every thread waits.
    fn idle(&self) -> bool {
        self.current.is_none() && self.irq.running.is_none()
    }

    pub fn insert_disc(&mut self, disc: Rc<Disc>) {
        self.disc = disc;
    }

    pub fn set_audio_buffer(&mut self, buffer: Arc<AudioBuffer>) {
        self.audio = Some(buffer);
    }

    pub fn has_server(&self, id: u32) -> bool {
        self.servers.iter().any(|s| s.id == id)
    }

    /// An RPC call to a module's server: `send` goes to the server's
    /// buffer, its function runs on the server's thread, and the bytes at
    /// the address it returns come back. None if there is no such server,
    /// or it did not answer.
    pub fn call(&mut self, server: u32, function: u32, send: &[u8], receive_size: u32) -> Option<Vec<u8>> {
        let s = *self.servers.iter().find(|s| s.id == server)?;
        let Some(&t) = self.queues.get(&s.queue) else {
            eprintln!("[iop] server 0x{server:X} has no thread");
            return None;
        };
        // Still in a call that did not answer.
        if self.threads[t].state != State::Rpc {
            self.debug.rpc_busy += 1;
            self.debug.last_failed = Some((server, function));
            return None;
        }
        self.mem.write_bytes(s.buffer, send);
        let thread = &mut self.threads[t];
        thread.rpc = Some(thread.cpu.clone());
        let cpu = &mut thread.cpu;
        cpu.jump(s.function);
        cpu.r[reg::A0] = function;
        cpu.r[reg::A0 + 1] = s.buffer;
        cpu.r[reg::A0 + 2] = send.len() as u32;
        cpu.r[reg::RA] = RPC_RETURN;
        self.ready(t);
        self.schedule();
        self.reply = None;
        if !self.run_until(self.now + LIMIT, |iop| iop.reply.is_some()) {
            eprintln!(
                "[iop] server 0x{server:X} did not answer function {function}: at {}, interrupts {}",
                self.module_at(self.cpu.pc),
                if self.irq.running.is_some() { "running" } else { "idle" }
            );
            self.debug.rpc_timeout += 1;
            self.debug.last_failed = Some((server, function));
            self.flush_audio();
            return None;
        }
        self.debug.rpc_ok += 1;
        self.flush_audio();
        let at = self.reply.unwrap_or(0);
        Some(if at == 0 { Vec::new() } else { self.mem.read_bytes(at, receive_size as usize) })
    }

    fn rpc_return(&mut self) {
        self.reply = Some(self.cpu.r[reg::V0]);
        if let Some(t) = self.current {
            if let Some(cpu) = self.threads[t].rpc.take() {
                self.cpu = cpu;
            }
            self.threads[t].state = State::Rpc;
        }
        self.schedule();
    }

    /// IOP memory for the game (`sceSifAllocIopHeap`); 0 if there is none.
    pub fn alloc(&mut self, size: u32) -> u32 {
        self.heap.alloc(Place::Lowest, size, 0).unwrap_or(0)
    }

    pub fn free(&mut self, addr: u32) -> bool {
        self.heap.free(addr & 0x1F_FFFF)
    }

    /// Data the EE sends to IOP memory.
    pub fn write(&mut self, addr: u32, data: &[u8]) {
        self.mem.write_bytes(addr & 0x1F_FFFF, data);
    }

    /// What modules sent to EE memory since the last call: address, data.
    pub fn take_ee_writes(&mut self) -> Vec<(u32, Vec<u8>)> {
        std::mem::take(&mut self.ee_writes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use formats::irx::testing::build;

    #[test]
    fn vblank_counts_audio_rendered_between_blanks_once() {
        let mut iop = Iop::default();
        let audio = Arc::new(AudioBuffer::default());
        iop.set_audio_buffer(audio.clone());
        let tick = CLOCK_HZ / 60;
        iop.run_vblank(tick);
        iop.run(tick / 4);
        iop.run_vblank(tick);
        assert_eq!(audio.len(), 1600);
        iop.run(tick + tick / 2);
        iop.run_vblank(tick);
        iop.run_vblank(tick);
        assert_eq!(audio.len(), 3200);
    }

    #[test]
    fn dropping_silent_burst_preserves_debt_for_earlier_audio() {
        let mut iop = Iop::default();
        let audio = Arc::new(AudioBuffer::default());
        iop.set_audio_buffer(audio.clone());
        let burst = CLOCK_HZ / 4; // 250 ms = 12,000 samples
        iop.pending_audio.resize(12_000, [1000, -1000]);
        iop.now = burst;
        iop.spu2_cycle = burst;
        iop.flush_audio();
        assert_eq!(audio.len(), 12_000);
        // A subsequent tiny silent RPC must only credit its own dropped samples,
        // never forgiving the 250 ms of non-silent audio already queued.
        iop.pending_audio.resize(10, [0, 0]);
        iop.now += 10 * SPU2_CYCLES_PER_SAMPLE;
        iop.spu2_cycle = iop.now;
        iop.flush_audio();
        assert_eq!(audio.len(), 12_000);
        // Next vblank advances vblank_cycle by 1/60 s, still behind `now`, so no extra samples.
        iop.run_vblank(CLOCK_HZ / 60);
        assert_eq!(audio.len(), 12_000);
    }

    const V0: u32 = 2;
    const A0: u32 = 4;
    const A1: u32 = 5;
    const A2: u32 = 6;
    const A3: u32 = 7;
    const T0: u32 = 8;
    const SP: u32 = 29;
    const RA: u32 = 31;
    const IMPORT_MAGIC: u32 = 0x41E0_0000;

    fn imm(op: u32, rs: u32, rt: u32, imm: u32) -> u32 {
        op << 26 | rs << 21 | rt << 16 | (imm & 0xFFFF)
    }

    /// Assembles a module linked at 0.
    #[derive(Default)]
    struct Asm {
        code: Vec<u32>,
        relocations: Vec<(u32, u8)>,
    }

    impl Asm {
        fn org(&mut self, at: u32) {
            assert!(4 * self.code.len() as u32 <= at);
            self.code.resize(at as usize / 4, 0);
        }
        fn op(&mut self, w: u32) {
            self.code.push(w);
        }
        fn reloc(&mut self, kind: u8) {
            self.relocations.push((4 * self.code.len() as u32, kind));
        }
        fn la(&mut self, r: u32, addr: u32) {
            self.reloc(5);
            self.op(imm(0x0F, 0, r, addr >> 16));
            self.reloc(6);
            self.op(imm(0x09, r, r, addr));
        }
        fn call(&mut self, f: u32) {
            self.reloc(4);
            self.op(3 << 26 | f >> 2);
            self.op(0);
        }
        fn word(&mut self, w: u32) {
            self.reloc(2);
            self.op(w);
        }
        /// A library's stub table: functions by index, at `at + 20 + 8k`.
        fn imports(&mut self, at: u32, library: &str, functions: &[u16]) {
            self.org(at);
            let mut name = [0u8; 8];
            name[..library.len()].copy_from_slice(library.as_bytes());
            let name =
                [u32::from_le_bytes(name[..4].try_into().unwrap()), u32::from_le_bytes(name[4..].try_into().unwrap())];
            self.code.extend([IMPORT_MAGIC, 0, 0x0101, name[0], name[1]]);
            for &f in functions {
                self.code.extend([RA << 21 | 8, 0x2400_0000 | u32::from(f)]);
            }
            self.code.extend([0, 0]);
        }
    }

    /// Starts a thread that serves RPC 0x1234 with a function that adds the
    /// function number to the first word it is sent and sends that back.
    fn server_module() -> Vec<u8> {
        const THREAD: u32 = 0x80;
        const FUNCTION: u32 = 0x100;
        const PARAM: u32 = 0x120;
        const THBASE: u32 = 0x140;
        const SIFCMD: u32 = 0x180;
        const SERVER: u32 = 0x200;
        const BUFFER: u32 = 0x240;
        const QUEUE: u32 = 0x260;
        let (create_thread, start_thread) = (THBASE + 20, THBASE + 28);
        let (set_queue, register, rpc_loop) = (SIFCMD + 20, SIFCMD + 28, SIFCMD + 36);

        let mut a = Asm::default();
        a.org(8);
        a.op(imm(0x09, SP, SP, -32i32 as u32));
        a.op(imm(0x2B, SP, RA, 28));
        a.la(A0, PARAM);
        a.call(create_thread);
        a.op(V0 << 16 | A0 << 11 | 0x21); // addu a0, zero, v0
        a.op(A1 << 11 | 0x21); // addu a1, zero, zero
        a.call(start_thread);
        a.op(imm(0x23, SP, RA, 28));
        a.op(imm(0x09, SP, SP, 32));
        a.op(RA << 21 | 8);
        a.op(V0 << 11 | 0x21); // resident

        a.org(THREAD);
        a.op(imm(0x09, SP, SP, -32i32 as u32));
        a.la(A0, QUEUE);
        a.op(A1 << 11 | 0x21);
        a.call(set_queue);
        a.la(A0, SERVER);
        a.op(imm(0x0D, 0, A1, 0x1234));
        a.la(A2, FUNCTION);
        a.la(A3, BUFFER);
        a.la(T0, QUEUE);
        a.op(imm(0x2B, SP, T0, 24));
        a.call(register);
        a.la(A0, QUEUE);
        a.call(rpc_loop);

        a.org(FUNCTION);
        a.op(imm(0x23, A1, T0, 0));
        a.op(T0 << 21 | A0 << 16 | T0 << 11 | 0x21);
        a.op(imm(0x2B, A1, T0, 0));
        a.op(RA << 21 | 8);
        a.op(A1 << 21 | V0 << 11 | 0x21); // addu v0, a1, zero

        a.org(PARAM);
        a.code.extend([0, 0]);
        a.word(THREAD);
        a.code.extend([0x800, 20]);
        a.imports(THBASE, "thbase", &[4, 6]);
        a.imports(SIFCMD, "sifcmd", &[19, 17, 22]);
        a.org(SERVER);
        build("rpc_test", &a.code, 0x40, &a.relocations)
    }

    #[test]
    fn a_module_serves_rpc_calls_from_its_thread() {
        let mut iop = Iop::default();
        assert!(!iop.has_server(0x1234));
        let id = iop.load("host:rpc.irx", &server_module(), b"").unwrap();
        assert_eq!(id, 1);
        assert!(iop.has_server(0x1234));
        assert_eq!(iop.call(0x1234, 5, &10u32.to_le_bytes(), 4), Some(15u32.to_le_bytes().to_vec()));
        assert_eq!(iop.call(0x1234, 2, &40u32.to_le_bytes(), 4), Some(42u32.to_le_bytes().to_vec()));
        assert_eq!(iop.call(0x9999, 2, &[], 4), None, "no such server");
    }
}
