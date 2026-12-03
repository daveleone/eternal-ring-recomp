//! The game's console output (`printf` and friends, fd 1 and 2).
//!
//! On a development kit this goes to the debugger through Deci2; here each
//! line goes to stderr, prefixed with `[game]`.

use crate::{Ctx, Runtime};

#[derive(Debug, Default)]
pub struct Tty {
    /// The current line, until its newline arrives.
    line: Vec<u8>,
}

impl Tty {
    /// Returns the complete lines `bytes` ends, without their newlines.
    fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        for &b in bytes {
            match b {
                b'\n' => lines.push(String::from_utf8_lossy(&std::mem::take(&mut self.line)).into_owned()),
                b'\r' => {}
                _ => self.line.push(b),
            }
        }
        lines
    }
}

/// `write(fd, buf, len)` for the console: the C library's only way out.
/// Like the original, any fd but 1 and 2 is an error.
pub fn write(ctx: &mut Ctx, rt: &mut Runtime) {
    let (fd, buf, len) = (ctx.arg(0), ctx.arg(1), ctx.arg(2) as i32);
    if !(fd == 1 || fd == 2) || len < 0 {
        ctx.set_return(-1);
        return;
    }
    let bytes: Vec<u8> = (0..len as u32).map(|i| rt.mem.read8(buf + i)).collect();
    for line in rt.tty.push(&bytes) {
        eprintln!("[game] {line}");
    }
    ctx.set_return(len);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_cut_at_newlines() {
        let mut tty = Tty::default();
        assert!(tty.push(b"Eternal ").is_empty());
        assert_eq!(tty.push(b"Ring\r\nok\n\nnext"), ["Eternal Ring", "ok", ""]);
        assert_eq!(tty.push(b"\n"), ["next"]);
    }

    #[test]
    fn write_returns_the_length_or_minus_one() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        rt.mem.write32(0x1000, u32::from_le_bytes(*b"hi\n\0"));
        let mut ctx = Ctx::new();
        for (fd, expected) in [(1, 3), (2, 3), (3, -1)] {
            ctx.gpr[4].lo = fd;
            ctx.gpr[5].lo = 0x1000;
            ctx.gpr[6].lo = 3;
            write(&mut ctx, &mut rt);
            assert_eq!(ctx.gpr[2].lo, i64::from(expected) as u64, "fd {fd}");
        }
    }
}
