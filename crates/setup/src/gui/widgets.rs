use super::*;
pub(super) fn step_number(step: Step) -> usize {
    Step::ALL.iter().position(|&s| s == step).map(|i| i + 1).unwrap_or(1)
}

/// Fixed-height horizontal footer bar keeping left links and right buttons
/// vertically centered on the exact same baseline.
pub(super) fn footer_bar(ui: &mut egui::Ui, left: impl FnOnce(&mut egui::Ui), right: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 40.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            left(ui);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
        },
    );
}

pub(super) fn info_row(
    ui: &mut egui::Ui,
    label: &str,
    label_color: Color32,
    checkmark: bool,
    value: &str,
    action: &str,
) -> bool {
    let mut clicked = false;
    egui::Frame::NONE
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), 38.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    let left_w = (ui.available_width() - 68.0).max(120.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(left_w, 38.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                if checkmark {
                                    paint_check_icon(ui, label_color);
                                }
                                ui.label(RichText::new(label).color(label_color).size(12.0));
                            });
                            ui.add(egui::Label::new(RichText::new(value).color(TXT).size(14.0)).truncate());
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if text_link(ui, action, GOLD) {
                            clicked = true;
                        }
                    });
                },
            );
        });
    clicked
}

pub(super) fn text_link(ui: &mut egui::Ui, label: &str, color: Color32) -> bool {
    let resp =
        ui.add(egui::Label::new(RichText::new(label).color(color).size(13.0)).selectable(false).sense(Sense::click()));
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn custom_button(
    ui: &mut egui::Ui,
    label: &str,
    enabled: bool,
    size: Vec2,
    fill: Color32,
    hover_fill: Color32,
    stroke: Stroke,
    text_color: Color32,
    font_size: f32,
    radius: u8,
) -> bool {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let bg = if enabled && resp.hovered() { hover_fill } else { fill };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(radius), bg);
    }
    if stroke.width > 0.0 {
        ui.painter().rect_stroke(rect, CornerRadius::same(radius), stroke, egui::StrokeKind::Inside);
    }
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(font_size), text_color);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    enabled && resp.clicked()
}

pub(super) fn secondary_button(ui: &mut egui::Ui, label: &str, size: Vec2) -> bool {
    custom_button(ui, label, true, size, BTN_BG, BTN_HOVER_BG, Stroke::new(1.0_f32, LINE), TXT, 13.0, 7)
}

pub(super) fn cta_button(ui: &mut egui::Ui, label: &str, enabled: bool, size: Vec2) -> bool {
    let (bg, hover, fg) = if enabled { (GOLD, GOLD_HOVER, GOLD_INK) } else { (CTA_OFF_BG, CTA_OFF_BG, CTA_OFF_TXT) };
    custom_button(ui, label, enabled, size, bg, hover, Stroke::NONE, fg, 14.0, 8)
}

pub(super) fn ghost_button(ui: &mut egui::Ui, label: &str, size: Vec2) -> bool {
    custom_button(ui, label, true, size, Color32::TRANSPARENT, BTN_BG, Stroke::new(1.0_f32, LINE), TXT, 14.0, 8)
}

pub(super) fn paint_progress_bar(ui: &mut egui::Ui, fraction: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), Sense::hover());
    let radius = CornerRadius::same(3);
    ui.painter().rect_filled(rect, radius, BAR_TRACK);
    let w = (rect.width() * fraction.clamp(0.0, 1.0)).max(0.0);
    if w > 0.5 {
        let fill_rect = Rect::from_min_size(rect.min, Vec2::new(w, rect.height()));
        ui.painter().rect_filled(fill_rect, radius, GOLD);
    }
}

pub(super) fn paint_check_icon(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
    let p = ui.painter();
    let s = Stroke::new(1.6_f32, color);
    let map = |x: f32, y: f32| Pos2::new(rect.min.x + x * rect.width(), rect.min.y + y * rect.height());
    p.line_segment([map(0.15, 0.55), map(0.42, 0.80)], s);
    p.line_segment([map(0.42, 0.80), map(0.88, 0.24)], s);
}

pub(super) fn paint_upload_icon(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
    let p = ui.painter();
    let s = Stroke::new(1.8_f32, GOLD);
    let map = |x: f32, y: f32| Pos2::new(rect.min.x + x * rect.width() / 24.0, rect.min.y + y * rect.height() / 24.0);
    p.line_segment([map(12.0, 15.0), map(12.0, 4.0)], s);
    p.line_segment([map(7.5, 8.5), map(12.0, 4.0)], s);
    p.line_segment([map(12.0, 4.0), map(16.5, 8.5)], s);
    p.line_segment([map(4.0, 15.0), map(4.0, 19.0)], s);
    p.line_segment([map(4.0, 19.0), map(20.0, 19.0)], s);
    p.line_segment([map(20.0, 19.0), map(20.0, 15.0)], s);
}

pub(super) fn paint_dashed_rounded_rect(painter: &egui::Painter, rect: Rect, radius: f32, stroke: Stroke) {
    let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5);
    let dash = 7.0_f32;
    let gap = 5.0_f32;
    let draw_dashed = |a: Pos2, b: Pos2| {
        let v = b - a;
        let len = v.length();
        if len < 0.1 {
            return;
        }
        let dir = v / len;
        let mut t = 0.0;
        while t < len {
            let end = (t + dash).min(len);
            painter.line_segment([a + dir * t, a + dir * end], stroke);
            t += dash + gap;
        }
    };

    draw_dashed(Pos2::new(rect.left() + r, rect.top()), Pos2::new(rect.right() - r, rect.top()));
    draw_dashed(Pos2::new(rect.right(), rect.top() + r), Pos2::new(rect.right(), rect.bottom() - r));
    draw_dashed(Pos2::new(rect.right() - r, rect.bottom()), Pos2::new(rect.left() + r, rect.bottom()));
    draw_dashed(Pos2::new(rect.left(), rect.bottom() - r), Pos2::new(rect.left(), rect.top() + r));

    let corners = [
        (Pos2::new(rect.right() - r, rect.top() + r), -std::f32::consts::FRAC_PI_2, 0.0),
        (Pos2::new(rect.right() - r, rect.bottom() - r), 0.0, std::f32::consts::FRAC_PI_2),
        (Pos2::new(rect.left() + r, rect.bottom() - r), std::f32::consts::FRAC_PI_2, std::f32::consts::PI),
        (Pos2::new(rect.left() + r, rect.top() + r), std::f32::consts::PI, 3.0 * std::f32::consts::FRAC_PI_2),
    ];
    for (center, start_a, end_a) in corners {
        let steps = 6;
        let mut prev = Pos2::new(center.x + r * start_a.cos(), center.y + r * start_a.sin());
        for i in 1..=steps {
            let a = start_a + (end_a - start_a) * (i as f32 / steps as f32);
            let cur = Pos2::new(center.x + r * a.cos(), center.y + r * a.sin());
            painter.line_segment([prev, cur], stroke);
            prev = cur;
        }
    }
}

pub(super) fn ui_log_box(ui: &mut egui::Ui, logs: &[String], box_height: f32) {
    let inner_h = (box_height - 20.0).max(40.0);
    egui::Frame::NONE
        .fill(Color32::from_rgb(0x0E, 0x0E, 0x10))
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical()
                .id_salt("details_log_scroll")
                .auto_shrink([false, false])
                .max_height(inner_h)
                .min_scrolled_height(inner_h)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    if logs.is_empty() {
                        ui.label(RichText::new("Waiting for output…").monospace().size(11.5).color(MUTED));
                    } else {
                        for line in logs {
                            ui.label(RichText::new(line).monospace().size(11.5).color(MUTED));
                        }
                    }
                });
        });
}

pub(super) fn open_folder(dir: &Path) {
    #[cfg(windows)]
    {
        let _ = Command::new("explorer").arg(dir).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(dir).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("xdg-open").arg(dir).spawn();
    }
}

pub(super) fn log_drawer(ui: &mut egui::Ui, logs: &[String], visible: bool) {
    if !visible {
        return;
    }
    ui.add_space(10.0);
    if text_link(ui, "Copy log", GOLD) {
        ui.ctx().copy_text(logs.join("\n"));
    }
    ui_log_box(ui, logs, ui.available_height().max(80.0));
}
