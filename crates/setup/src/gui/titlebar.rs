use super::*;
pub(super) fn ui_title_bar(ctx: &egui::Context, is_maximized: bool) {
    let title_frame = egui::Frame::NONE.fill(BG).inner_margin(egui::Margin::ZERO);

    egui::TopBottomPanel::top("custom_title_bar")
        .exact_height(36.0)
        .frame(title_frame)
        .show_separator_line(false)
        .show(ctx, |ui| {
            let bar_rect = ui.max_rect();
            let ctrl_w = 44.0_f32;
            let controls_total_w = ctrl_w * 3.0;

            // Draggable region covering everything to the left of the window controls.
            let drag_rect = Rect::from_min_max(
                bar_rect.min,
                Pos2::new((bar_rect.max.x - controls_total_w).max(bar_rect.min.x), bar_rect.max.y),
            );
            let drag_resp = ui.interact(drag_rect, ui.id().with("title_drag"), Sense::click_and_drag());
            if drag_resp.double_clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!is_maximized));
            } else if drag_resp.drag_started_by(egui::PointerButton::Primary) {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }

            // Left: window title
            ui.painter().text(
                Pos2::new(bar_rect.min.x + 16.0, bar_rect.center().y),
                Align2::LEFT_CENTER,
                "Setup",
                FontId::proportional(12.5),
                MUTED,
            );

            // Right: Minimize, Maximize/Restore, Close
            let min_rect = Rect::from_min_size(
                Pos2::new(bar_rect.max.x - ctrl_w * 3.0, bar_rect.min.y),
                Vec2::new(ctrl_w, bar_rect.height()),
            );
            let max_rect = Rect::from_min_size(
                Pos2::new(bar_rect.max.x - ctrl_w * 2.0, bar_rect.min.y),
                Vec2::new(ctrl_w, bar_rect.height()),
            );
            let close_rect = Rect::from_min_size(
                Pos2::new(bar_rect.max.x - ctrl_w, bar_rect.min.y),
                Vec2::new(ctrl_w, bar_rect.height()),
            );

            // Minimize button
            let min_resp = ui.interact(min_rect, ui.id().with("btn_min"), Sense::click());
            if min_resp.hovered() {
                ui.painter().rect_filled(min_rect, CornerRadius::ZERO, CTRL_HOVER);
            }
            let min_col = if min_resp.hovered() { TXT } else { MUTED };
            let mc = min_rect.center();
            ui.painter().line_segment(
                [Pos2::new(mc.x - 5.0, mc.y), Pos2::new(mc.x + 5.0, mc.y)],
                Stroke::new(1.2_f32, min_col),
            );
            if min_resp.clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }

            // Maximize / Restore button
            let max_resp = ui.interact(max_rect, ui.id().with("btn_max"), Sense::click());
            if max_resp.hovered() {
                ui.painter().rect_filled(max_rect, CornerRadius::ZERO, CTRL_HOVER);
            }
            let max_col = if max_resp.hovered() { TXT } else { MUTED };
            let xc = max_rect.center();
            if is_maximized {
                let front = Rect::from_center_size(Pos2::new(xc.x - 1.0, xc.y + 1.0), Vec2::splat(8.0));
                ui.painter().rect_stroke(
                    front,
                    CornerRadius::ZERO,
                    Stroke::new(1.2_f32, max_col),
                    egui::StrokeKind::Middle,
                );
                let back_top = Pos2::new(xc.x - 3.0, xc.y - 5.0);
                let back_tr = Pos2::new(xc.x + 5.0, xc.y - 5.0);
                let back_br = Pos2::new(xc.x + 5.0, xc.y + 3.0);
                ui.painter().line_segment([back_top, back_tr], Stroke::new(1.2_f32, max_col));
                ui.painter().line_segment([back_tr, back_br], Stroke::new(1.2_f32, max_col));
            } else {
                let sq = Rect::from_center_size(xc, Vec2::splat(9.0));
                ui.painter().rect_stroke(
                    sq,
                    CornerRadius::ZERO,
                    Stroke::new(1.2_f32, max_col),
                    egui::StrokeKind::Middle,
                );
            }
            if max_resp.clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!is_maximized));
            }

            // Close button
            let close_resp = ui.interact(close_rect, ui.id().with("btn_close"), Sense::click());
            if close_resp.hovered() {
                ui.painter().rect_filled(close_rect, CornerRadius::ZERO, CLOSE_HOVER);
            }
            let close_col = if close_resp.hovered() { Color32::WHITE } else { MUTED };
            let cc = close_rect.center();
            let d = 4.5_f32;
            ui.painter().line_segment(
                [Pos2::new(cc.x - d, cc.y - d), Pos2::new(cc.x + d, cc.y + d)],
                Stroke::new(1.25_f32, close_col),
            );
            ui.painter().line_segment(
                [Pos2::new(cc.x + d, cc.y - d), Pos2::new(cc.x - d, cc.y + d)],
                Stroke::new(1.25_f32, close_col),
            );
            if close_resp.clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
}

pub(super) fn handle_frameless_resize(ctx: &egui::Context) {
    let rect = ctx.screen_rect();
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    let edge = 5.0_f32;
    let in_title_controls = pos.y <= rect.top() + 36.0 && pos.x >= rect.right() - 132.0;
    let left = pos.x <= rect.left() + edge;
    let right = !in_title_controls && pos.x >= rect.right() - edge;
    let top = !in_title_controls && pos.y <= rect.top() + edge;
    let bottom = pos.y >= rect.bottom() - edge;

    let (dir, cursor) = match (left, right, top, bottom) {
        (true, _, true, _) => (egui::ResizeDirection::NorthWest, egui::CursorIcon::ResizeNwSe),
        (_, true, true, _) => (egui::ResizeDirection::NorthEast, egui::CursorIcon::ResizeNeSw),
        (true, _, _, true) => (egui::ResizeDirection::SouthWest, egui::CursorIcon::ResizeNeSw),
        (_, true, _, true) => (egui::ResizeDirection::SouthEast, egui::CursorIcon::ResizeNwSe),
        (true, _, _, _) => (egui::ResizeDirection::West, egui::CursorIcon::ResizeHorizontal),
        (_, true, _, _) => (egui::ResizeDirection::East, egui::CursorIcon::ResizeHorizontal),
        (_, _, true, _) => (egui::ResizeDirection::North, egui::CursorIcon::ResizeVertical),
        (_, _, _, true) => (egui::ResizeDirection::South, egui::CursorIcon::ResizeVertical),
        _ => return,
    };

    ctx.set_cursor_icon(cursor);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
    }
}

#[cfg(windows)]
pub(super) fn apply_windows_round_corners(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::c_void;

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
    }

    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: u32 = 2;
    const DWMWA_BORDER_COLOR: u32 = 34;
    // COLORREF is 0x00BBGGRR -> matches #2A2A30
    const BORDER_COLORREF: u32 = 0x0030_2A2A;

    if let Ok(handle) = cc.window_handle()
        && let RawWindowHandle::Win32(win32) = handle.as_raw()
    {
        let hwnd = win32.hwnd.get() as *mut c_void;
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&DWMWCP_ROUND as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&BORDER_COLORREF as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
}
