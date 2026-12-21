//! The window where the user copies a file over the run connection; the agent's copies go through `TabExec` instead.
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use eframe::egui;
use mitm_core::agent_control::host::{Direction, Transfer};

use super::run::SharedShell;
use super::transfer::Tools;

const USER_COPY_TIMEOUT: Duration = Duration::from_secs(900);

#[derive(Default)]
pub struct TransferForm {
    pub open: bool,
    upload: bool,
    local: String,
    remote: String,
    folder: bool,
    picking: Option<mpsc::Receiver<Option<PathBuf>>>,
    copying: Option<mpsc::Receiver<Result<String, String>>>,
    outcome: Option<Result<String, String>>,
}

impl TransferForm {
    pub fn show(&mut self, ctx: &egui::Context, shell: &SharedShell) {
        if !self.open {
            return;
        }
        self.collect(ctx);
        let mut open = true;
        egui::Window::new("Copy files").id(egui::Id::new("ssh_transfer")).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
            ui.set_max_width(480.0);
            let busy = self.copying.is_some();
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.upload, true, "Upload");
                ui.selectable_value(&mut self.upload, false, "Download");
            });
            if self.upload {
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.local).hint_text("Local file or folder").desired_width(340.0));
                    if ui.add_enabled(self.picking.is_none(), egui::Button::new("Browse")).clicked() {
                        self.pick(ctx);
                    }
                });
            }
            ui.add(egui::TextEdit::singleline(&mut self.remote).hint_text(if self.upload { "Remote destination" } else { "Remote file or folder" }).desired_width(f32::INFINITY));
            if !self.upload {
                ui.checkbox(&mut self.folder, "Folder");
            }
            let ready = !busy && !self.remote.trim().is_empty() && (!self.upload || !self.local.trim().is_empty()) && shell.connected();
            ui.horizontal(|ui| {
                if ui.add_enabled(ready, egui::Button::new(if self.upload { "Upload" } else { "Download" })).clicked() {
                    self.start(ctx, shell);
                }
                if busy {
                    ui.spinner();
                } else if !shell.connected() {
                    ui.weak("Connect first");
                }
            });
            match &self.outcome {
                Some(Ok(done)) => drop(ui.add(egui::Label::new(done).selectable(true))),
                Some(Err(error)) => drop(ui.colored_label(ui.visuals().error_fg_color, error)),
                None => {}
            }
        });
        self.open = open;
    }

    fn collect(&mut self, ctx: &egui::Context) {
        if let Some(picked) = self.picking.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.picking = None;
            if let Some(path) = picked {
                self.local = path.to_string_lossy().into_owned();
            }
        }
        if let Some(done) = self.copying.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.copying = None;
            self.outcome = Some(done);
        }
        if self.picking.is_some() || self.copying.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn pick(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let path = tokio::runtime::Builder::new_current_thread().enable_all().build().ok().and_then(|rt| rt.block_on(crate::util::files::pick_open(&[])));
            let _ = tx.send(path);
            ctx.request_repaint();
        });
        self.picking = Some(rx);
    }

    fn start(&mut self, ctx: &egui::Context, shell: &SharedShell) {
        let Some(target) = shell.target() else {
            self.outcome = Some(Err(super::run::NOT_CONNECTED.into()));
            return;
        };
        let direction = if self.upload { Direction::Upload } else { Direction::Download };
        let copy = Transfer { direction, local: self.local.trim().into(), remote: self.remote.trim().into(), recursive: self.folder };
        let (tx, rx) = mpsc::channel();
        let (ctx, log) = (ctx.clone(), shell.transfers().clone());
        std::thread::spawn(move || {
            let result = log.copy("You", &target, &copy, USER_COPY_TIMEOUT, &Tools::default()).map_err(|e| e.to_string()).map(|done| match copy.direction {
                Direction::Upload => format!("{} -> {}", done.local, done.remote),
                Direction::Download => format!("{} -> {}", done.remote, done.local),
            });
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.copying = Some(rx);
        self.outcome = None;
    }
}

