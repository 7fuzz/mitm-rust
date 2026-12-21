//! The Transfers tab: every copy of this tab, newest first, with a progress bar while it runs.
use std::time::Duration;

use eframe::egui::{self, RichText};

use super::transfer::Progress;
use super::transfer_log::{direction_arrow, State, TransferLog};

const REFRESH: Duration = Duration::from_millis(150);

pub fn show(ui: &mut egui::Ui, log: &TransferLog) {
    let entries = log.entries();
    ui.horizontal(|ui| {
        if ui.add_enabled(entries.iter().any(|e| !matches!(e.state, State::Running(_))), egui::Button::new("Clear finished")).clicked() {
            log.clear_finished();
        }
    });
    if entries.is_empty() {
        ui.weak("No copies yet");
        return;
    }
    if log.running() > 0 {
        ui.ctx().request_repaint_after(REFRESH);
    }
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        for entry in &entries {
            ui.horizontal(|ui| {
                ui.label(RichText::new(direction_arrow(entry.direction)).strong());
                ui.label(&entry.who);
                ui.label(RichText::new(&entry.remote).monospace());
                ui.weak(entry.at.format("%H:%M:%S").to_string());
            });
            match &entry.state {
                State::Running(progress) => running(ui, progress.as_ref()),
                State::Done(local) => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(RichText::new(local).monospace().weak()).selectable(true));
                        if let Some(folder) = std::path::Path::new(local).parent().filter(|_| local.starts_with('/')) {
                            if ui.small_button("Open folder").clicked() {
                                let _ = crate::util::files::open_external(folder);
                            }
                        }
                    });
                }
                State::Failed(error) => drop(ui.colored_label(ui.visuals().error_fg_color, error)),
            }
            ui.separator();
        }
    });
}

fn running(ui: &mut egui::Ui, progress: Option<&Progress>) {
    match progress {
        Some(p) => {
            let detail = [p.file.as_str(), p.size.as_str(), p.speed.as_str(), p.eta.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("  ");
            ui.add(egui::ProgressBar::new(f32::from(p.percent) / 100.0).text(format!("{}%  {detail}", p.percent)));
        }
        None => drop(ui.add(egui::ProgressBar::new(0.0).animate(true).text("Starting"))),
    }
}
