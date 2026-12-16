//! SLUS_200.15 virtual addresses and caller ranges.
pub(crate) mod player {
    pub mod character {
        const BASE: u32 = 0x001F_F390;
        /// Counted down at the update's start; the pad is read only at 0.
        pub const BUSY: u32 = BASE + 364;
        /// Non-zero: the update hands over to a scripted move (0x0011CB58).
        pub const SCRIPTED: u32 = BASE + 368;
        /// The key config's button masks (set by 0x00119C08), in key order.
        pub const KEYS: u32 = BASE + 372;
        /// 2 when the pad reports pressures: then movement follows them.
        pub const PAD_MODE: u32 = BASE + 424;
    }

    pub mod camera {
        /// Radians, clamped to the pitch limit.
        pub const PITCH: u32 = 0x001F_F350;
        /// Radians, kept within ±π.
        pub const YAW: u32 = 0x001F_F354;
    }

    /// Non-zero while a message or an event holds the player.
    pub const EVENT: u32 = 0x001F_FAA4;
    /// Non-zero while the in-game pause / inventory menu is open (`0x001F_F890 + 620`).
    pub const MENU_OPEN: u32 = 0x001F_FAFC;
    /// Non-zero while a subscreen (Magic Lab, Save/Load) is active (`0x001F_F890 + 621`).
    pub const SUBSCREEN: u32 = 0x001F_FAFD;
    /// Equipped Magic Ring slot index (`0..=4`, `0x001F_F890 + 609`).
    pub const RING_INDEX: u32 = 0x001F_FAF1;
    /// Five equipped Magic Ring slot IDs (`0x001F_F890 + 610..615`).
    pub const RING_SLOTS: u32 = 0x001F_FAF2;
    /// Pointer to the Magic Ring table (`gp - 21140`), 256 bytes per ring entry.
    pub const RING_TABLE_PTR: u32 = 0x0035_B8DC;
    /// The buttons held this frame (`gp - 21320`), as the update reads them.
    pub const HELD: u32 = 0x0035_B828;
    /// Newly pressed buttons this frame (`gp - 21316`).
    pub const PRESSED: u32 = 0x0035_B82C;
    /// The game's copy of the pad's pressure bytes, in [`PRESSURE_ORDER`].
    pub const PRESSURES: u32 = 0x001F_6598;
}
pub(crate) mod frustum {
    /// `ViewScreen` matrix (`0x00200000 - 3840`): `m00`, `m11` are the focal lengths.
    pub const VIEW_SCREEN: u32 = 0x001F_F100;
    /// Camera world position `[x, y, z]` (`0x00200000 - 3264`).
    pub const CAMERA_POS: u32 = 0x001F_F340;
    /// Primary `ViewScreen * WorldView` matrix (`0x00200000 - 3584`).
    pub const WORLD_SCREEN: u32 = 0x001F_F200;
    /// Secondary `ViewScreen * WorldView` matrix (`0x00200000 - 3520`).
    pub const WORLD_SCREEN_2: u32 = 0x001F_F240;
    /// GP-relative offsets for the current map's draw distance and its square.
    pub const GP_DRAW_DIST: u32 = (-21304i32) as u32;
    pub const GP_DRAW_DIST_SQ: u32 = (-21300i32) as u32;
}
pub(crate) mod prompts {
    /// Where the game keeps the base address for menu sprite pixel/CLUT offsets.
    pub const SPRITE_BASE_PTR: u32 = 0x0035_C500;
    /// Pointers to the menu sprites' headers (`width`, `height`, `pixels`, `clut`).
    pub const SPRITE_TABLE: u32 = 0x01AD_E610;
}
pub(crate) mod pause_menu {
    pub const IMAGE_BASE: u32 = 0x0010_0000;
    /// Pause menu state struct (`0x01AE0000 - 6128`).
    pub const MENU_STATE_ADDR: u32 = 0x01AD_E810;
    /// Pause-menu state dispatcher table (24 × `u32` function pointers).
    pub const STATE_TABLE_ADDR: u32 = 0x0034_8340;
    /// `f_00166CD0`: renders the ornate bronze pillars and stone frame background.
    pub const DRAW_FRAME_BG_ADDR: u32 = 0x0016_6CD0;
    /// Widget 4 (`Settings` submenu: `Options`, `Sound`, `Controller`).
    pub const SETTINGS_WIDGET_ADDR: u32 = 0x0034_39A0;
    /// Animated menu cursor struct (`0x01AE0000 - 5816`).
    pub const CURSOR_STRUCT_ADDR: u32 = 0x01AD_E948;
}
pub(crate) mod rpc {
    /// `sceSifInitCmd` in this game.
    pub const SIF_INIT_CMD: u32 = 0x001D_4028;
    /// The library's own "initialised" flag, in this game's RAM. `sceSifExitRpc`
    /// clears it, so the next init (after an IOP reboot) runs again.
    pub const INITIALISED: u32 = 0x0035_1280;
}
pub(crate) mod widescreen_ui {
    pub const EMITTER_RANGES: &[(u32, u32)] = &[
        (0x0010_8518, 0x0010_8798), // general textured sprite (title menu items)
        (0x0010_8A18, 0x0010_8B40), // general untextured 2-vertex primitive
        (0x0010_9398, 0x0010_9610), // title background strips (skipped by full-width rule)
        (0x0017_7098, 0x0017_72D0), // UI emitter
        (0x0017_8700, 0x0017_89C8), // primary UI textured sprite emitter
        (0x0017_AA60, 0x0017_AB90), // UI emitter
        (0x0017_AB90, 0x0017_ADC0), // UI emitter
        (0x0017_ADC0, 0x0017_B000), // UI filled rectangle
        (0x0017_B000, 0x0017_B380), // UI textured triangle strip (e.g. compass)
        (0x0017_B380, 0x0017_B708), // UI textured triangle strip
    ];
    pub const HUD_LEFT: (u32, u32) = (0x0017_8C60, 0x0017_9A78);
    pub const HUD_RIGHT: (u32, u32) = (0x0017_A300, 0x0017_A898);
    pub const UI: (u32, u32) = (0x0016_4000, 0x0017_C000);
    pub const TITLE: (u32, u32) = (0x0010_1C00, 0x0010_1CC0);
    pub const TITLE_MENU: (u32, u32) = (0x0010_1F20, 0x0010_3160);
    pub const CARD_LOAD: (u32, u32) = (0x001C_2BB8, 0x001C_2FC8);
    pub const CARD_SAVE: (u32, u32) = (0x001C_3CF0, 0x001C_40F0);
    /// Text-rendering helpers (`f_00177858`, `f_00178028`) that invoke `f_00178700`
    /// per glyph. Their callers (including tail-call wrappers `f_001776D8`–`001777F0`)
    /// determine whether the text belongs to the HUD or to a centered menu/dialogue.
    pub const TEXT_HELPER_RANGE: (u32, u32) = (0x0017_7858, 0x0017_8700);
}
