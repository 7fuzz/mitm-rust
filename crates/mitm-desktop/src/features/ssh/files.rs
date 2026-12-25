//! A small remote file browser using the already-open run connection.
use base64::Engine;
use serde::Deserialize;
use super::run::{Run, SharedShell, Status};
use super::agent_exec::sudo_setup;
use super::store::Server;
use crate::ui::icons;

#[derive(Deserialize)]
struct Entry { name: String, directory: bool }
#[derive(Deserialize)]
struct Reply { path: Option<String>, entries: Option<Vec<Entry>>, text: Option<String>, error: Option<String> }

enum Operation { List, Read, Save, Change(&'static str, String), Paste(&'static str, String) }
#[derive(Clone)]
struct Clipboard { path: String, cut: bool }
enum MenuAction { Copy(String, bool), Paste(String), Create(String, bool), Rename(String), Delete(String), ClearClipboard, Refresh }
struct Action { kind: &'static str, path: String, dest: String }
struct Pending { run: Run, op: Operation }
#[derive(Default)]
pub(super) struct Files {
    path: String,
    entries: Vec<Entry>,
    file: Option<String>,
    text: String,
    original: String,
    pending: Option<Pending>,
    error: Option<String>,
    loaded: bool,
    sudo: bool,
    action: Option<Action>,
    password: zeroize::Zeroizing<String>,
    clipboard: Option<Clipboard>,
}

impl Files {
    fn start(&mut self, shell: &SharedShell, ctx: &egui::Context, op: Operation, path: String) {
        let name = match op { Operation::List => "list", Operation::Read => "read", Operation::Save => "save", Operation::Change(name, _) | Operation::Paste(name, _) => name };
        let request = if matches!(op, Operation::Save) {
            serde_json::json!({"op": name, "path": path, "text": self.text, "original": self.original})
        } else if let Operation::Change(_, dest) | Operation::Paste(_, dest) = &op {
            serde_json::json!({"op": name, "path": path, "dest": dest})
        } else {
            serde_json::json!({"op": name, "path": path})
        };
        let script = base64::engine::general_purpose::STANDARD.encode(include_str!("files_remote.py"));
        let payload = request.to_string();
        let python = if self.sudo { "sudo -n python3" } else { "python3" };
        let setup = if self.sudo && !shell.has_sudo() && !self.password.is_empty() { Some(sudo_setup(&self.password)) } else { None };
        let command = format!("{}{python} -c 'import base64;exec(base64.b64decode(\"{script}\"))' <<'MITM_FILE_REQUEST'
{payload}
MITM_FILE_REQUEST", setup.as_ref().map_or(String::new(), |s| format!("{s}\n")));
        let (run, tx) = Run::new(0, String::new());
        match shell.submit_existing(&command, tx) {
            Ok(()) => { if setup.is_some() { shell.mark_sudo(); } self.pending = Some(Pending { run, op }); self.error = None; ctx.request_repaint(); }
            Err(e) => self.error = Some(e),
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some(pending) = &mut self.pending else { return };
        if !pending.run.poll() { ctx.request_repaint_after(std::time::Duration::from_millis(100)); return; }
        let pending = self.pending.take().unwrap();
        if pending.run.status != Status::Exited(Some(0)) {
            self.error = Some(format!("File operation failed: {}", pending.run.output.trim()));
            return;
        }
        match serde_json::from_str::<Reply>(&pending.run.output) {
            Ok(reply) if reply.error.is_some() => self.error = reply.error,
            Ok(reply) => match pending.op {
                Operation::List => { self.path = reply.path.unwrap_or_default(); self.entries = reply.entries.unwrap_or_default(); self.loaded = true; }
                Operation::Read => {
                    let decoded = reply.text.and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok()).and_then(|b| String::from_utf8(b).ok());
                    if let Some(text) = decoded { self.file = reply.path; self.text = text; self.original = self.text.clone(); }
                    else { self.error = Some("Invalid file response".into()); }
                }
                Operation::Save => { self.original = self.text.clone(); }
                Operation::Change(_, _) => { self.loaded = false; }
                Operation::Paste(kind, _) => { if kind == "move" { self.clipboard = None; } self.loaded = false; }
            },
            Err(_) => self.error = Some(format!("Could not read file response (is python3 installed?): {}", pending.run.output.trim())),
        }
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, shell: &SharedShell, server: &Server, password: &str) {
        self.password = zeroize::Zeroizing::new(password.to_owned());
        self.poll(ui.ctx());
        let connected = shell.connected();
        if !connected {
            ui.label("Connect to browse remote files.");
            if ui.button("Connect").clicked() {
                self.error = shell.connect(server, ui.ctx()).err();
            }
            if let Some(error) = &self.error { ui.colored_label(ui.visuals().error_fg_color, error); }
            return;
        }
        if !self.loaded && self.pending.is_none() && self.error.is_none() {
            self.start(shell, ui.ctx(), Operation::List, if self.path.is_empty() { "~".into() } else { self.path.clone() });
        }
        let busy = self.pending.is_some();
        ui.horizontal(|ui| {
            ui.label("Mode:");
            let old = self.sudo;
            ui.add_enabled_ui(!busy && self.file.is_none(), |ui| {
                ui.selectable_value(&mut self.sudo, false, "User");
                ui.selectable_value(&mut self.sudo, true, "sudo");
            });
            if old != self.sudo { self.loaded = false; self.error = None; }
        });
        if self.sudo && self.password.is_empty() && !shell.has_sudo() { ui.weak("Passwordless sudo, or set a sudo password in Settings."); }
        if busy { ui.spinner(); }
        if let Some(error) = &self.error { ui.colored_label(ui.visuals().error_fg_color, error); }
        if let Some(file) = &self.file {
            ui.label(egui::RichText::new(file).monospace());
            let dirty = self.text != self.original;
            ui.horizontal(|ui| {
                if ui.add_enabled(!busy && dirty, egui::Button::new("Save")).clicked() {
                    self.start(shell, ui.ctx(), Operation::Save, self.file.clone().unwrap());
                }
                if ui.add_enabled(!busy, egui::Button::new(if dirty { "Discard and close" } else { "Close" })).clicked() {
                    self.file = None;
                }
                if dirty { ui.weak("Unsaved changes"); }
            });
            egui::ScrollArea::both().id_salt("ssh_file_editor").auto_shrink(false).show(ui, |ui| {
                ui.add_enabled(!busy, egui::TextEdit::multiline(&mut self.text).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY).desired_rows(20));
            });
            return;
        }
        ui.horizontal(|ui| {
            let enter = ui.add_enabled(!busy, egui::TextEdit::singleline(&mut self.path).desired_width((ui.available_width() - 100.0).max(40.0))).lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.add_enabled(!busy, egui::Button::new("Go")).clicked() || enter { self.start(shell, ui.ctx(), Operation::List, self.path.clone()); }
            if ui.add_enabled(!busy, egui::Button::new("↑")).on_hover_text("Parent directory").clicked() {
                self.start(shell, ui.ctx(), Operation::List, format!("{}/..", self.path));
            }
        });
        if let Some(clipboard) = &self.clipboard {
            ui.add(egui::Label::new(egui::RichText::new(format!("{}: {}", if clipboard.cut { "Move" } else { "Copy" }, clipboard.path)).weak()).truncate())
                .on_hover_text(format!("{}\nRight-click a folder or empty space to paste.", clipboard.path));
        }
        let mut selected = None;
        let mut command = None;
        let current = self.path.clone();
        let has_clipboard = self.clipboard.is_some();
        let hint = ui.add(egui::Label::new("Right-click files or empty space for actions").sense(egui::Sense::click()));
        if !busy { hint.context_menu(|ui| folder_menu(ui, &current, has_clipboard, &mut command)); }
        let row_width = (ui.available_width() - 24.0).max(20.0);
        egui::ScrollArea::vertical().id_salt("ssh_files").auto_shrink([false, false]).show(ui, |ui| {
            for entry in &self.entries {
                let path = format!("{}/{}", current.trim_end_matches('/'), entry.name);
                let response = ui.add_enabled_ui(!busy, |ui| {
                    ui.allocate_ui_with_layout(egui::vec2(row_width, 22.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(format!("{}  {}", if entry.directory { icons::FOLDER } else { icons::FILE }, entry.name)).truncate().sense(egui::Sense::click()))
                    }).inner
                }).inner;
                if response.clicked() { selected = Some((entry.directory, entry.name.clone())); }
                response.context_menu(|ui| {
                    if ui.button("Copy").clicked() { command = Some(MenuAction::Copy(path.clone(), false)); ui.close(); }
                    if ui.button("Cut (move)").clicked() { command = Some(MenuAction::Copy(path.clone(), true)); ui.close(); }
                    if ui.button("Rename / move to…").clicked() { command = Some(MenuAction::Rename(path.clone())); ui.close(); }
                    if ui.button("Delete…").clicked() { command = Some(MenuAction::Delete(path.clone())); ui.close(); }
                    if entry.directory { ui.separator(); folder_menu(ui, &path, has_clipboard, &mut command); }
                });
            }
            let remaining = (ui.clip_rect().bottom() - ui.cursor().top()).max(40.0);
            let empty = ui.allocate_response(egui::vec2(row_width, remaining), egui::Sense::click());
            if !busy { empty.context_menu(|ui| folder_menu(ui, &current, has_clipboard, &mut command)); }
        });
        if let Some(command) = command {
            match command {
                MenuAction::Copy(path, cut) => self.clipboard = Some(Clipboard { path, cut }),
                MenuAction::ClearClipboard => self.clipboard = None,
                MenuAction::Refresh => self.start(shell, ui.ctx(), Operation::List, self.path.clone()),
                MenuAction::Create(path, directory) => self.action = Some(Action { kind: if directory { "mkdir" } else { "create" }, path, dest: String::new() }),
                MenuAction::Rename(path) => self.action = Some(Action { kind: "move", dest: path.clone(), path }),
                MenuAction::Delete(path) => self.action = Some(Action { kind: "delete", dest: String::new(), path }),
                MenuAction::Paste(directory) => if let Some(clipboard) = &self.clipboard {
                    let source = clipboard.path.clone();
                    let dest = format!("{}/{}", directory.trim_end_matches('/'), source.rsplit('/').next().unwrap_or_default());
                    self.start(shell, ui.ctx(), Operation::Paste(if clipboard.cut { "move" } else { "copy" }, dest), source);
                },
            }
        }
        self.action_window(ui.ctx(), shell);
        if let Some((directory, name)) = selected {
            let path = format!("{}/{}", self.path.trim_end_matches('/'), name);
            self.start(shell, ui.ctx(), if directory { Operation::List } else { Operation::Read }, path);
        }
    }
    fn action_window(&mut self, ctx: &egui::Context, shell: &SharedShell) {
        let Some(action) = &mut self.action else { return };
        let mut submit = false;
        let mut cancel = false;
        egui::Window::new(format!("{} · {}", action.kind, if self.sudo { "sudo" } else { "user" }))
            .id(egui::Id::new("ssh_file_action")).collapsible(false).resizable(true).show(ctx, |ui| {
                if action.kind == "delete" {
                    ui.label("Permanently delete this item and everything inside it?");
                    ui.label(&action.path);
                } else {
                    if action.kind == "copy" || action.kind == "move" { ui.label(format!("From: {}", action.path)); }
                    ui.label(if action.kind == "mkdir" || action.kind == "create" { "Name or path" } else { "Destination path" });
                    ui.add(egui::TextEdit::singleline(&mut action.dest).desired_width(400.0));
                }
                ui.horizontal(|ui| {
                    submit = ui.add_enabled(action.kind == "delete" || !action.dest.trim().is_empty(), egui::Button::new(if action.kind == "delete" { "Delete permanently" } else { "Apply" })).clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if cancel { self.action = None; }
        if submit {
            let action = self.action.take().unwrap();
            let path = if action.kind == "create" || action.kind == "mkdir" {
                if action.dest.starts_with('/') { action.dest.clone() } else { format!("{}/{}", action.path.trim_end_matches('/'), action.dest) }
            } else { action.path };
            let dest = if (action.kind == "copy" || action.kind == "move") && !action.dest.starts_with('/') {
                format!("{}/{}", self.path.trim_end_matches('/'), action.dest)
            } else { action.dest };
            self.start(shell, ctx, Operation::Change(action.kind, dest), path);
        }
    }

}

fn folder_menu(ui: &mut egui::Ui, directory: &str, has_clipboard: bool, command: &mut Option<MenuAction>) {
    if ui.button("Refresh current folder").clicked() { *command = Some(MenuAction::Refresh); ui.close(); }
    if ui.button("New file…").clicked() { *command = Some(MenuAction::Create(directory.into(), false)); ui.close(); }
    if ui.button("New folder…").clicked() { *command = Some(MenuAction::Create(directory.into(), true)); ui.close(); }
    if ui.add_enabled(has_clipboard, egui::Button::new("Paste")).clicked() { *command = Some(MenuAction::Paste(directory.into())); ui.close(); }
    if has_clipboard && ui.button("Clear file clipboard").clicked() { *command = Some(MenuAction::ClearClipboard); ui.close(); }
}
