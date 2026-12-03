//! Cutscenes (.PSS files: Sony's MPEG-2 video + audio container).
//!
//! The game decodes them with libmpeg/libipu on the IPU. Instead, the game's
//! playback function gets hooked (see `[[hook]]` in the config) and the file
//! is played with ffmpeg, so the IPU never needs emulating. Until there is a
//! window to show them in, movies are skipped.

use crate::{Ctx, Runtime};

/// Longer than any movie's file name.
const NAME_MAX: u32 = 32;

/// The game's movie player, `play(name, buffer, buffer_size, flag)`:
/// plays `cdrom0:\<name>;1` and returns 1 when it ends. Every caller goes
/// on the same way, played or skipped.
pub fn play(ctx: &mut Ctx, rt: &mut Runtime) {
    let name = ctx.arg(0);
    let name: Vec<u8> = (name..name + NAME_MAX).map(|a| rt.mem.read8(a)).take_while(|&b| b != 0).collect();
    eprintln!("[fmv] {}: skipped, movies are not played yet", String::from_utf8_lossy(&name));
    ctx.set_return(1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctx::reg::{A0, V0};

    #[test]
    fn a_skipped_movie_has_ended() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        rt.mem.write_bytes(0x0035_3FE0, b"AGETEC.PSS\0");
        let mut ctx = Ctx::new();
        ctx.gpr[A0].lo = 0x0035_3FE0;
        play(&mut ctx, &mut rt);
        assert_eq!(ctx.gpr[V0].lo, 1);
    }
}
