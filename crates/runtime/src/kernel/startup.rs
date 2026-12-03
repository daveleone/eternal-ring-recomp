//! The main thread's memory: stack, heap and program arguments, set up by
//! the startup code (crt0) before `main`.

use crate::mem::{Memory, RAM_SIZE};

/// Left free at the top of a thread's stack: the room the kernel keeps for
/// the thread's saved registers.
pub(super) const STACK_RESERVE: u32 = 0x2A0;
/// `argv` has room for this many pointers in the startup code's `_args`.
const MAX_ARGS: u32 = 16;
/// Bytes for the argument strings in `_args`, after `argc` and `argv`.
const ARGS_PAYLOAD: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainThread {
    pub gp: u32,
    pub stack_base: u32,
    pub stack_top: u32,
    /// Where the thread goes when `main` returns into it (crt0's `_root`).
    pub root: u32,
    pub heap_start: u32,
    pub heap_end: u32,
}

/// `SetupThread(gp, stack, stack_size, args, root)`: returns the stack
/// pointer. A stack of -1 means at the top of RAM. `args` receives `argc`,
/// `argv` and the strings.
pub(super) fn setup(
    mem: &mut Memory,
    [gp, stack, stack_size, args, root]: [u32; 5],
    argv: &[&str],
) -> (MainThread, u32) {
    let (stack_base, stack_top) = if stack == u32::MAX {
        (RAM_SIZE as u32 - stack_size, RAM_SIZE as u32)
    } else {
        (stack, stack.wrapping_add(stack_size))
    };
    if args != 0 {
        write_args(mem, args, argv);
    }
    // Until SetupHeap: the heap runs up to the stack.
    let thread = MainThread { gp, stack_base, stack_top, root, heap_start: 0, heap_end: stack_base };
    (thread, stack_top - STACK_RESERVE)
}

/// `SetupHeap(start, size)`: returns the end of the heap. A size of -1 means
/// up to the main thread's stack.
pub(super) fn setup_heap(thread: &mut MainThread, start: u32, size: u32) -> u32 {
    thread.heap_start = start;
    thread.heap_end = if size == u32::MAX { thread.stack_base } else { start.wrapping_add(size) };
    thread.heap_end
}

/// `argc`, then `argv[MAX_ARGS]` (null after the last), then the strings.
fn write_args(mem: &mut Memory, args: u32, argv: &[&str]) {
    let argc = argv.len().min(MAX_ARGS as usize - 1) as u32;
    mem.write32(args, argc);
    let mut payload = args + 4 + 4 * MAX_ARGS;
    let payload_end = payload + ARGS_PAYLOAD as u32;
    for (i, arg) in argv.iter().take(argc as usize).enumerate() {
        let bytes = &arg.as_bytes()[..arg.len().min((payload_end - payload) as usize - 1)];
        mem.write32(args + 4 + 4 * i as u32, payload);
        for (j, &b) in bytes.iter().chain(&[0]).enumerate() {
            mem.write8(payload + j as u32, b);
        }
        payload += bytes.len() as u32 + 1;
    }
    mem.write32(args + 4 + 4 * argc, 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(mem: &Memory, addr: u32) -> String {
        (addr..).map(|a| mem.read8(a)).take_while(|&b| b != 0).map(char::from).collect()
    }

    #[test]
    fn stack_at_the_top_of_ram() {
        let mut mem = Memory::new();
        let (thread, sp) = setup(&mut mem, [0x0036_0B70, u32::MAX, 0x0010_0000, 0, 0x0010_00B8], &[]);

        assert_eq!((thread.stack_base, thread.stack_top), (0x01F0_0000, 0x0200_0000));
        assert_eq!(sp, 0x0200_0000 - STACK_RESERVE);
        assert_eq!(sp % 16, 0, "the stack pointer stays 16-byte aligned");
        assert_eq!(thread.heap_end, thread.stack_base);
    }

    #[test]
    fn stack_given_by_the_game() {
        let mut mem = Memory::new();
        let (thread, sp) = setup(&mut mem, [0, 0x0100_0000, 0x8000, 0, 0], &[]);

        assert_eq!((thread.stack_base, thread.stack_top), (0x0100_0000, 0x0100_8000));
        assert_eq!(sp, 0x0100_8000 - STACK_RESERVE);
    }

    #[test]
    fn arguments() {
        let mut mem = Memory::new();
        let args = 0x0035_C580;
        setup(&mut mem, [0, u32::MAX, 0x1000, args, 0], &[r"cdrom0:\SLUS_200.15;1", "-x"]);

        assert_eq!(mem.read32(args), 2);
        assert_eq!(string(&mem, mem.read32(args + 4)), r"cdrom0:\SLUS_200.15;1");
        assert_eq!(string(&mem, mem.read32(args + 8)), "-x");
        assert_eq!(mem.read32(args + 12), 0, "argv ends with a null pointer");
        assert!(mem.read32(args + 4) >= args + 4 + 4 * MAX_ARGS, "strings come after argv");
    }

    #[test]
    fn heap() {
        let mut mem = Memory::new();
        let (mut thread, _) = setup(&mut mem, [0, u32::MAX, 0x0010_0000, 0, 0], &[]);

        assert_eq!(setup_heap(&mut thread, 0x01B7_BAA0, u32::MAX), 0x01F0_0000, "up to the stack");
        assert_eq!(setup_heap(&mut thread, 0x0100_0000, 0x1000), 0x0100_1000);
    }
}
