//! Native drag-and-drop GUI for Eternal Ring ISO setup & recompilation.

use crate::pipeline::{
    self, InstallOptions, ProgressEvent, Step, VerifiedIso,
};
use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke, Vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};

const ACCENT: Color32 = Color32::from_rgb(212, 168, 86);
const OK_COLOR: Color32 = Color32::from_rgb(106, 204, 128);
const ERR_COLOR: Color32 = Color32::from_rgb(232, 98, 92);
const WARN_COLOR: Color32 = Color32::from_rgb(235, 184, 78);
const MUTED: Color32 = Color32::from_rgb(155, 160, 170);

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum StepStatus {
    Pending,
    Running,
    Done,
    Failed,
}

enum RunState {
    Idle,
    Running {
        cancel: Arc<AtomicBool>,
        rx: Receiver<ProgressEvent>,
        steps: HashMap<Step, StepStatus>,
        active_step: Option<Step>,
        progress: f32,
        detail: String,
        logs: Vec<String>,
    },
    Done {
        game_exe: PathBuf,
        out_dir: PathBuf,
        logs: Vec<String>,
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
    keep_build_files: bool,
    custom_compiler: Option<PathBuf>,
    run: RunState,
    show_logs: bool,
}

impl SetupApp {
    pub fn new(initial_iso: Option<PathBuf>, initial_out: Option<PathBuf>) -> Self {
        let mut app = Self {
            iso: IsoState::Empty,
            out_dir: initial_out.unwrap_or_else(pipeline::default_install_dir),
            keep_build_files: false,
            custom_compiler: None,
            run: RunState::Idle,
            show_logs: false,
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

    fn start_install(&mut self) {
        let IsoState::Valid(ref verified) = self.iso else {
            return;
        };
        let opts = InstallOptions {
            iso_path: verified.path.clone(),
            out_dir: self.out_dir.clone(),
            keep_build_files: self.keep_build_files,
            custom_compiler: self.custom_compiler.clone(),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let cancel_worker = Arc::clone(&cancel);
        std::thread::spawn(move || {
            pipeline::run_install(opts, cancel_worker, tx);
        });

        let mut steps = HashMap::new();
        for &s in Step::ALL {
            steps.insert(s, StepStatus::Pending);
        }
        self.run = RunState::Running {
            cancel,
            rx,
            steps,
            active_step: None,
            progress: 0.0,
            detail: "Starting...".into(),
            logs: Vec::new(),
        };
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        // Poll ISO verification.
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

        // Poll install pipeline.
        let mut next_state: Option<RunState> = None;
        if let RunState::Running { rx, steps, active_step, progress, detail, logs, .. } = &mut self.run {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    ProgressEvent::StepStarted(step) => {
                        steps.insert(step, StepStatus::Running);
                        *active_step = Some(step);
                        *progress = 0.0;
                        *detail = step.label().to_string();
                    }
                    ProgressEvent::StepProgress { step, fraction, detail: d } => {
                        steps.insert(step, StepStatus::Running);
                        *active_step = Some(step);
                        *progress = fraction.clamp(0.0, 1.0);
                        *detail = d;
                    }
                    ProgressEvent::StepDone(step) => {
                        steps.insert(step, StepStatus::Done);
                        *progress = 1.0;
                    }
                    ProgressEvent::Log(line) => {
                        logs.push(line);
                    }
                    ProgressEvent::Finished { game_exe, out_dir } => {
                        next_state = Some(RunState::Done {
                            game_exe,
                            out_dir,
                            logs: std::mem::take(logs),
                        });
                        break;
                    }
                    ProgressEvent::Failed { step, message, compiler_error } => {
                        steps.insert(step, StepStatus::Failed);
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
        if matches!(self.run, RunState::Running { .. }) {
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

    fn ui_iso_section(&mut self, ui: &mut egui::Ui, enabled: bool) {
        ui.label(RichText::new("1. Disc Image (Eternal Ring USA)").strong().size(15.0));
        ui.add_space(4.0);

        let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty()) && enabled;
        let frame_stroke = if hovering {
            Stroke::new(2.0_f32, ACCENT)
        } else {
            Stroke::new(1.0_f32, Color32::from_gray(70))
        };

        egui::Frame::NONE
            .fill(if hovering { Color32::from_rgb(44, 40, 30) } else { Color32::from_gray(28) })
            .stroke(frame_stroke)
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| match &self.iso {
                        IsoState::Empty => {
                            ui.label(RichText::new("Drop your Eternal Ring (.iso / .bin / .cue) here").size(14.0));
                            ui.label(RichText::new("or click Browse to select your dumped disc image.").color(MUTED).size(12.0));
                        }
                        IsoState::Verifying { path, .. } => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(format!("Verifying {}...", path.display()));
                            });
                        }
                        IsoState::Valid(v) => {
                            ui.label(
                                RichText::new(format!("✔ {} ({}) verified", v.game_name, v.serial))
                                    .color(OK_COLOR)
                                    .strong(),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "{} — {} files ({:.0} MB to extract)",
                                    v.path.display(),
                                    v.file_count,
                                    v.total_extract_bytes as f64 / (1024.0 * 1024.0)
                                ))
                                .color(MUTED)
                                .size(12.0),
                            );
                        }
                        IsoState::Invalid { path, error } => {
                            ui.label(RichText::new("✖ Invalid disc image").color(ERR_COLOR).strong());
                            ui.label(RichText::new(path.display().to_string()).color(MUTED).size(11.5));
                            ui.label(RichText::new(error).color(ERR_COLOR).size(12.0));
                        }
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled(enabled, egui::Button::new("Browse ISO…")).clicked() {
                            if let Some(picked) = rfd::FileDialog::new()
                                .set_title("Select Eternal Ring (USA) Disc Image")
                                .add_filter("PlayStation 2 Disc Image", &["iso", "ISO", "bin", "BIN", "cue", "CUE"])
                                .pick_file()
                            {
                                self.start_verify_iso(picked);
                            }
                        }
                    });
                });
            });
    }

    fn ui_output_section(&mut self, ui: &mut egui::Ui, enabled: bool) {
        ui.label(RichText::new("2. Output Folder").strong().size(15.0));
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            let mut text = self.out_dir.to_string_lossy().to_string();
            let resp = ui.add_enabled(
                enabled,
                egui::TextEdit::singleline(&mut text)
                    .desired_width(ui.available_width() - 115.0),
            );
            if resp.changed() {
                self.out_dir = PathBuf::from(text);
            }
            if ui.add_enabled(enabled, egui::Button::new("Browse…").min_size(Vec2::new(100.0, 0.0))).clicked() {
                let mut dlg = rfd::FileDialog::new().set_title("Choose Output Folder");
                if self.out_dir.exists() {
                    dlg = dlg.set_directory(&self.out_dir);
                }
                if let Some(picked) = dlg.pick_folder() {
                    self.out_dir = picked;
                }
            }
        });

        if pipeline::is_program_files_path(&self.out_dir) {
            ui.label(
                RichText::new("⚠ Program Files usually requires administrator permissions. Pick a user folder like Documents\\Eternal Ring.")
                    .color(WARN_COLOR)
                    .size(12.0),
            );
        }
        if let Some(existing) = pipeline::read_manifest(&self.out_dir) {
            ui.label(
                RichText::new(format!(
                    "Existing installation detected (setup v{}, {}). Running again will repair/update it and keep your saves.",
                    existing.setup_version, existing.game_serial
                ))
                .color(MUTED)
                .size(12.0),
            );
        } else {
            ui.label(
                RichText::new("Needs ~1.4 GB free for game data (plus ~300 MB in local cache on first run for the portable C compiler).")
                    .color(MUTED)
                    .size(12.0),
            );
        }
    }

    fn ui_logs(&mut self, ui: &mut egui::Ui, logs: &[String]) {
        egui::CollapsingHeader::new(format!("Details / Build Log ({} lines)", logs.len()))
            .default_open(self.show_logs)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(150.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for line in logs {
                            ui.label(RichText::new(line).monospace().size(11.5).color(MUTED));
                        }
                    });
            });
    }
}

impl eframe::App for SetupApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background(ctx);
        self.handle_file_drops(ctx);

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("ETERNAL RING").color(ACCENT).strong().size(22.0));
                ui.label(RichText::new("PC Recompiler Setup").color(MUTED).size(16.0));
            });
            ui.label(
                RichText::new("Recompile your dumped PS2 disc image into a standalone native PC build — only the ISO is required.")
                    .color(MUTED)
                    .size(12.5),
            );
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(10.0);

            let is_running = matches!(self.run, RunState::Running { .. });
            self.ui_iso_section(ui, !is_running);
            ui.add_space(12.0);
            self.ui_output_section(ui, !is_running);
            ui.add_space(10.0);

            ui.horizontal(|ui| {
                ui.add_enabled(!is_running, egui::Checkbox::new(&mut self.keep_build_files, "Keep generated C build files"));
                if let Some(ref cc) = self.custom_compiler {
                    ui.label(RichText::new(format!("Compiler: {}", cc.display())).color(MUTED).size(11.5));
                }
            });

            ui.add_space(12.0);
            ui.separator();
            ui.add_space(10.0);

            // Bottom state area.
            match &self.run {
                RunState::Idle => {
                    let can_start = matches!(self.iso, IsoState::Valid(_)) && !self.out_dir.as_os_str().is_empty();
                    let label = if pipeline::read_manifest(&self.out_dir).is_some() {
                        "Repair / Recompile"
                    } else {
                        "Recompile & Install"
                    };
                    ui.horizontal(|ui| {
                        let btn = egui::Button::new(RichText::new(label).strong().size(15.0))
                            .min_size(Vec2::new(190.0, 36.0));
                        if ui.add_enabled(can_start, btn).clicked() {
                            self.start_install();
                        }
                        if !can_start {
                            ui.label(RichText::new("Select a valid Eternal Ring (USA) ISO to begin.").color(MUTED));
                        }
                    });
                }

                RunState::Running { cancel, steps, active_step, progress, detail, logs, .. } => {
                    let cancel = Arc::clone(cancel);
                    let steps = steps.clone();
                    let active_step = *active_step;
                    let progress = *progress;
                    let detail = detail.clone();
                    let logs = logs.clone();

                    for &step in Step::ALL {
                        let status = steps.get(&step).copied().unwrap_or(StepStatus::Pending);
                        let (icon, color) = match status {
                            StepStatus::Pending => ("○", MUTED),
                            StepStatus::Running => ("◐", ACCENT),
                            StepStatus::Done => ("✔", OK_COLOR),
                            StepStatus::Failed => ("✖", ERR_COLOR),
                        };
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(icon).color(color).strong());
                            ui.label(
                                RichText::new(step.label())
                                    .color(if status == StepStatus::Pending { MUTED } else { Color32::WHITE }),
                            );
                        });
                    }

                    ui.add_space(8.0);
                    if active_step.is_some() {
                        ui.add(
                            egui::ProgressBar::new(progress)
                                .text(detail)
                                .animate(true),
                        );
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            cancel.store(true, Ordering::Relaxed);
                        }
                    });
                    ui.add_space(6.0);
                    self.ui_logs(ui, &logs);
                }

                RunState::Done { game_exe, out_dir, logs } => {
                    let game_exe = game_exe.clone();
                    let out_dir = out_dir.clone();
                    let logs = logs.clone();

                    ui.label(RichText::new("✔ Eternal Ring is ready to play!").color(OK_COLOR).strong().size(16.0));
                    ui.label(RichText::new(format!("Installed in {}", out_dir.display())).color(MUTED));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let play_btn = egui::Button::new(RichText::new("▶ Play Eternal Ring").strong().size(15.0))
                            .min_size(Vec2::new(190.0, 36.0));
                        if ui.add(play_btn).clicked() {
                            let _ = Command::new(&game_exe).current_dir(&out_dir).spawn();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if ui.button("Open Install Folder").clicked() {
                            open_folder(&out_dir);
                        }
                        if ui.button("Recompile Another").clicked() {
                            self.run = RunState::Idle;
                        }
                    });
                    ui.add_space(8.0);
                    self.ui_logs(ui, &logs);
                }

                RunState::Failed { step, message, compiler_error, logs } => {
                    let step = *step;
                    let message = message.clone();
                    let compiler_error = *compiler_error;
                    let logs = logs.clone();

                    ui.label(
                        RichText::new(format!("✖ Failed during: {}", step.label()))
                            .color(ERR_COLOR)
                            .strong()
                            .size(15.0),
                    );
                    egui::ScrollArea::vertical().max_height(90.0).show(ui, |ui| {
                        ui.label(RichText::new(&message).color(ERR_COLOR).size(12.5));
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Retry").clicked() {
                            self.start_install();
                        }
                        if compiler_error && ui.button("Locate compiler (zig / clang)…").clicked() {
                            if let Some(picked) = rfd::FileDialog::new()
                                .set_title("Locate zig or clang executable")
                                .pick_file()
                            {
                                self.custom_compiler = Some(picked);
                            }
                        }
                        if ui.button("Back").clicked() {
                            self.run = RunState::Idle;
                        }
                    });
                    ui.add_space(6.0);
                    self.show_logs = true;
                    self.ui_logs(ui, &logs);
                }

                RunState::Cancelled { logs } => {
                    let logs = logs.clone();
                    ui.label(RichText::new("Installation cancelled.").color(WARN_COLOR).strong());
                    ui.add_space(6.0);
                    if ui.button("Back").clicked() {
                        self.run = RunState::Idle;
                    }
                    ui.add_space(6.0);
                    self.ui_logs(ui, &logs);
                }
            }
        });
    }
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

pub fn run_gui(initial_iso: Option<PathBuf>, initial_out: Option<PathBuf>) -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Eternal Ring — ISO Setup & Recompiler")
            .with_inner_size([660.0, 560.0])
            .with_min_inner_size([560.0, 460.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Eternal Ring Setup",
        options,
        Box::new(move |cc| {
            let mut visuals = egui::Visuals::dark();
            visuals.selection.bg_fill = Color32::from_rgb(138, 105, 48);
            visuals.hyperlink_color = ACCENT;
            cc.egui_ctx.set_visuals(visuals);
            Ok(Box::new(SetupApp::new(initial_iso, initial_out)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("launching setup GUI: {e}"))
}
