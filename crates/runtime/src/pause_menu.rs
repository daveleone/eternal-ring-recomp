//! Integrates the native PC Options overlay into Eternal Ring's in-game pause
//! menu (`Settings -> PC Options`) via a `before` hook on `f_00165580`.
//!
//! Widget 4 (`0x003439A0`) holds the `Settings` submenu (`Options`, `Sound`,
//! `Controller`) with 8 static 80-byte label slots. Patching its item count
//! from 3 to 4 and filling slot 3 with `"PC Options"` renders the entry through
//! the game's own UI code. When chosen, the submenu slides out over 16 frames
//! and we transition the pause menu into unused state slot 16 (`0x00348380`),
//! pointing it at `f_00166CD0` so the native ornate pillar frame stays live
//! behind our overlay until the player closes it.

use crate::{Ctx, Runtime};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Pause menu state struct (`0x01AE0000 - 6128`).
const MENU_STATE_ADDR: u32 = 0x01AD_E810;
const STATE_OFF: u32 = 0;
const TIMER_OFF: u32 = 4;
const SETTINGS_SEL_OFF: u32 = 20;
const SUBSTATE_OFF: u32 = 144;
const CLEAR_END_OFF: u32 = 272;

const STATE_MAIN_MENU: u32 = 1;
const STATE_SETTINGS_SUBMENU: u32 = 6;
/// Unused slot in the pause-menu function table (`0x00348340`).
const STATE_PC_OPTIONS: u32 = 16;

/// Pause-menu state dispatcher table (24 × `u32` function pointers).
const STATE_TABLE_ADDR: u32 = 0x0034_8340;
/// `f_00166CD0`: renders the ornate bronze pillars and stone frame background.
const DRAW_FRAME_BG_ADDR: u32 = 0x0016_6CD0;

/// Widget 4 (`Settings` submenu: `Options`, `Sound`, `Controller`).
const SETTINGS_WIDGET_ADDR: u32 = 0x0034_39A0;
const SETTINGS_LABEL_OFFSET: u32 = 16;
const SETTINGS_LABEL_STRIDE: u32 = 80;
const PC_OPTIONS_INDEX: i16 = 3;
const PC_OPTIONS_LABEL: &[u8] = b"PC Options\0";

/// Animated menu cursor struct (`0x01AE0000 - 5816`).
const CURSOR_STRUCT_ADDR: u32 = 0x01AD_E948;
const CURSOR_TARGET_X_OFF: u32 = 8;
const CURSOR_ANIM_OFF: u32 = 28;
const GP_CURSOR_X_OFFSET: i32 = -18028;
const OFFSCREEN_X: u32 = (-1024i32) as u32;

/// Shared bridge between the EE thread's pause-menu hook and the window thread.
#[derive(Debug, Default)]
pub struct PauseMenuBridge {
    /// Set by the game thread when `Settings -> PC Options` finishes sliding out.
    open_requested: AtomicBool,
    /// True while the PC Options overlay is open (from pause menu or hotkey).
    /// Also mutes pad input to the PS2 game so menu navigation never leaks.
    menu_open: Arc<AtomicBool>,
}

impl PauseMenuBridge {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn request_open(&self) {
        self.open_requested.store(true, Ordering::Release);
    }

    pub fn has_open_request(&self) -> bool {
        self.open_requested.load(Ordering::Acquire)
    }

    pub fn take_open_request(&self) -> bool {
        self.open_requested.swap(false, Ordering::AcqRel)
    }

    pub fn set_menu_open(&self, open: bool) {
        self.menu_open.store(open, Ordering::Release);
    }

    pub fn is_menu_open(&self) -> bool {
        self.menu_open.load(Ordering::Acquire)
    }

    pub fn open_flag(&self) -> Arc<AtomicBool> {
        self.menu_open.clone()
    }
}

/// Runs before `f_00165580` (pause-menu frame update).
pub fn tick(ctx: &mut Ctx, rt: &mut Runtime) {
    let Some(bridge) = rt.pause_menu.clone() else {
        return;
    };

    // Idempotently add `PC Options` as slot 3 of the `Settings` submenu and
    // wire unused state 16 to the ornate background frame renderer.
    rt.mem.write8(SETTINGS_WIDGET_ADDR, (PC_OPTIONS_INDEX + 1) as u8);
    let slot_addr = SETTINGS_WIDGET_ADDR + SETTINGS_LABEL_OFFSET + (PC_OPTIONS_INDEX as u32) * SETTINGS_LABEL_STRIDE;
    rt.mem.write_bytes(slot_addr, PC_OPTIONS_LABEL);
    rt.mem.write32(STATE_TABLE_ADDR + STATE_PC_OPTIONS * 4, DRAW_FRAME_BG_ADDR);

    let state = rt.mem.read32(MENU_STATE_ADDR + STATE_OFF);
    if state == STATE_SETTINGS_SUBMENU {
        let sub = rt.mem.read16(MENU_STATE_ADDR + SUBSTATE_OFF) as i16;
        let timer = rt.mem.read32(MENU_STATE_ADDR + TIMER_OFF);
        let sel = rt.mem.read16(MENU_STATE_ADDR + SETTINGS_SEL_OFF) as i16;
        if sub != 0 && timer >= 16 && sel == PC_OPTIONS_INDEX {
            clear_substate(&mut rt.mem);
            hide_game_cursor(ctx, &mut rt.mem);
            rt.mem.write32(MENU_STATE_ADDR + STATE_OFF, STATE_PC_OPTIONS);
            bridge.set_menu_open(true);
            bridge.request_open();
        }
    } else if state == STATE_PC_OPTIONS {
        hide_game_cursor(ctx, &mut rt.mem);
        if !bridge.is_menu_open() {
            clear_substate(&mut rt.mem);
            rt.mem.write32(MENU_STATE_ADDR + STATE_OFF, STATE_MAIN_MENU);
        }
    }
}

/// Matches `f_001663D0`: resets the menu frame timer and clears `144..272`.
fn clear_substate(mem: &mut crate::mem::Memory) {
    mem.write32(MENU_STATE_ADDR + TIMER_OFF, 0);
    for off in (SUBSTATE_OFF..CLEAR_END_OFF).step_by(2) {
        mem.write16(MENU_STATE_ADDR + off, 0);
    }
}

fn hide_game_cursor(ctx: &Ctx, mem: &mut crate::mem::Memory) {
    mem.write32(CURSOR_STRUCT_ADDR + CURSOR_TARGET_X_OFF, OFFSCREEN_X);
    mem.write32(CURSOR_STRUCT_ADDR + CURSOR_ANIM_OFF, 0);
    let gp = ctx.gpr[crate::ctx::reg::GP].lo as u32;
    let cursor_x_addr = gp.wrapping_add(GP_CURSOR_X_OFFSET as u32);
    if cursor_x_addr >= 0x0010_0000 && cursor_x_addr < crate::mem::RAM_SIZE as u32 {
        mem.write32(cursor_x_addr, OFFSCREEN_X);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_runtime() -> (Ctx, Runtime, Arc<PauseMenuBridge>) {
        let mut rt = Runtime::new(&[], &[], "cdrom0:\\SLUS_200.15;1").unwrap();
        let bridge = PauseMenuBridge::new();
        rt.set_pause_menu(bridge.clone());
        let mut ctx = Ctx::default();
        ctx.gpr[crate::ctx::reg::GP].lo = 0x0037_0000;
        (ctx, rt, bridge)
    }

    #[test]
    fn patches_settings_widget_and_enters_and_exits_pc_options() {
        let (mut ctx, mut rt, bridge) = test_runtime();
        rt.mem.write8(SETTINGS_WIDGET_ADDR, 3);
        rt.mem.write32(MENU_STATE_ADDR + STATE_OFF, STATE_SETTINGS_SUBMENU);
        rt.mem.write16(MENU_STATE_ADDR + SUBSTATE_OFF, 1);
        rt.mem.write32(MENU_STATE_ADDR + TIMER_OFF, 16);
        rt.mem.write16(MENU_STATE_ADDR + SETTINGS_SEL_OFF, PC_OPTIONS_INDEX as u16);

        tick(&mut ctx, &mut rt);

        assert_eq!(rt.mem.read8(SETTINGS_WIDGET_ADDR), 4);
        let slot_addr =
            SETTINGS_WIDGET_ADDR + SETTINGS_LABEL_OFFSET + (PC_OPTIONS_INDEX as u32) * SETTINGS_LABEL_STRIDE;
        assert_eq!(rt.mem.read_bytes(slot_addr, PC_OPTIONS_LABEL.len()), PC_OPTIONS_LABEL);
        assert_eq!(rt.mem.read32(STATE_TABLE_ADDR + STATE_PC_OPTIONS * 4), DRAW_FRAME_BG_ADDR);
        assert_eq!(rt.mem.read32(MENU_STATE_ADDR + STATE_OFF), STATE_PC_OPTIONS);
        assert!(bridge.is_menu_open());
        assert!(bridge.take_open_request());

        // While open, stays in state 16.
        tick(&mut ctx, &mut rt);
        assert_eq!(rt.mem.read32(MENU_STATE_ADDR + STATE_OFF), STATE_PC_OPTIONS);

        // Closing the overlay transitions back to main pause menu (state 1).
        bridge.set_menu_open(false);
        tick(&mut ctx, &mut rt);
        assert_eq!(rt.mem.read32(MENU_STATE_ADDR + STATE_OFF), STATE_MAIN_MENU);
    }

    #[test]
    fn other_settings_entries_are_untouched() {
        let (mut ctx, mut rt, bridge) = test_runtime();
        rt.mem.write32(MENU_STATE_ADDR + STATE_OFF, STATE_SETTINGS_SUBMENU);
        rt.mem.write16(MENU_STATE_ADDR + SUBSTATE_OFF, 1);
        rt.mem.write32(MENU_STATE_ADDR + TIMER_OFF, 16);
        rt.mem.write16(MENU_STATE_ADDR + SETTINGS_SEL_OFF, 0); // Options

        tick(&mut ctx, &mut rt);

        assert_eq!(rt.mem.read32(MENU_STATE_ADDR + STATE_OFF), STATE_SETTINGS_SUBMENU);
        assert!(!bridge.is_menu_open());
        assert!(!bridge.has_open_request());
    }
}
