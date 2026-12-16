use super::*;
fn footer_frame() -> egui::Frame {
    egui::Frame::NONE.fill(BG).inner_margin(egui::Margin { left: 32, right: 32, top: 0, bottom: 28 })
}
fn center_frame() -> egui::Frame {
    egui::Frame::NONE.fill(BG).inner_margin(egui::Margin { left: 32, right: 32, top: 14, bottom: 18 })
}
impl SetupApp {
    fn compiler_link(&mut self, ui: &mut egui::Ui) {
        let label = if self.custom_compiler.is_some() { "Change compiler..." } else { "Locate compiler..." };
        if text_link(ui, label, GOLD) {
            self.pick_compiler();
        }
        if let Some(path) = &self.custom_compiler {
            ui.label(RichText::new(path.file_name().unwrap_or_default().to_string_lossy()).color(MUTED))
                .on_hover_text(path.display().to_string());
        }
    }
    pub(super) fn idle_view(&mut self, ctx: &egui::Context) {
        if matches!(self.iso, IsoState::Valid(_)) { self.ready_view(ctx) } else { self.pick_view(ctx) }
    }
    fn pick_view(&mut self, ctx: &egui::Context) {
        // State 1: Pick a disc — Install to row + disabled Install button pinned to bottom panel,
        // so the dashed drop zone cleanly fills the exact remaining height above them.
        let mut open_folder_dlg = false;
        egui::TopBottomPanel::bottom("idle_pick_footer").frame(footer_frame()).show_separator_line(false).show(
            ctx,
            |ui| {
                let out_display = self.out_dir.display().to_string();
                if info_row(ui, "Install to", MUTED, false, &out_display, "Change") {
                    open_folder_dlg = true;
                }
                ui.add_space(18.0);
                footer_bar(
                    ui,
                    |ui| self.compiler_link(ui),
                    |ui| {
                        let _ = cta_button(ui, "Install", false, Vec2::new(104.0, 40.0));
                    },
                );
            },
        );
        if open_folder_dlg {
            self.pick_folder_dialog();
        }

        let mut open_iso_dlg = false;
        egui::CentralPanel::default().frame(center_frame()).show(ctx, |ui| {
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
    }
    fn ready_view(&mut self, ctx: &egui::Context) {
        let has_existing = self.installed;
        // State 2: Ready (disc verified)
        let mut start_clicked = false;
        let cta_label = if has_existing { "Update" } else { "Install" };
        let can_start = !self.out_dir.as_os_str().is_empty();
        egui::TopBottomPanel::bottom("idle_ready_footer").frame(footer_frame()).show_separator_line(false).show(
            ctx,
            |ui| {
                footer_bar(
                    ui,
                    |ui| self.compiler_link(ui),
                    |ui| {
                        if cta_button(ui, cta_label, can_start, Vec2::new(104.0, 40.0)) {
                            start_clicked = true;
                        }
                    },
                );
            },
        );

        let mut open_iso_dlg = false;
        let mut open_folder_dlg = false;
        let iso_display = match &self.iso {
            IsoState::Valid(v) => v.path.display().to_string(),
            _ => String::new(),
        };
        let out_display = self.out_dir.display().to_string();
        egui::CentralPanel::default().frame(center_frame()).show(ctx, |ui| {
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
    pub(super) fn running_view(&mut self, ctx: &egui::Context) {
        let RunState::Running { cancel, step_index, step_label, progress, detail, logs, .. } = &self.run else {
            return;
        };
        // State 3: Installing
        let cancel = Arc::clone(cancel);
        let step_index = *step_index;
        let step_label = step_label.clone();
        let progress = *progress;
        let detail = detail.clone();

        let mut toggle_details = false;
        let show_details = self.show_details;
        egui::TopBottomPanel::bottom("running_footer").frame(footer_frame()).show_separator_line(false).show(
            ctx,
            |ui| {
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
            },
        );

        egui::CentralPanel::default().frame(center_frame()).show(ctx, |ui| {
            if !show_details {
                let avail = ui.available_height();
                ui.add_space(((avail - 64.0) * 0.5).max(8.0));
            }

            ui.horizontal(|ui| {
                ui.label(RichText::new(&step_label).color(TXT).size(14.5).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("Step {step_index} of {}", Step::ALL.len())).color(MUTED).size(13.0),
                    );
                });
            });

            ui.add_space(10.0);
            paint_progress_bar(ui, progress);
            ui.add_space(10.0);

            let sub = detail.as_deref().unwrap_or("This takes a few minutes. You can keep using your PC.");
            ui.label(RichText::new(sub).color(MUTED).size(13.0));

            log_drawer(ui, logs, show_details);
        });

        if toggle_details {
            self.show_details = !self.show_details;
        }
    }
    pub(super) fn done_view(&mut self, ctx: &egui::Context) {
        let RunState::Done { game_exe, out_dir } = &self.run else {
            return;
        };
        // State 4: Done
        let game_exe = game_exe.clone();
        let out_dir = out_dir.clone();
        let full_frame = egui::Frame::NONE.fill(BG).inner_margin(egui::Margin::symmetric(32, 28));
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
    pub(super) fn failed_view(&mut self, ctx: &egui::Context) {
        let RunState::Failed { step, message, compiler_error, logs } = &self.run else {
            return;
        };
        let step = *step;
        let message = message.clone();
        let compiler_error = *compiler_error;

        let mut toggle_details = false;
        let mut pick_compiler = false;
        let mut retry_clicked = false;
        let mut back_clicked = false;
        let show_details = self.show_details;

        egui::TopBottomPanel::bottom("failed_footer").frame(footer_frame()).show_separator_line(false).show(
            ctx,
            |ui| {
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
            },
        );

        egui::CentralPanel::default().frame(center_frame()).show(ctx, |ui| {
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

            log_drawer(ui, logs, show_details);
        });

        if toggle_details {
            self.show_details = !self.show_details;
        }
        if pick_compiler {
            self.pick_compiler();
        }
        if retry_clicked {
            self.start_install();
        } else if back_clicked {
            self.run = RunState::Idle;
        }
    }
    pub(super) fn cancelled_view(&mut self, ctx: &egui::Context) {
        let RunState::Cancelled { logs } = &self.run else {
            return;
        };

        let mut toggle_details = false;
        let mut back_clicked = false;
        let show_details = self.show_details;

        egui::TopBottomPanel::bottom("cancelled_footer").frame(footer_frame()).show_separator_line(false).show(
            ctx,
            |ui| {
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
            },
        );

        egui::CentralPanel::default().frame(center_frame()).show(ctx, |ui| {
            if !show_details {
                let avail = ui.available_height();
                ui.add_space(((avail - 56.0) * 0.5).max(16.0));
            }
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("Installation cancelled").color(TXT).size(20.0).strong());
                ui.add_space(6.0);
                ui.label(RichText::new("No changes were finalized.").color(MUTED).size(13.0));
            });
            log_drawer(ui, logs, show_details);
        });

        if toggle_details {
            self.show_details = !self.show_details;
        }
        if back_clicked {
            self.run = RunState::Idle;
        }
    }
}
