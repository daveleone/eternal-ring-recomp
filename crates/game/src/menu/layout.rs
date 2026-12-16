use super::*;

pub(super) const HDR_X: i32 = 276;
pub(super) const HDR_Y: i32 = 16;
pub(super) const HDR_W: i32 = 408;
pub(super) const HDR_H: i32 = 38;

pub(super) const BOX_X: i32 = 50;
pub(super) const BOX_W: i32 = 860;
pub(super) const TOP_Y: i32 = 66;
pub(super) const TOP_H: i32 = 304;
pub(super) const DESC_Y: i32 = 376;
pub(super) const DESC_H: i32 = 106;

pub(super) const TAB_Y: i32 = 74;
pub(super) const TAB_H: i32 = 26;
pub(super) const TAB_W: i32 = 172;
/// Left edges of the tabs, in [`Tab::ALL`] order.
pub(super) const TAB_X: [i32; 3] = [190, 394, 598];

pub(super) const LIST_X: i32 = 68;
pub(super) const LIST_Y: i32 = 112;
pub(super) const LIST_W: i32 = 816;
pub(super) const ROW_H: i32 = 28;
pub(super) const ROW_PITCH: i32 = 31;
pub(super) const VISIBLE_ROWS: usize = 8;

/// X position where value controls begin on each row.
pub(super) const VAL_X: i32 = 550;
pub(super) const VAL_MID_X: i32 = 716;

/// The game draws its menus on a 640 × 448 frame; its art is scaled by this
/// much to sit on this canvas as it sits on a 16:9 screen.
pub(super) const ART_SX: f32 = 1.25;
pub(super) const ART_SY: f32 = 1.2;

type Icon = Arc<[[u8; 4]]>;
fn cached_icon(code: InputCode, accent: [u8; 4]) -> Icon {
    type Cache = std::collections::HashMap<(InputCode, [u8; 4]), Icon>;
    thread_local! {static CACHE:std::cell::RefCell<Cache>=Default::default();}
    CACHE.with_borrow_mut(|icons| {
        icons
            .entry((code, accent))
            .or_insert_with(|| prompts::render_prompt_icon(&code.to_prompt_icon(), accent).into())
            .clone()
    })
}
pub(super) fn draw_tabs(canvas: &mut Canvas<'_>, active: Tab, device: InputDevice) {
    let text_y = TAB_Y + 3;
    let last = TAB_X[TAB_X.len() - 1];
    match device {
        InputDevice::Gamepad => {
            canvas.draw_text(TAB_X[0] - 52, TAB_Y + 7, "[L1]", 1, [142, 128, 96, 255]);
            canvas.draw_text(last + TAB_W + 14, TAB_Y + 7, "[R1]", 1, [142, 128, 96, 255]);
        }
        InputDevice::KeyboardMouse => {
            let tab_icon = cached_icon(InputCode::Key(KeyCode::Tab), ACCENT_NEUTRAL);
            canvas.draw_rgba_icon(&tab_icon, last + TAB_W + 14, TAB_Y + 1, 24, 24, [255; 4]);
        }
    }
    for (i, (tab, x)) in Tab::ALL.into_iter().zip(TAB_X).enumerate() {
        let col = if tab == active { [252, 252, 252, 255] } else { [104, 104, 108, 255] };
        canvas.draw_text_er_centered(x + TAB_W / 2, text_y, tab.title(), 2, col);
        if i > 0 {
            canvas.draw_text_er_centered(x - (TAB_X[i] - TAB_X[i - 1] - TAB_W) / 2, text_y, "|", 0, [96, 84, 58, 255]);
        }
    }

    // Subtle antique-gold bar beneath the active tab.
    let uw = canvas.text_width_er(active.title(), 2) + 12;
    let ux = TAB_X[active.index()] + (TAB_W - uw) / 2;
    canvas.draw_hline(ux, TAB_Y + TAB_H + 1, uw, [212, 184, 118, 255]);
    canvas.draw_hline(ux + 4, TAB_Y + TAB_H + 2, uw - 8, [120, 98, 56, 220]);

    // Fine bronze separator between tabs and rows.
    canvas.draw_hline(BOX_X + 18, TAB_Y + TAB_H + 4, BOX_W - 36, [74, 62, 38, 210]);
}

pub(super) fn draw_row(
    canvas: &mut Canvas<'_>,
    y: i32,
    row: RowKind,
    cfg: &Config,
    selected: bool,
    listening: bool,
    pulse: f32,
) {
    if let RowKind::Section(title) = row {
        draw_section(canvas, y, title);
        return;
    }

    let dimmed = is_dimmed(row, cfg);

    // Eternal Ring metallic silver-gold arrowhead cursor on the left margin.
    if selected {
        canvas.draw_arrowhead_cursor(BOX_X + 14, y + ROW_H / 2);
    }

    let text_y = y + 4;
    let label_col = if dimmed {
        if selected { [134, 134, 138, 255] } else { [92, 92, 96, 255] }
    } else if selected {
        [194, 236, 242, 255]
    } else {
        [152, 206, 216, 255]
    };
    canvas.draw_text_er(BOX_X + 52, text_y, row_label(row), 2, label_col);

    if listening {
        let boost = (pulse * 32.0) as u8;
        let col = [255, 222u8.saturating_add(boost), 96, 255];
        canvas.draw_text_er_centered(VAL_MID_X, text_y, "Press Key...", 2, col);
        return;
    }

    let active_white = if dimmed { [116, 116, 120, 255] } else { [252, 252, 252, 255] };
    let inactive_grey = [76, 76, 80, 255];

    match row_widget(row, cfg) {
        ValueWidget::OnOff(on) if canvas.art.is_some() => {
            let (on_col, off_col) = if on { (active_white, inactive_grey) } else { (inactive_grey, active_white) };
            canvas.draw_sprite(Sprite::OnOff, [0.0, 0.0, 64.0, 32.0], VAL_X + 34, y - 5, on_col);
            canvas.draw_sprite(Sprite::OnOff, [0.0, 32.0, 64.0, 32.0], VAL_X + 204, y - 5, off_col);
        }
        ValueWidget::OnOff(on) => {
            canvas.draw_text_slanted_bold(
                VAL_X + 46,
                text_y - 1,
                "ON",
                4,
                if on { active_white } else { inactive_grey },
            );
            canvas.draw_text_slanted_bold(
                VAL_X + 178,
                text_y - 1,
                "OFF",
                4,
                if !on { active_white } else { inactive_grey },
            );
        }
        ValueWidget::Pair(left, right, second) => {
            canvas.draw_text_er_centered(
                VAL_X + 74,
                text_y,
                left,
                1,
                if !second { active_white } else { inactive_grey },
            );
            canvas.draw_text_er_centered(
                VAL_X + 244,
                text_y,
                right,
                1,
                if second { active_white } else { inactive_grey },
            );
        }
        ValueWidget::Gauge(frac) => {
            canvas.draw_er_gauge(VAL_X + 14, y + 6, frac, dimmed);
        }
        ValueWidget::Stepper(text) => {
            let display = if selected && !dimmed { format!("< {text} >") } else { text };
            canvas.draw_text_er_centered(VAL_MID_X, text_y, &display, 1, active_white);
        }
        ValueWidget::Input(code, action) => {
            let text = input_label(code);
            let col = if dimmed {
                [108, 108, 112, 255]
            } else if selected {
                [248, 238, 118, 255]
            } else {
                [232, 232, 236, 255]
            };
            let accent = match action {
                Action::Cross => ACCENT_CROSS,
                Action::Circle => ACCENT_CIRCLE,
                Action::Triangle => ACCENT_TRIANGLE,
                Action::Square => ACCENT_SQUARE,
                Action::Select => ACCENT_SELECT,
                _ => ACCENT_NEUTRAL,
            };
            let icon = cached_icon(code, accent);
            let tint = if dimmed { [128, 128, 132, 180] } else { [255; 4] };
            let text_w = canvas.text_width_er(&text, 2);
            let icon_w = 24;
            let gap = 10;
            let start_x = VAL_MID_X - (icon_w + gap + text_w) / 2;
            canvas.draw_rgba_icon(&icon, start_x, y + 2, icon_w, 24, tint);
            canvas.draw_text_er(start_x + icon_w + gap, text_y, &text, 2, col);
        }
        ValueWidget::Action(text) => {
            let col = if selected { [244, 232, 108, 255] } else { [146, 134, 102, 255] };
            canvas.draw_text_er_centered(VAL_MID_X, text_y, text, 2, col);
        }
    }
}

fn draw_section(canvas: &mut Canvas<'_>, y: i32, title: &str) {
    let mid = y + ROW_H / 2;
    let text_w = canvas.text_width_er(title, 2);
    let cx = BOX_X + BOX_W / 2;
    let gap_l = cx - text_w / 2 - 18;
    let gap_r = cx + text_w / 2 + 18;
    for (x0, x1) in [(BOX_X + 40, gap_l), (gap_r, BOX_X + BOX_W - 40)] {
        canvas.draw_hline(x0, mid - 1, x1 - x0, [142, 122, 80, 220]);
        canvas.draw_hline(x0, mid, x1 - x0, [56, 46, 28, 220]);
    }
    canvas.draw_text_er_centered(cx, y + 4, title, 2, [202, 182, 128, 255]);
}

pub(super) fn draw_footer(canvas: &mut Canvas<'_>, tab: Tab, rebinding: bool, device: InputDevice) {
    let fy = 492;
    let fh = 32;
    canvas.fill_vgrad(BOX_X + 40, fy, BOX_W - 80, fh, [24, 22, 18, 210], [10, 10, 10, 228]);
    canvas.draw_hline(BOX_X + 40, fy, BOX_W - 80, [94, 80, 52, 210]);
    canvas.draw_hline(BOX_X + 40, fy + fh - 1, BOX_W - 80, [58, 48, 30, 210]);

    let ty = fy + (fh - GLYPH_H as i32) / 2;
    let txt = [212, 210, 206, 255];
    if rebinding {
        let hint = match device {
            InputDevice::Gamepad => "PRESS KEY OR MOUSE BUTTON     O: CANCEL",
            InputDevice::KeyboardMouse => "PRESS KEY OR MOUSE BUTTON     ESC: CANCEL",
        };
        canvas.draw_text_centered(MENU_W as i32 / 2, ty, hint, 2, txt);
        return;
    }
    let next = Tab::ALL[cycle_index(tab.index(), Tab::ALL.len(), 1)].title().to_uppercase();
    let other = next.as_str();

    if device == InputDevice::KeyboardMouse {
        let icon_y = fy + 2;
        let icon_w = 28;
        let icon_h = 28;
        let white = [255; 4];
        let label_col = [192, 192, 192, 208];
        static NAV: OnceLock<Icon> = OnceLock::new();
        let nav = NAV.get_or_init(|| prompts::render_dpad_ud(Some(['W', 'S'])).into()).clone();
        let confirm = cached_icon(InputCode::Mouse(MouseBtn::Left), ACCENT_CROSS);
        let back = cached_icon(InputCode::Key(KeyCode::Escape), ACCENT_CIRCLE);
        let tab_key = cached_icon(InputCode::Key(KeyCode::Tab), ACCENT_NEUTRAL);

        if let Some(art) = canvas.art {
            for (x, icon, word) in [(146, &nav, 32.0), (284, &confirm, 128.0), (434, &back, 144.0)] {
                canvas.draw_rgba_icon(icon, x, icon_y, icon_w, icon_h, white);
                canvas.draw_sprite(Sprite::Labels, [0.0, word, 128.0, 16.0], x + 34, fy + 7, label_col);
            }
            canvas.draw_rgba_icon(&tab_key, 594, icon_y, icon_w, icon_h, white);
            canvas.draw_game_text(art, 628, fy + 6, other, 0.8, label_col);
        } else {
            canvas.draw_rgba_icon(&nav, 140, icon_y, icon_w, icon_h, white);
            canvas.draw_text(174, ty, "SELECT", 2, txt);

            canvas.draw_rgba_icon(&confirm, 286, icon_y, icon_w, icon_h, white);
            canvas.draw_text(320, ty, "CHANGE", 2, txt);

            canvas.draw_rgba_icon(&back, 438, icon_y, icon_w, icon_h, white);
            canvas.draw_text(472, ty, "RETURN", 2, txt);

            canvas.draw_rgba_icon(&tab_key, 596, icon_y, icon_w, icon_h, white);
            canvas.draw_text(630, ty, other, 2, [186, 178, 154, 255]);
        }
        return;
    }

    if let Some(art) = canvas.art {
        // As the game lays out its own footer: an icon, then its word.
        let label = [192, 192, 192, 208];
        let white = [255; 4];
        for (x, icon, word) in [(150, [32.0, 32.0], 32.0), (280, [32.0, 0.0], 128.0), (425, [0.0, 0.0], 144.0)] {
            canvas.draw_sprite(Sprite::Buttons, [icon[0], icon[1], 24.0, 24.0], x, fy + 2, white);
            canvas.draw_sprite(Sprite::Labels, [0.0, word, 128.0, 16.0], x + 35, fy + 7, label);
        }
        let x = 596 + canvas.draw_game_text(art, 596, fy + 6, "L1 R1 ", 0.8, white);
        canvas.draw_game_text(art, x, fy + 6, other, 0.8, label);
        return;
    }

    let cy = fy + fh / 2;
    // D-pad SELECT
    canvas.draw_dpad_icon(148, cy);
    canvas.draw_text(168, ty, "SELECT", 2, txt);

    // Blue Cross CHANGE
    canvas.draw_ps_button(294, cy, [88, 148, 224, 255], 'X');
    canvas.draw_text(314, ty, "CHANGE", 2, txt);

    // Red Circle RETURN
    canvas.draw_ps_button(442, cy, [214, 92, 92, 255], 'O');
    canvas.draw_text(462, ty, "RETURN", 2, txt);

    // Tab toggle prompt
    canvas.draw_text(596, ty, &format!("[L1 R1]  {other}"), 1, [186, 178, 154, 255]);
}
