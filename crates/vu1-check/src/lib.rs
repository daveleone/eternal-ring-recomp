//! Checks VU1 programs compiled by recomp against the interpreter. The
//! build script writes random programs; the tests run each one both ways,
//! from random states, and compare everything a program can change.

#[allow(clippy::all)]
mod programs {
    include!(concat!(env!("OUT_DIR"), "/programs.rs"));
}

pub use programs::{ENTRIES, PROGRAMS};

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::gif::Gif;
    use runtime::gs::Gs;
    use runtime::vu::{DATA_SIZE, State, Vu1};

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 16) as u32
        }
    }

    /// VU1 with the programs in code memory: compiled, or only interpreted.
    fn vu(compiled: bool) -> Vu1 {
        let mut vu = Vu1::default();
        for p in PROGRAMS {
            for (k, &instr) in p.code.iter().enumerate() {
                vu.write_code(p.addr + k, instr);
            }
        }
        if compiled {
            vu.set_programs(PROGRAMS);
        }
        vu
    }

    fn random_state(rng: &mut Rng, start: usize) -> State {
        let mut quad = || [rng.next(), rng.next(), rng.next(), rng.next()];
        let mut s = Vu1::default().state();
        for vf in &mut s.vf[1..] {
            *vf = quad();
        }
        s.acc = quad();
        s.data = (0..DATA_SIZE).map(|_| quad()).collect();
        for vi in &mut s.vi[1..] {
            *vi = rng.next() as u16;
        }
        // A JR through vi13 before any BAL sets it goes back to the start.
        s.vi[13] = start as u16;
        [s.i, s.q, s.p] = [rng.next(), rng.next(), rng.next()];
        s.r = 0x3F80_0000 | rng.next() & 0x7F_FFFF;
        [s.mac, s.status, s.clip] = [rng.next() & 0xFFFF, rng.next() & 0xFFF, rng.next() & 0xFF_FFFF];
        s
    }

    fn run(vu: &mut Vu1, start: Option<usize>) {
        vu.run(start.map(|s| s as u32), 0x123, 0x45, &mut Gif::default(), &mut Gs::default());
    }

    /// From every place a run can start, then twice more with MSCNT.
    #[test]
    fn compiled_programs_do_what_the_interpreter_does() {
        let mut rng = Rng(0x2545_F491_4F6C_DD1D);
        let (mut interpreted, mut compiled) = (vu(false), vu(true));
        let mut runs = 0;
        for entries in &ENTRIES[..ENTRIES.len() - 1] {
            for &start in entries.iter() {
                let state = random_state(&mut rng, entries[0]);
                interpreted.set_state(&state);
                compiled.set_state(&state);
                for start in [Some(start), None, None] {
                    run(&mut interpreted, start);
                    run(&mut compiled, start);
                    assert_eq!(compiled.state(), interpreted.state(), "run {runs} from {start:X?}");
                    runs += 1;
                }
            }
        }
        assert!(runs > 300, "{runs} runs");
    }

    /// A program that never ends stops after the same number of instructions.
    #[test]
    fn a_program_that_never_ends_stops_in_the_same_place() {
        let (mut interpreted, mut compiled) = (vu(false), vu(true));
        let start = ENTRIES[ENTRIES.len() - 1][0];
        run(&mut interpreted, Some(start));
        run(&mut compiled, Some(start));
        assert_eq!(compiled.state(), interpreted.state());
    }

    /// Code written over a compiled program runs as written.
    #[test]
    fn code_written_over_a_program_is_interpreted() {
        let p = &PROGRAMS[0];
        let mut rng = Rng(7);
        let state = random_state(&mut rng, p.addr);
        let (mut interpreted, mut compiled) = (vu(false), vu(true));
        run(&mut compiled, Some(p.addr));
        // IADDIU vi1, vi0, 0x234 at the start, with an upper NOP.
        let changed = 0x2FF << 32 | 0x1001_0234;
        for vu in [&mut interpreted, &mut compiled] {
            vu.write_code(p.addr, changed);
            vu.set_state(&state);
            run(vu, Some(p.addr));
        }
        assert_eq!(compiled.state(), interpreted.state());
    }
}
