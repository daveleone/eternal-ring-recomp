//! The IOP's R3000A, interpreted: MIPS I without load delays, overflow
//! traps or caches. The sound modules are compiled code that never relies
//! on any of those. `syscall` stops the run and leaves its meaning to the
//! kernel, which is how the modules' calls into the kernel arrive.

use super::memory::Memory;
use r5900::Insn;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cpu {
    pub r: [u32; 32],
    pub hi: u32,
    pub lo: u32,
    pub pc: u32,
    /// The instruction after `pc`: a branch's target while `pc` is its delay slot.
    pub next: u32,
    /// COP0 status, cause and EPC.
    pub status: u32,
    pub cause: u32,
    pub epc: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// `syscall` at this address; `pc` is already past it.
    Syscall(u32),
    /// `break` at this address.
    Break(u32),
    /// An instruction the R3000A does not have, at this address.
    Invalid(u32, u32),
    /// The instructions allowed ran out.
    Done,
}

pub mod reg {
    pub const V0: usize = 2;
    pub const V1: usize = 3;
    pub const A0: usize = 4;
    pub const SP: usize = 29;
    pub const RA: usize = 31;
}

impl Cpu {
    /// Goes on at `pc`.
    pub fn jump(&mut self, pc: u32) {
        self.pc = pc;
        self.next = pc.wrapping_add(4);
    }

    /// Runs up to `budget` instructions; returns why it stopped and how many ran.
    pub fn run(&mut self, mem: &mut Memory, budget: u64) -> (Stop, u64) {
        let mut n = 0;
        while n < budget && mem.dma_started == 0 {
            let pc = self.pc;
            let w = Insn(mem.fetch(pc));
            self.pc = self.next;
            self.next = self.next.wrapping_add(4);
            n += 1;
            if let Some(stop) = self.step(mem, w, pc) {
                return (stop, n);
            }
        }
        (Stop::Done, n)
    }

    fn set(&mut self, r: usize, v: u32) {
        if r != 0 {
            self.r[r] = v;
        }
    }

    fn branch(&mut self, taken: bool, w: Insn, pc: u32) {
        if taken {
            self.next = w.branch_target(pc);
        }
    }

    fn step(&mut self, mem: &mut Memory, w: Insn, pc: u32) -> Option<Stop> {
        let (rs, rt) = (self.r[w.rs()], self.r[w.rt()]);
        let addr = rs.wrapping_add(w.simm() as u32);
        match w.op() {
            0x00 => return self.special(w, pc, rs, rt),
            0x01 => {
                let taken = match w.rt() & 0x11 {
                    0x00 => (rs as i32) < 0,
                    0x01 => (rs as i32) >= 0,
                    0x10 => {
                        self.r[31] = pc.wrapping_add(8);
                        (rs as i32) < 0
                    }
                    _ => {
                        self.r[31] = pc.wrapping_add(8);
                        (rs as i32) >= 0
                    }
                };
                self.branch(taken, w, pc);
            }
            0x02 => self.next = w.jump_target(pc),
            0x03 => {
                self.r[31] = pc.wrapping_add(8);
                self.next = w.jump_target(pc);
            }
            0x04 => self.branch(rs == rt, w, pc),
            0x05 => self.branch(rs != rt, w, pc),
            0x06 => self.branch(rs as i32 <= 0, w, pc),
            0x07 => self.branch(rs as i32 > 0, w, pc),
            0x08 | 0x09 => self.set(w.rt(), addr),
            0x0A => self.set(w.rt(), u32::from((rs as i32) < w.simm())),
            0x0B => self.set(w.rt(), u32::from(rs < w.simm() as u32)),
            0x0C => self.set(w.rt(), rs & u32::from(w.imm())),
            0x0D => self.set(w.rt(), rs | u32::from(w.imm())),
            0x0E => self.set(w.rt(), rs ^ u32::from(w.imm())),
            0x0F => self.set(w.rt(), u32::from(w.imm()) << 16),
            0x10 => match w.rs() {
                0x00 => self.set(w.rt(), self.cop0(w.rd())),
                0x04 => match w.rd() {
                    12 => self.status = rt,
                    13 => self.cause = (self.cause & !0x300) | (rt & 0x300),
                    14 => self.epc = rt,
                    _ => {}
                },
                0x10 if w.funct() == 0x10 => self.status = (self.status & !0xF) | ((self.status >> 2) & 0xF),
                _ => return Some(Stop::Invalid(pc, w.0)),
            },
            0x20 => self.set(w.rt(), mem.read::<1>(addr) as i8 as u32),
            0x21 => self.set(w.rt(), mem.read::<2>(addr) as i16 as u32),
            0x22 => {
                // LWL: the word's high bytes from the aligned word up to addr.
                let shift = (3 - (addr & 3)) * 8;
                let word = mem.read::<4>(addr & !3);
                let keep = if shift == 0 { 0 } else { rt & (u32::MAX >> (32 - shift)) };
                self.set(w.rt(), (word << shift) | keep);
            }
            0x23 => self.set(w.rt(), mem.read::<4>(addr)),
            0x24 => self.set(w.rt(), mem.read::<1>(addr)),
            0x25 => self.set(w.rt(), mem.read::<2>(addr)),
            0x26 => {
                // LWR: the word's low bytes from addr to the end of the aligned word.
                let shift = (addr & 3) * 8;
                let word = mem.read::<4>(addr & !3);
                let keep = if shift == 0 { 0 } else { rt & !(u32::MAX >> shift) };
                self.set(w.rt(), (word >> shift) | keep);
            }
            0x28 => mem.write::<1>(addr, rt),
            0x29 => mem.write::<2>(addr, rt),
            0x2A => {
                let shift = (3 - (addr & 3)) * 8;
                let word = mem.read::<4>(addr & !3);
                let keep = if shift == 0 { 0 } else { word & !(u32::MAX >> shift) };
                mem.write::<4>(addr & !3, (rt >> shift) | keep);
            }
            0x2B => mem.write::<4>(addr, rt),
            0x2E => {
                let shift = (addr & 3) * 8;
                let word = mem.read::<4>(addr & !3);
                let keep = if shift == 0 { 0 } else { word & (u32::MAX >> (32 - shift)) };
                mem.write::<4>(addr & !3, (rt << shift) | keep);
            }
            _ => return Some(Stop::Invalid(pc, w.0)),
        }
        None
    }

    fn cop0(&self, r: usize) -> u32 {
        match r {
            12 => self.status,
            13 => self.cause,
            14 => self.epc,
            // PRId: an R3000A.
            15 => 0x1F,
            _ => 0,
        }
    }

    fn special(&mut self, w: Insn, pc: u32, rs: u32, rt: u32) -> Option<Stop> {
        let rd = w.rd();
        match w.funct() {
            0x00 => self.set(rd, rt << w.sa()),
            0x02 => self.set(rd, rt >> w.sa()),
            0x03 => self.set(rd, ((rt as i32) >> w.sa()) as u32),
            0x04 => self.set(rd, rt << (rs & 31)),
            0x06 => self.set(rd, rt >> (rs & 31)),
            0x07 => self.set(rd, ((rt as i32) >> (rs & 31)) as u32),
            0x08 => self.next = rs,
            0x09 => {
                self.set(rd, pc.wrapping_add(8));
                self.next = rs;
            }
            0x0C => return Some(Stop::Syscall(pc)),
            0x0D => return Some(Stop::Break(pc)),
            0x10 => self.set(rd, self.hi),
            0x11 => self.hi = rs,
            0x12 => self.set(rd, self.lo),
            0x13 => self.lo = rs,
            0x18 => {
                let p = i64::from(rs as i32) * i64::from(rt as i32);
                (self.lo, self.hi) = (p as u32, (p >> 32) as u32);
            }
            0x19 => {
                let p = u64::from(rs) * u64::from(rt);
                (self.lo, self.hi) = (p as u32, (p >> 32) as u32);
            }
            0x1A => {
                let (n, d) = (rs as i32, rt as i32);
                (self.lo, self.hi) = match d {
                    0 => (if n < 0 { 1 } else { u32::MAX }, n as u32),
                    -1 if n == i32::MIN => (n as u32, 0),
                    _ => ((n / d) as u32, (n % d) as u32),
                };
            }
            0x1B => {
                (self.lo, self.hi) = match rt {
                    0 => (u32::MAX, rs),
                    _ => (rs / rt, rs % rt),
                };
            }
            0x20 | 0x21 => self.set(rd, rs.wrapping_add(rt)),
            0x22 | 0x23 => self.set(rd, rs.wrapping_sub(rt)),
            0x24 => self.set(rd, rs & rt),
            0x25 => self.set(rd, rs | rt),
            0x26 => self.set(rd, rs ^ rt),
            0x27 => self.set(rd, !(rs | rt)),
            0x2A => self.set(rd, u32::from((rs as i32) < (rt as i32))),
            0x2B => self.set(rd, u32::from(rs < rt)),
            _ => return Some(Stop::Invalid(pc, w.0)),
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: u32 = 0x1000;
    #[test]
    fn dma_store_ends_slice() {
        let mut cpu = Cpu::default();
        let mut mem = Memory::default();
        cpu.jump(AT);
        cpu.r[1] = 0x1f80_10c8;
        cpu.r[2] = 1 << 24;
        mem.write::<4>(AT, 0xac22_0000); // sw v0,0(at)
        mem.write::<4>(AT + 4, 0x0000_000d);
        assert_eq!(cpu.run(&mut mem, 4096), (Stop::Done, 1));
        assert_eq!(mem.take_dma_started(), 1 << 4);
        assert_eq!(cpu.run(&mut mem, 4096), (Stop::Break(AT + 4), 1));
    }

    fn run(code: &[u32]) -> Cpu {
        let mut mem = Memory::default();
        let mut cpu = Cpu::default();
        run_with(&mut cpu, &mut mem, code);
        cpu
    }

    /// Runs `code` at 0x1000 up to the `break` it must end with.
    fn run_with(cpu: &mut Cpu, mem: &mut Memory, code: &[u32]) {
        for (k, &w) in code.iter().enumerate() {
            mem.write::<4>(AT + 4 * k as u32, w);
        }
        cpu.jump(AT);
        let (stop, _) = cpu.run(mem, 1000);
        assert!(matches!(stop, Stop::Break(_)), "{stop:?}");
    }

    fn i(op: u32, rs: u32, rt: u32, imm: u16) -> u32 {
        op << 26 | rs << 21 | rt << 16 | u32::from(imm)
    }

    fn r(funct: u32, rs: u32, rt: u32, rd: u32, sa: u32) -> u32 {
        rs << 21 | rt << 16 | rd << 11 | sa << 6 | funct
    }

    const BREAK: u32 = 0x0D;
    const NOP: u32 = 0;

    #[test]
    fn arithmetic_and_logic() {
        let cpu = run(&[
            i(0x09, 0, 8, 0xFFFF), // addiu t0, zero, -1
            i(0x0F, 0, 9, 0x1234), // lui t1, 0x1234
            i(0x0D, 9, 9, 0x5678), // ori t1, t1, 0x5678
            r(0x21, 8, 9, 10, 0),  // addu t2, t0, t1
            r(0x2A, 8, 0, 11, 0),  // slt t3, t0, zero
            r(0x2B, 8, 0, 12, 0),  // sltu t4, t0, zero
            r(0x03, 0, 8, 13, 4),  // sra t5, t0, 4
            r(0x02, 0, 8, 14, 28), // srl t6, t0, 28
            r(0x27, 0, 0, 15, 0),  // nor t7, zero, zero
            i(0x09, 0, 0, 5),      // addiu zero, zero, 5
            BREAK,
        ]);
        assert_eq!(cpu.r[10], 0x1234_5677);
        assert_eq!((cpu.r[11], cpu.r[12]), (1, 0));
        assert_eq!((cpu.r[13], cpu.r[14], cpu.r[15]), (u32::MAX, 0xF, u32::MAX));
        assert_eq!(cpu.r[0], 0);
    }

    #[test]
    fn multiply_and_divide() {
        let cpu = run(&[
            i(0x09, 0, 8, 0xFFF9), // addiu t0, zero, -7
            i(0x09, 0, 9, 2),      // addiu t1, zero, 2
            r(0x1A, 8, 9, 0, 0),   // div t0, t1
            r(0x12, 0, 0, 10, 0),  // mflo t2
            r(0x10, 0, 0, 11, 0),  // mfhi t3
            r(0x19, 8, 9, 0, 0),   // multu t0, t1
            r(0x10, 0, 0, 12, 0),  // mfhi t4
            r(0x1B, 9, 0, 0, 0),   // divu t1, zero
            r(0x12, 0, 0, 13, 0),  // mflo t5
            BREAK,
        ]);
        assert_eq!((cpu.r[10] as i32, cpu.r[11] as i32), (-3, -1));
        assert_eq!(cpu.r[12], 1);
        assert_eq!(cpu.r[13], u32::MAX);
    }

    #[test]
    fn branches_run_their_delay_slot() {
        let cpu = run(&[
            i(0x09, 0, 8, 3),                 // addiu t0, zero, 3
            i(0x09, 9, 9, 1),                 // loop: addiu t1, t1, 1
            i(0x09, 8, 8, 0xFFFF),            // addiu t0, t0, -1
            i(0x05, 8, 0, 0xFFFD),            // bne t0, zero, loop
            i(0x09, 10, 10, 1),               // addiu t2, t2, 1 (delay slot)
            0x0C00_0000 | ((AT + 0x20) >> 2), // jal 0x1020
            NOP,
            BREAK,
            r(0x08, 31, 0, 0, 0), // 0x1020: jr ra
            i(0x09, 11, 11, 7),   // addiu t3, t3, 7 (delay slot)
        ]);
        assert_eq!((cpu.r[9], cpu.r[10], cpu.r[11]), (3, 3, 7));
        assert_eq!(cpu.r[31], AT + 0x1C);
    }

    #[test]
    fn loads_and_stores_of_every_width() {
        let mut mem = Memory::default();
        let mut cpu = Cpu::default();
        cpu.r[8] = 0x2000;
        cpu.r[9] = 0x8899_AABB;
        run_with(
            &mut cpu,
            &mut mem,
            &[
                i(0x2B, 8, 9, 0),  // sw t1, 0(t0)
                i(0x20, 8, 10, 0), // lb t2, 0(t0)
                i(0x24, 8, 11, 0), // lbu t3, 0(t0)
                i(0x21, 8, 12, 2), // lh t4, 2(t0)
                i(0x29, 8, 9, 4),  // sh t1, 4(t0)
                i(0x23, 8, 13, 4), // lw t5, 4(t0)
                BREAK,
            ],
        );
        assert_eq!((cpu.r[10], cpu.r[11]), (0xFFFF_FFBB, 0xBB));
        assert_eq!((cpu.r[12], cpu.r[13]), (0xFFFF_8899, 0xAABB));
    }

    #[test]
    fn unaligned_words_through_lwl_lwr_swl_swr() {
        let mut mem = Memory::default();
        mem.write_bytes(0x2000, &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]);
        let mut cpu = Cpu::default();
        cpu.r[8] = 0x2001;
        cpu.r[9] = 0xA1B2_C3D4;
        run_with(
            &mut cpu,
            &mut mem,
            &[
                i(0x22, 8, 10, 3), // lwl t2, 3(t0)
                i(0x26, 8, 10, 0), // lwr t2, 0(t0)
                i(0x2A, 8, 9, 3),  // swl t1, 3(t0)
                i(0x2E, 8, 9, 0),  // swr t1, 0(t0)
                BREAK,
            ],
        );
        assert_eq!(cpu.r[10], 0x5544_3322);
        assert_eq!(mem.read_bytes(0x2000, 8), [0x11, 0xD4, 0xC3, 0xB2, 0xA1, 0x66, 0x77, 0x88]);
    }

    #[test]
    fn syscall_stops_after_moving_on() {
        let mut mem = Memory::default();
        mem.write::<4>(AT, 0x0C);
        let mut cpu = Cpu::default();
        cpu.jump(AT);
        assert_eq!(cpu.run(&mut mem, 10), (Stop::Syscall(AT), 1));
        assert_eq!(cpu.pc, AT + 4);
    }
}
