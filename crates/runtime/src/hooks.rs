//! Game functions the runtime replaces. `[[hook]]` in the config names one
//! of these; the recompiler then emits a stub that calls `rt_hook`, or with
//! `before = true` calls it on entry to the translated function.

use crate::{Ctx, Runtime, fmv, frustum, gs, interp, pause_menu, player, sif, tty, widescreen_ui};

/// Runs in place of the game's function; the game's caller resumes when it
/// returns. Arguments and results are in `Ctx`, as for the original. A hook
/// run `before` the function leaves its arguments alone.
pub type Hook = fn(&mut Ctx, &mut Runtime);

const HOOKS: &[(&str, Hook)] = &[
    ("sif_init_rpc", sif::rpc::init),
    ("sif_bind_rpc", sif::rpc::bind),
    ("sif_call_rpc", sif::rpc::call),
    ("tty_write", tty::write),
    ("fmv_play", fmv::play),
    ("gs_set_half_offset", gs::set_half_offset),
    ("gs_view_screen_matrix", gs::view_screen_matrix),
    ("gs_set_fov", gs::set_fov),
    ("frustum_cull_map", frustum::cull_map),
    ("frustum_cull_prop", frustum::cull_prop),
    ("frustum_cull_object", frustum::cull_object),
    ("player_update", player::update),
    ("pause_menu", pause_menu::tick),
    ("ui_text_enter", widescreen_ui::text_enter),
    ("ui_emitter_enter", widescreen_ui::emitter_enter),
    ("ui_send_packet", widescreen_ui::send_packet),
    ("vu1_kick_lit", interp::vu1_kick_lit),
    ("vu1_kick_basic", interp::vu1_kick_basic),
    ("vu1_kick_view", interp::vu1_kick_view),
    ("sky_draw", interp::sky_draw),
    ("sky_drawn", interp::sky_drawn),
];

pub fn find(name: &str) -> Option<Hook> {
    HOOKS.iter().find(|(n, _)| *n == name).map(|&(_, hook)| hook)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique() {
        for (i, (name, _)) in HOOKS.iter().enumerate() {
            assert!(HOOKS[..i].iter().all(|(n, _)| n != name), "{name} twice");
        }
        assert!(find("sif_call_rpc").is_some());
        assert!(find("nope").is_none());
    }
}
