//! Minimal 4-state drag-and-drop GUI for ISO setup & recompilation.

use crate::pipeline::{self, InstallOptions, ProgressEvent, Step, VerifiedIso};
use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};

const BG: Color32 = Color32::from_rgb(0x13, 0x13, 0x16);
const LINE: Color32 = Color32::from_rgb(0x2A, 0x2A, 0x30);
const TXT: Color32 = Color32::from_rgb(0xEC, 0xEC, 0xEE);
const MUTED: Color32 = Color32::from_rgb(0x8E, 0x8E, 0x97);
const GOLD: Color32 = Color32::from_rgb(0xD4, 0xA8, 0x56);
const GOLD_HOVER: Color32 = Color32::from_rgb(0xE0, 0xB8, 0x6B);
const GOLD_INK: Color32 = Color32::from_rgb(0x1A, 0x14, 0x08);
const CTA_OFF_BG: Color32 = Color32::from_rgb(0x25, 0x25, 0x2A);
const CTA_OFF_TXT: Color32 = Color32::from_rgb(0x5D, 0x5D, 0x64);
const BTN_BG: Color32 = Color32::from_rgb(0x1D, 0x1D, 0x22);
const BTN_HOVER_BG: Color32 = Color32::from_rgb(0x25, 0x25, 0x2C);
const DROP_BORDER: Color32 = Color32::from_rgb(0x4A, 0x44, 0x36);
const DROP_HOVER_BG: Color32 = Color32::from_rgb(0x1D, 0x1A, 0x15);
const BAR_TRACK: Color32 = Color32::from_rgb(0x24, 0x24, 0x2A);
const OK: Color32 = Color32::from_rgb(0x74, 0xC9, 0x8A);
const ERR: Color32 = Color32::from_rgb(0xE8, 0x62, 0x5C);
const WARN: Color32 = Color32::from_rgb(0xEB, 0xB8, 0x4E);
const CTRL_HOVER: Color32 = Color32::from_rgb(0x22, 0x22, 0x28);
const CLOSE_HOVER: Color32 = Color32::from_rgb(0xC4, 0x2B, 0x1C);

enum IsoState {
    Empty,
    Verifying {
        path: PathBuf,
        rx: Receiver<anyhow::Result<VerifiedIso>>,
    },
    Valid(VerifiedIso),
    Invalid {
        path: PathBuf,
        error: String,
    },
}

enum RunState {
    Idle,
    Running {
        cancel: Arc<AtomicBool>,
        rx: Receiver<ProgressEvent>,
        step_index: usize,
        step_label: String,
        progress: f32,
        detail: Option<String>,
        logs: Vec<String>,
    },
    Done {
        game_exe: PathBuf,
        out_dir: PathBuf,
    },
    Failed {
        step: Step,
        message: String,
        compiler_error: bool,
        logs: Vec<String>,
    },
    Cancelled {
        logs: Vec<String>,
    },
}

pub struct SetupApp {
    iso: IsoState,
    out_dir: PathBuf,
    custom_compiler: Option<PathBuf>,
    run: RunState,
    show_details: bool,
}

impl SetupApp {
    pub fn new(initial_iso: Option<PathBuf>, initial_out: Option<PathBuf>) -> Self {
        let mut app = Self {
            iso: IsoState::Empty,
            out_dir: initial_out.unwrap_or_else(pipeline::default_install_dir),
            custom_compiler: None,
            run: RunState::Idle,
            show_details: false,
        };
        if let Some(p) = initial_iso {
            app.start_verify_iso(p);
        }
        app
    }

    fn start_verify_iso(&mut self, path: PathBuf) {
        let (tx, rx) = mpsc::channel();
        let verify_path = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(pipeline::verify_iso(&verify_path));
        });
        self.iso = IsoState::Verifying { path, rx };
    }

    fn pick_iso_dialog(&mut self) {
        if let Some(picked) = rfd::FileDialog::new()
            .set_title("Select Disc Image")
            .add_filter("PlayStation 2 Disc Image", &["iso", "ISO", "bin", "BIN", "cue", "CUE"])
            .pick_file()
        {
            self.start_verify_iso(picked);
        }
    }

    fn pick_folder_dialog(&mut self) {
        let mut dlg = rfd::FileDialog::new().set_title("Choose Install Folder");
        if self.out_dir.exists() {
            dlg = dlg.set_directory(&self.out_dir);
        }
        if let Some(picked) = dlg.pick_folder() {
            self.out_dir = picked;
        }
    }

    fn start_install(&mut self) {
        let IsoState::Valid(ref verified) = self.iso else {
            return;
        };
        let opts = InstallOptions {
            iso_path: verified.path.clone(),
            out_dir: self.out_dir.clone(),
            keep_build_files: false,
            custom_compiler: self.custom_compiler.clone(),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let cancel_worker = Arc::clone(&cancel);
        std::thread::spawn(move || {
            pipeline::run_install(opts, cancel_worker, tx);
        });

        self.show_details = false;
        self.run = RunState::Running {
            cancel,
            rx,
            step_index: 1,
            step_label: Step::Verify.label().to_string(),
            progress: 0.0,
            detail: None,
            logs: Vec::new(),
        };
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        if let IsoState::Verifying { path, rx } = &self.iso {
            if let Ok(result) = rx.try_recv() {
                let p = path.clone();
                self.iso = match result {
                    Ok(v) => IsoState::Valid(v),
                    Err(e) => IsoState::Invalid { path: p, error: format!("{e:#}") },
                };
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
        }

        let mut next_state: Option<RunState> = None;
        if let RunState::Running { rx, step_index, step_label, progress, detail, logs, .. } = &mut self.run {
            let total_steps = Step::ALL.len() as f32;
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    ProgressEvent::StepStarted(step) => {
                        let idx = step_number(step);
                        *step_index = idx;
                        *step_label = step.label().to_string();
                        *progress = ((idx - 1) as f32 / total_steps).clamp(0.0, 1.0);
                        *detail = None;
                    }
                    ProgressEvent::StepProgress { step, fraction, detail: d } => {
                        let idx = step_number(step);
                        *step_index = idx;
                        *step_label = step.label().to_string();
                        let base = (idx - 1) as f32 / total_steps;
                        *progress = (base + fraction.clamp(0.0, 1.0) / total_steps).clamp(0.0, 1.0);
                        *detail = Some(d);
                    }
                    ProgressEvent::StepDone(step) => {
                        let idx = step_number(step);
                        *progress = (idx as f32 / total_steps).clamp(0.0, 1.0);
                    }
                    ProgressEvent::Log(line) => {
                        logs.push(line);
                    }
                    ProgressEvent::Finished { game_exe, out_dir } => {
                        next_state = Some(RunState::Done { game_exe, out_dir });
                        break;
                    }
                    ProgressEvent::Failed { step, message, compiler_error } => {
                        next_state = Some(RunState::Failed {
                            step,
                            message,
                            compiler_error,
                            logs: std::mem::take(logs),
                        });
                        break;
                    }
                    ProgressEvent::Cancelled => {
                        next_state = Some(RunState::Cancelled {
                            logs: std::mem::take(logs),
                        });
                        break;
                    }
                }
            }
            if next_state.is_none() {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
        }
        if let Some(state) = next_state {
            self.run = state;
        }
    }

    fn handle_file_drops(&mut self, ctx: &egui::Context) {
        if !matches!(self.run, RunState::Idle) {
            return;
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if let Some(first) = dropped.into_iter().next() {
            if first.is_dir() {
                self.out_dir = first;
            } else {
                self.start_verify_iso(first);
            }
        }
    }
}

impl eframe::App for SetupApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background(ctx);
        self.handle_file_drops(ctx);

        let is_maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if !is_maximized {
            handle_frameless_resize(ctx);
        }
        ui_title_bar(ctx, is_maximized);

        let footer_frame = egui::Frame::NONE
            .fill(BG)
            .inner_margin(egui::Margin { left: 32, right: 32, top: 0, bottom: 28 });

        let center_frame = egui::Frame::NONE
            .fill(BG)
            .inner_margin(egui::Margin { left: 32, right: 32, top: 14, bottom: 18 });

        match &self.run {
            RunState::Idle => {
                let verified = matches!(self.iso, IsoState::Valid(_));
                let has_existing = pipeline::read_manifest(&self.out_dir).is_some();

                if !verified {
                    // State 1: Pick a disc — Install to row + disabled Install button pinned to bottom panel,
                    // so the dashed drop zone cleanly fills the exact remaining height above them.
                    let mut open_folder_dlg = false;
                    egui::TopBottomPanel::bottom("idle_pick_footer")
                        .frame(footer_frame)
                        .show_separator_line(false)
                        .show(ctx, |ui| {
                            let out_display = self.out_dir.display().to_string();
                            if info_row(ui, "Install to", MUTED, false, &out_display, "Change") {
                                open_folder_dlg = true;
                            }
                            ui.add_space(18.0);
                            footer_bar(ui, |_| {}, |ui| {
                                let _ = cta_button(ui, "Install", false, Vec2::new(104.0, 40.0));
                            });
                        });
                    if open_folder_dlg {
                        self.pick_folder_dialog();
                    }

                    let mut open_iso_dlg = false;
                    egui::CentralPanel::default().frame(center_frame).show(ctx, |ui| {
                        let rect = ui.available_rect_before_wrap();
                        let _ = ui.allocate_rect(rect, Sense::hover());
                        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
                        if hovering {
                            ui.painter().rect_filled(rect, CornerRadius::same(10), DROP_HOVER_BG);
                        }
                        let stroke_color = if hovering { GOLD } else { DROP_BORDER };
                        paint_dashed_rounded_rect(ui.painter(), rect, 10.0, Stroke::new(1.5_f32, stroke_color));

                        let inner = rect.shrink(20.0);
                        ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                            ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                                let content_h = match &self.iso {
                                    IsoState::Invalid { .. } => 142.0,
                                    _ => 126.0,
                                };
                                ui.add_space(((inner.height() - content_h) * 0.5).max(8.0));

                                match &self.iso {
                                    IsoState::Empty => {
                                        paint_upload_icon(ui);
                                        ui.add_space(10.0);
                                        ui.label(RichText::new("Drop your disc image here").color(TXT).size(16.0).strong());
                                        ui.add_space(3.0);
                                        ui.label(RichText::new(".iso, .bin or .cue, USA release").color(MUTED).size(13.0));
                                        ui.add_space(14.0);
                                        if secondary_button(ui, "Browse…", Vec2::new(96.0, 34.0)) {
                                            open_iso_dlg = true;
                                        }
                                    }
                                    IsoState::Verifying { path, .. } => {
                                        ui.spinner();
                                        ui.add_space(10.0);
                                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("disc image");
                                        ui.label(RichText::new(format!("Verifying {name}…")).color(TXT).size(15.0));
                                    }
                                    IsoState::Invalid { path, error } => {
                                        ui.label(RichText::new("Invalid disc image").color(ERR).size(15.0).strong());
                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new(path.file_name().and_then(|n| n.to_str()).unwrap_or(""))
                                                .color(MUTED)
                                                .size(12.0),
                                        );
                                        ui.add_space(4.0);
                                        ui.label(RichText::new(error).color(ERR).size(12.5));
                                        ui.add_space(14.0);
                                        if secondary_button(ui, "Browse…", Vec2::new(96.0, 34.0)) {
                                            open_iso_dlg = true;
                                        }
                                    }
                                    IsoState::Valid(_) => {}
                                }
                            });
                        });
                    });
                    if open_iso_dlg {
                        self.pick_iso_dialog();
                    }
                } else {
                    // State 2: Ready (disc verified)
                    let mut start_clicked = false;
                    let cta_label = if has_existing { "Update" } else { "Install" };
                    let can_start = !self.out_dir.as_os_str().is_empty();
                    egui::TopBottomPanel::bottom("idle_ready_footer")
                        .frame(footer_frame)
                        .show_separator_line(false)
                        .show(ctx, |ui| {
                            footer_bar(ui, |_| {}, |ui| {
                                if cta_button(ui, cta_label, can_start, Vec2::new(104.0, 40.0)) {
                                    start_clicked = true;
                                }
                            });
                        });

                    let mut open_iso_dlg = false;
                    let mut open_folder_dlg = false;
                    let iso_display = match &self.iso {
                        IsoState::Valid(v) => v.path.display().to_string(),
                        _ => String::new(),
                    };
                    let out_display = self.out_dir.display().to_string();
                    egui::CentralPanel::default().frame(center_frame).show(ctx, |ui| {
                        if info_row(ui, "Disc verified (USA)", OK, true, &iso_display, "Change") {
                            open_iso_dlg = true;
                        }
                        ui.add_space(14.0);
                        if info_row(ui, "Install to", MUTED, false, &out_display, "Change") {
                            open_folder_dlg = true;
                        }
                        ui.add_space(14.0);
                        if has_existing {
                            ui.label(
                                RichText::new("An earlier install was found here. It will be updated and your saves kept. About 1.4 GB needed.")
                                    .color(MUTED)
                                    .size(13.0),
                            );
                        } else {
                            ui.label(RichText::new("About 1.4 GB needed.").color(MUTED).size(13.0));
                        }
                        if pipeline::is_program_files_path(&self.out_dir) {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("Program Files usually requires administrator permissions. Pick a user folder instead.")
                                    .color(WARN)
                                    .size(12.5),
                            );
                        }
                    });

                    if open_iso_dlg {
                        self.pick_iso_dialog();
                    }
                    if open_folder_dlg {
                        self.pick_folder_dialog();
                    }
                    if start_clicked {
                        self.start_install();
                    }
                }
            }

            RunState::Running { cancel, step_index, step_label, progress, detail, logs, .. } => {
                // State 3: Installing
                let cancel = Arc::clone(cancel);
                let step_index = *step_index;
                let step_label = step_label.clone();
                let progress = *progress;
                let detail = detail.clone();
                let logs = logs.clone();

                let mut toggle_details = false;
                let show_details = self.show_details;
                egui::TopBottomPanel::bottom("running_footer")
                    .frame(footer_frame)
                    .show_separator_line(false)
                    .show(ctx, |ui| {
                        footer_bar(
                            ui,
                            |ui| {
                                let label = if show_details { "Hide details" } else { "Show details" };
                                if text_link(ui, label, MUTED) {
                                    toggle_details = true;
                                }
                            },
                            |ui| {
                                if ghost_button(ui, "Cancel", Vec2::new(98.0, 38.0)) {
                                    cancel.store(true, Ordering::Relaxed);
                                }
                            },
                        );
                    });

                egui::CentralPanel::default().frame(center_frame).show(ctx, |ui| {
                    if !show_details {
                        let avail = ui.available_height();
                        ui.add_space(((avail - 64.0) * 0.5).max(8.0));
                    }

                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&step_label).color(TXT).size(14.5).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("Step {step_index} of {}", Step::ALL.len()))
                                    .color(MUTED)
                                    .size(13.0),
                            );
                        });
                    });

                    ui.add_space(10.0);
                    paint_progress_bar(ui, progress);
                    ui.add_space(10.0);

                    let sub = detail
                        .as_deref()
                        .unwrap_or("This takes a few minutes. You can keep using your PC.");
                    ui.label(RichText::new(sub).color(MUTED).size(13.0));

                    if show_details {
                        ui.add_space(14.0);
                        ui_log_box(ui, &logs, ui.available_height().max(80.0));
                    }
                });

                if toggle_details {
                    self.show_details = !self.show_details;
                }
            }

            RunState::Done { game_exe, out_dir } => {
                // State 4: Done
                let game_exe = game_exe.clone();
                let out_dir = out_dir.clone();
                let full_frame = egui::Frame::NONE
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(32, 28));
                egui::CentralPanel::default().frame(full_frame).show(ctx, |ui| {
                    let avail = ui.available_height();
                    ui.add_space(((avail - 132.0) * 0.5).max(20.0));
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("Recompilation complete").color(TXT).size(26.0).strong());
                        ui.add_space(22.0);
                        if cta_button(ui, "Play", true, Vec2::new(112.0, 44.0)) {
                            let _ = Command::new(&game_exe).current_dir(&out_dir).spawn();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        ui.add_space(14.0);
                        if text_link(ui, "Open install folder", GOLD) {
                            open_folder(&out_dir);
                        }
                    });
                });
            }

            RunState::Failed { step, message, compiler_error, logs } => {
                let step = *step;
                let message = message.clone();
                let compiler_error = *compiler_error;
                let logs = logs.clone();

                let mut toggle_details = false;
                let mut pick_compiler = false;
                let mut retry_clicked = false;
                let mut back_clicked = false;
                let show_details = self.show_details;

                egui::TopBottomPanel::bottom("failed_footer")
                    .frame(footer_frame)
                    .show_separator_line(false)
                    .show(ctx, |ui| {
                        footer_bar(
                            ui,
                            |ui| {
                                let label = if show_details { "Hide details" } else { "Show details" };
                                if text_link(ui, label, MUTED) {
                                    toggle_details = true;
                                }
                                if compiler_error {
                                    ui.add_space(14.0);
                                    if text_link(ui, "Locate compiler…", GOLD) {
                                        pick_compiler = true;
                                    }
                                }
                            },
                            |ui| {
                                if cta_button(ui, "Retry", true, Vec2::new(98.0, 38.0)) {
                                    retry_clicked = true;
                                }
                                ui.add_space(8.0);
                                if ghost_button(ui, "Back", Vec2::new(84.0, 38.0)) {
                                    back_clicked = true;
                                }
                            },
                        );
                    });

                egui::CentralPanel::default().frame(center_frame).show(ctx, |ui| {
                    ui.label(RichText::new(format!("Failed: {}", step.label())).color(ERR).size(16.0).strong());
                    ui.add_space(10.0);

                    egui::Frame::NONE
                        .fill(Color32::from_rgb(0x1B, 0x15, 0x17))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(0x4D, 0x26, 0x29)))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            egui::ScrollArea::vertical()
                                .id_salt("failed_err_scroll")
                                .auto_shrink([false, true])
                                .max_height(110.0)
                                .show(ui, |ui| {
                                    ui.label(RichText::new(&message).color(ERR).size(13.0));
                                });
                        });

                    if show_details {
                        ui.add_space(14.0);
                        ui_log_box(ui, &logs, ui.available_height().max(80.0));
                    }
                });

                if toggle_details {
                    self.show_details = !self.show_details;
                }
                if pick_compiler {
                    if let Some(picked) = rfd::FileDialog::new()
                        .set_title("Locate zig or clang executable")
                        .pick_file()
                    {
                        self.custom_compiler = Some(picked);
                    }
                }
                if retry_clicked {
                    self.start_install();
                } else if back_clicked {
                    self.run = RunState::Idle;
                }
            }

            RunState::Cancelled { logs } => {
                let logs = logs.clone();
                let mut toggle_details = false;
                let mut back_clicked = false;
                let show_details = self.show_details;

                egui::TopBottomPanel::bottom("cancelled_footer")
                    .frame(footer_frame)
                    .show_separator_line(false)
                    .show(ctx, |ui| {
                        footer_bar(
                            ui,
                            |ui| {
                                let label = if show_details { "Hide details" } else { "Show details" };
                                if text_link(ui, label, MUTED) {
                                    toggle_details = true;
                                }
                            },
                            |ui| {
                                if ghost_button(ui, "Back", Vec2::new(88.0, 38.0)) {
                                    back_clicked = true;
                                }
                            },
                        );
                    });

                egui::CentralPanel::default().frame(center_frame).show(ctx, |ui| {
                    if !show_details {
                        let avail = ui.available_height();
                        ui.add_space(((avail - 56.0) * 0.5).max(16.0));
                    }
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("Installation cancelled").color(TXT).size(20.0).strong());
                        ui.add_space(6.0);
                        ui.label(RichText::new("No changes were finalized.").color(MUTED).size(13.0));
                    });
                    if show_details {
                        ui.add_space(14.0);
                        ui_log_box(ui, &logs, ui.available_height().max(80.0));
                    }
                });

                if toggle_details {
                    self.show_details = !self.show_details;
                }
                if back_clicked {
                    self.run = RunState::Idle;
                }
            }
        }

        // On Windows, DWM draws the native rounded border & shadow.
        #[cfg(not(windows))]
        if !is_maximized {
            let screen = ctx.screen_rect();
            ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("win_border")))
                .rect_stroke(screen, CornerRadius::ZERO, Stroke::new(1.0_f32, LINE), egui::StrokeKind::Inside);
        }
    }
}

fn ui_title_bar(ctx: &egui::Context, is_maximized: bool) {
    let title_frame = egui::Frame::NONE
        .fill(BG)
        .inner_margin(egui::Margin::ZERO);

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
                ui.painter().rect_stroke(front, CornerRadius::ZERO, Stroke::new(1.2_f32, max_col), egui::StrokeKind::Middle);
                let back_top = Pos2::new(xc.x - 3.0, xc.y - 5.0);
                let back_tr = Pos2::new(xc.x + 5.0, xc.y - 5.0);
                let back_br = Pos2::new(xc.x + 5.0, xc.y + 3.0);
                ui.painter().line_segment([back_top, back_tr], Stroke::new(1.2_f32, max_col));
                ui.painter().line_segment([back_tr, back_br], Stroke::new(1.2_f32, max_col));
            } else {
                let sq = Rect::from_center_size(xc, Vec2::splat(9.0));
                ui.painter().rect_stroke(sq, CornerRadius::ZERO, Stroke::new(1.2_f32, max_col), egui::StrokeKind::Middle);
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

fn handle_frameless_resize(ctx: &egui::Context) {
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

fn step_number(step: Step) -> usize {
    Step::ALL.iter().position(|&s| s == step).map(|i| i + 1).unwrap_or(1)
}

/// Fixed-height horizontal footer bar keeping left links and right buttons
/// vertically centered on the exact same baseline.
fn footer_bar(
    ui: &mut egui::Ui,
    left: impl FnOnce(&mut egui::Ui),
    right: impl FnOnce(&mut egui::Ui),
) {
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 40.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            left(ui);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
        },
    );
}

fn info_row(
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
                            ui.add(
                                egui::Label::new(RichText::new(value).color(TXT).size(14.0))
                                    .truncate(),
                            );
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

fn text_link(ui: &mut egui::Ui, label: &str, color: Color32) -> bool {
    let resp = ui.add(
        egui::Label::new(RichText::new(label).color(color).size(13.0))
            .selectable(false)
            .sense(Sense::click()),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

fn custom_button(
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
        ui.painter()
            .rect_stroke(rect, CornerRadius::same(radius), stroke, egui::StrokeKind::Inside);
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(font_size),
        text_color,
    );
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    enabled && resp.clicked()
}

fn secondary_button(ui: &mut egui::Ui, label: &str, size: Vec2) -> bool {
    custom_button(
        ui,
        label,
        true,
        size,
        BTN_BG,
        BTN_HOVER_BG,
        Stroke::new(1.0_f32, LINE),
        TXT,
        13.0,
        7,
    )
}

fn cta_button(ui: &mut egui::Ui, label: &str, enabled: bool, size: Vec2) -> bool {
    let (bg, hover, fg) = if enabled {
        (GOLD, GOLD_HOVER, GOLD_INK)
    } else {
        (CTA_OFF_BG, CTA_OFF_BG, CTA_OFF_TXT)
    };
    custom_button(ui, label, enabled, size, bg, hover, Stroke::NONE, fg, 14.0, 8)
}

fn ghost_button(ui: &mut egui::Ui, label: &str, size: Vec2) -> bool {
    custom_button(
        ui,
        label,
        true,
        size,
        Color32::TRANSPARENT,
        BTN_BG,
        Stroke::new(1.0_f32, LINE),
        TXT,
        14.0,
        8,
    )
}

fn paint_progress_bar(ui: &mut egui::Ui, fraction: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), Sense::hover());
    let radius = CornerRadius::same(3);
    ui.painter().rect_filled(rect, radius, BAR_TRACK);
    let w = (rect.width() * fraction.clamp(0.0, 1.0)).max(0.0);
    if w > 0.5 {
        let fill_rect = Rect::from_min_size(rect.min, Vec2::new(w, rect.height()));
        ui.painter().rect_filled(fill_rect, radius, GOLD);
    }
}

fn paint_check_icon(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
    let p = ui.painter();
    let s = Stroke::new(1.6_f32, color);
    let map = |x: f32, y: f32| Pos2::new(rect.min.x + x * rect.width(), rect.min.y + y * rect.height());
    p.line_segment([map(0.15, 0.55), map(0.42, 0.80)], s);
    p.line_segment([map(0.42, 0.80), map(0.88, 0.24)], s);
}

fn paint_upload_icon(ui: &mut egui::Ui) {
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

fn paint_dashed_rounded_rect(painter: &egui::Painter, rect: Rect, radius: f32, stroke: Stroke) {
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

fn ui_log_box(ui: &mut egui::Ui, logs: &[String], box_height: f32) {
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

fn open_folder(dir: &Path) {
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

#[cfg(windows)]
fn apply_windows_round_corners(cc: &eframe::CreationContext<'_>) {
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

    if let Ok(handle) = cc.window_handle() {
        if let RawWindowHandle::Win32(win32) = handle.as_raw() {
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
}

pub fn run_gui(initial_iso: Option<PathBuf>, initial_out: Option<PathBuf>) -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Setup")
            .with_decorations(false)
            .with_inner_size([660.0, 560.0])
            .with_min_inner_size([520.0, 440.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Setup",
        options,
        Box::new(move |cc| {
            #[cfg(windows)]
            apply_windows_round_corners(cc);
            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = BG;
            visuals.window_fill = BG;
            visuals.override_text_color = Some(TXT);
            visuals.selection.bg_fill = Color32::from_rgb(0x6E, 0x56, 0x2A);
            visuals.hyperlink_color = GOLD;
            cc.egui_ctx.set_visuals(visuals);
            Ok(Box::new(SetupApp::new(initial_iso, initial_out)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("launching setup GUI: {e}"))
}
