//! Minimal 4-state drag-and-drop GUI for ISO setup & recompilation.

mod titlebar;
mod views;
mod widgets;
use crate::pipeline::{self, InstallOptions, ProgressEvent, Step, VerifiedIso};
use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use titlebar::*;
use widgets::*;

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
    Verifying { path: PathBuf, rx: Receiver<anyhow::Result<VerifiedIso>> },
    Valid(VerifiedIso),
    Invalid { path: PathBuf, error: String },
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
    installed: bool,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl SetupApp {
    pub fn new(initial_iso: Option<PathBuf>, initial_out: Option<PathBuf>) -> Self {
        let out_dir = initial_out.unwrap_or_else(pipeline::default_install_dir);
        let mut app = Self {
            installed: pipeline::read_manifest(&out_dir).is_some(),
            worker: None,
            iso: IsoState::Empty,
            out_dir,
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
            self.set_folder(picked);
        }
    }

    fn set_folder(&mut self, path: PathBuf) {
        if self.out_dir != path {
            self.out_dir = path;
            self.installed = pipeline::read_manifest(&self.out_dir).is_some();
        }
    }

    fn pick_compiler(&mut self) {
        if let Some(path) = rfd::FileDialog::new().set_title("Locate zig or clang executable").pick_file() {
            self.custom_compiler = Some(path);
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
        self.worker = Some(std::thread::spawn(move || {
            pipeline::run_install(opts, cancel_worker, tx);
        }));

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
                        next_state =
                            Some(RunState::Failed { step, message, compiler_error, logs: std::mem::take(logs) });
                        break;
                    }
                    ProgressEvent::Cancelled => {
                        next_state = Some(RunState::Cancelled { logs: std::mem::take(logs) });
                        break;
                    }
                }
            }
            if next_state.is_none() {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
        }
        if let Some(state) = next_state {
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
            self.installed = pipeline::read_manifest(&self.out_dir).is_some();
            self.run = state;
        }
    }

    fn handle_file_drops(&mut self, ctx: &egui::Context) {
        if !matches!(self.run, RunState::Idle) {
            return;
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if let Some(first) = dropped.into_iter().next() {
            if first.is_dir() {
                self.set_folder(first);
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

        match self.run {
            RunState::Idle => self.idle_view(ctx),
            RunState::Running { .. } => self.running_view(ctx),
            RunState::Done { .. } => self.done_view(ctx),
            RunState::Failed { .. } => self.failed_view(ctx),
            RunState::Cancelled { .. } => self.cancelled_view(ctx),
        }
        // On Windows, DWM draws the native rounded border & shadow.
        #[cfg(not(windows))]
        if !is_maximized {
            let screen = ctx.screen_rect();
            ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("win_border"))).rect_stroke(
                screen,
                CornerRadius::ZERO,
                Stroke::new(1.0_f32, LINE),
                egui::StrokeKind::Inside,
            );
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

impl Drop for SetupApp {
    fn drop(&mut self) {
        if let RunState::Running { cancel, .. } = &self.run {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_refreshes_on_path_change_and_completion() {
        let dir = std::env::temp_dir().join(format!("er-manifest-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let mut app = SetupApp::new(None, Some(dir.clone()));
        assert!(!app.installed);
        let file = dir.join("install.toml");
        std::fs::write(&file, "setup_version='1'\ngame_serial='test'\nelf_sha256='abc'\ncompiler='clang'").unwrap();
        app.set_folder(dir.clone());
        assert!(!app.installed);
        app.set_folder(dir.join("other"));
        app.set_folder(dir.clone());
        assert!(app.installed);
        std::fs::remove_file(file).unwrap();
        let (tx, rx) = mpsc::channel();
        app.run = running(rx, Arc::default());
        tx.send(ProgressEvent::Cancelled).unwrap();
        app.poll_background(&egui::Context::default());
        assert!(matches!(app.run, RunState::Cancelled { .. }));
        assert!(!app.installed);
        std::fs::remove_dir(dir).unwrap();
    }

    fn running(rx: Receiver<ProgressEvent>, cancel: Arc<AtomicBool>) -> RunState {
        RunState::Running {
            rx,
            cancel,
            step_index: 1,
            step_label: String::new(),
            detail: None,
            logs: vec![],
            progress: 0.0,
        }
    }

    #[test]
    fn closing_cancels_and_joins_worker() {
        let mut app = SetupApp::new(None, None);
        let cancel = Arc::new(AtomicBool::new(false));
        app.run = running(mpsc::channel().1, cancel.clone());
        let (tx, rx) = mpsc::channel();
        app.worker = Some(std::thread::spawn(move || {
            let start = std::time::Instant::now();
            while !cancel.load(Ordering::Relaxed) && start.elapsed().as_secs() < 2 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            tx.send(cancel.load(Ordering::Relaxed)).unwrap();
        }));
        drop(app);
        assert!(rx.try_recv().unwrap());
    }
}
