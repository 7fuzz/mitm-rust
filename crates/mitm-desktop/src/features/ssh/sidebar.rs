use egui::{Align, Layout, RichText};
use mitm_core::credentials;
use mitm_core::db::Db;

use super::form::ServerForm;
use super::keys::KeyForm;
use super::store::{self, Forward, Key, Server};
use super::tunnel::Tunnel;
use super::tunnel_run::Status;
use super::SshState;
use crate::ui::icons;
use crate::widgets::button::icon_button;
use crate::widgets::reorder;
use crate::widgets::search::search_field;

const ROW_HEIGHT: f32 = 24.0;
const ACTIONS_WIDTH: f32 = 48.0;

enum TunnelAction {
    Start(String, String),
    Stop(String, String),
    Open(String),
    Copy(String),
}

enum Action {
    Open(Server),
    OpenVia(Server, String),
    Edit(Server),
    Delete(String),
    Move { dragged: String, target: String, after: bool },
}

impl SshState {
    pub(super) fn sidebar(&mut self, ui: &mut egui::Ui, db: &Db) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.heading("Servers");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, icons::PLUS, "New server").clicked() {
                    self.form = Some(ServerForm::new(None, Server::default()).with_keys(self.key_names()));
                }
            });
        });
        if Self::locked(db) {
            ui.label(RichText::new("Servers are stored in credentials, which are locked.").weak());
            self.unlock_form(ui, db);
            return;
        }
        search_field(ui, &mut self.filter, "Filter servers");
        ui.add_space(2.0);
        if self.servers.is_empty() {
            ui.label(RichText::new("No servers yet").weak().small());
            return;
        }
        egui::Panel::bottom("ssh_keys").resizable(false).show(ui, |ui| self.key_list(ui, db));
        if self.servers.iter().any(|s| !s.tunnels.is_empty()) {
            let mut picked = None;
            egui::Panel::bottom("ssh_tunnels").resizable(true).default_size(110.0).show(ui, |ui| picked = self.tunnel_list(ui));
            match picked {
                Some(TunnelAction::Start(server, tunnel)) => {
                    let found = self.servers.iter().find(|s| s.name == server).and_then(|s| s.tunnels.iter().find(|t| t.name == tunnel).map(|t| (s, t)));
                    if let Some((server, tunnel)) = found {
                        self.tunnels.start(server, tunnel, ui.ctx());
                    }
                }
                Some(TunnelAction::Stop(server, tunnel)) => self.tunnels.stop(&server, &tunnel),
                Some(TunnelAction::Open(url)) => ui.ctx().open_url(egui::OpenUrl::new_tab(url)),
                Some(TunnelAction::Copy(url)) => ui.ctx().copy_text(url),
                None => {}
            }
        }
        let mut open_group = None;
        let mut edit_group = None;
        let mut delete_group = None;
        egui::CollapsingHeader::new(format!("Groups ({})", self.groups.len())).id_salt("ssh_groups").default_open(true).show(ui, |ui| {
            for group in &self.groups {
                ui.horizontal(|ui| {
                    if ui.button(if group.agent { format!("{} · {}", group.name, super::agent::mode_label(group.mode)) } else { group.name.clone() }).on_hover_text(if group.agent { format!("Open {} servers · agent {}", group.servers.len(), super::agent::mode_label(group.mode)) } else { format!("Open {} servers · agent off", group.servers.len()) }).clicked() { open_group = Some(group.clone()); }
                    if icon_button(ui, icons::PENCIL_SIMPLE, "Edit group").clicked() { edit_group = Some(group.clone()); }
                    if icon_button(ui, icons::TRASH, "Delete saved group").clicked() { delete_group = Some(group.id.clone()); }
                });
            }
            if ui.small_button("New group").clicked() { edit_group = Some(super::groups::Group::default()); }
        });
        if let Some(group) = open_group { self.launch_group(ui.ctx(), db, group); }
        if let Some(group) = edit_group { self.group_editor = Some(super::groups::Editor { group, error: None }); }
        if let Some(id) = delete_group {
            let mut groups = self.groups.clone();
            groups.retain(|g| g.id != id);
            match super::groups::save(db, &groups) { Ok(()) => self.groups = groups, Err(e) => self.error = Some(e) }
        }
        let filter = self.filter.trim().to_lowercase();
        let mut action = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for server in self.servers.iter().filter(|s| matches(s, &filter)) {
                if let Some(picked) = server_row(ui, server) {
                    action = Some(picked);
                }
            }
        });
        match action {
            Some(Action::Open(server)) => self.open(ui.ctx(), &server),
            Some(Action::OpenVia(server, host)) => self.open(ui.ctx(), &Server { host, ..server }),
            Some(Action::Edit(server)) => self.form = Some(ServerForm::new(Some(server.name.clone()), server).with_keys(self.key_names())),
            Some(Action::Move { dragged, target, after }) => {
                let names: Vec<String> = self.servers.iter().map(|s| s.name.clone()).collect();
                if let Err(e) = store::reorder_servers(db, &reorder::moved(&names, &dragged, &target, after)) {
                    self.error = Some(e);
                }
                self.reload(db);
            }
            Some(Action::Delete(name)) => {
                if let Err(e) = store::delete_server(db, &name) {
                    self.error = Some(e);
                }
                self.reload(db);
            }
            None => {}
        }
    }

    fn key_list(&mut self, ui: &mut egui::Ui, db: &Db) {
        let mut edit = None;
        let mut delete = None;
        egui::CollapsingHeader::new(format!("Keys ({})", self.keys.len())).id_salt("ssh_keys_header").show(ui, |ui| {
            for key in &self.keys {
                ui.horizontal(|ui| {
                    ui.label(&key.name);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, icons::TRASH, "Delete").clicked() {
                            delete = Some(key.name.clone());
                        }
                        if icon_button(ui, icons::PENCIL_SIMPLE, "Edit").clicked() {
                            edit = Some(key.clone());
                        }
                    });
                });
            }
            if ui.small_button("New key").clicked() {
                edit = Some(Key::default());
            }
        });
        if let Some(key) = edit {
            let previous = Some(key.name.clone()).filter(|n| !n.is_empty());
            self.key_form = Some(KeyForm::new(previous, key));
        }
        if let Some(name) = delete {
            let users: Vec<&str> = self.servers.iter().filter(|s| s.forward == Forward::App && s.forward_key.eq_ignore_ascii_case(&name)).map(|s| s.name.as_str()).collect();
            if users.is_empty() {
                match store::delete_key(db, &name) {
                    Ok(()) => self.reload(db),
                    Err(e) => self.error = Some(e),
                }
            } else {
                self.error = Some(format!("Key \"{name}\" is forwarded by {}", users.join(", ")));
            }
        }
    }

    pub(super) fn key_window(&mut self, ctx: &egui::Context, db: &Db) {
        let Some(form) = &mut self.key_form else { return };
        let mut outcome = None;
        egui::Window::new("Key").collapsible(false).resizable(false).show(ctx, |ui| outcome = form.show(ui));
        match outcome {
            Some(true) => {
                let (previous, key) = self.key_form.take().expect("form present").finish();
                match store::save_key(db, previous.as_deref(), &key) {
                    Ok(()) => self.reload(db),
                    Err(e) => {
                        self.error = Some(e);
                        self.key_form = Some(KeyForm::new(previous, key));
                    }
                }
            }
            Some(false) => self.key_form = None,
            None => {}
        }
    }

    fn tunnel_list(&self, ui: &mut egui::Ui) -> Option<TunnelAction> {
        let mut action = None;
        ui.add_space(4.0);
        ui.label(RichText::new("Tunnels").strong());
        egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
            for server in &self.servers {
                for tunnel in &server.tunnels {
                    let status = self.tunnels.status(&server.name, &tunnel.name);
                    if let Some(picked) = tunnel_row(ui, server, tunnel, status.as_ref()) {
                        action = Some(picked);
                    }
                }
            }
        });
        action
    }

    fn unlock_form(&mut self, ui: &mut egui::Ui, db: &Db) {
        let mut submit = false;
        ui.horizontal(|ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.unlock_password)
                    .password(true)
                    .hint_text("master password")
                    .desired_width(ui.available_width() - 70.0),
            );
            submit = ui.button("Unlock").clicked() || (edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
        });
        if submit {
            match credentials::unlock(db, &self.unlock_password) {
                Ok(()) => {
                    self.unlock_password.clear();
                    self.unlock_error = None;
                    self.unlocked = true;
                    self.reload(db);
                }
                Err(e) => self.unlock_error = Some(e.to_string()),
            }
        }
        if let Some(error) = &self.unlock_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }
}

fn matches(server: &Server, filter: &str) -> bool {
    filter.is_empty()
        || server.name.to_lowercase().contains(filter)
        || server.host.to_lowercase().contains(filter)
        || server.alt_hosts.iter().any(|h| h.to_lowercase().contains(filter))
        || server.tags.iter().any(|t| t.to_lowercase().contains(filter))
}

fn tunnel_row(ui: &mut egui::Ui, server: &Server, tunnel: &Tunnel, status: Option<&Status>) -> Option<TunnelAction> {
    use crate::ui::theme::Tone;
    let mut action = None;
    let colour = match status {
        Some(Status::Up) => Tone::Success.color(ui.visuals()),
        Some(Status::Failed(_)) => ui.visuals().error_fg_color,
        Some(Status::Connecting) => Tone::Warn.color(ui.visuals()),
        None => ui.visuals().weak_text_color(),
    };
    ui.horizontal(|ui| {
        ui.label(RichText::new("●").color(colour));
        let name = ui.label(format!("{} / {}", server.name, tunnel.name));
        ui.label(RichText::new(format!(":{}", tunnel.local_port)).weak().small());
        if let Some(Status::Failed(reason)) = status {
            name.on_hover_text(reason);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if status.is_some() {
                if icon_button(ui, icons::STOP, "Stop").clicked() {
                    action = Some(TunnelAction::Stop(server.name.clone(), tunnel.name.clone()));
                }
            } else if icon_button(ui, icons::PLAY, "Start").clicked() {
                action = Some(TunnelAction::Start(server.name.clone(), tunnel.name.clone()));
            }
            if let Some(url) = tunnel.url() {
                if icon_button(ui, icons::COPY, "Copy URL").clicked() {
                    action = Some(TunnelAction::Copy(url.clone()));
                }
                if icon_button(ui, icons::ARROW_SQUARE_OUT, "Open").clicked() {
                    action = Some(TunnelAction::Open(url));
                }
            }
        });
    });
    if let Some(Status::Failed(reason)) = status {
        ui.label(RichText::new(reason).small().color(ui.visuals().error_fg_color));
    }
    action
}

/// The actions sit in a fixed-width strip, so the row never depends on its content's width.
fn server_row(ui: &mut egui::Ui, server: &Server) -> Option<Action> {
    let (rect, row) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_HEIGHT), egui::Sense::click_and_drag());
    if row.hovered() {
        ui.painter().rect_filled(rect, 4, ui.visuals().widgets.hovered.weak_bg_fill);
    }
    let dropped = reorder::row(ui, &row, "ssh_servers", &server.name);
    let text_rect = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 8.0, rect.top()),
        egui::pos2((rect.right() - ACTIONS_WIDTH).max(rect.left() + 8.0), rect.bottom()),
    );
    let painter = ui.painter().with_clip_rect(text_rect);
    let font = egui::TextStyle::Body.resolve(ui.style());
    let name_width = painter.layout_no_wrap(server.name.clone(), font.clone(), ui.visuals().text_color()).size().x;
    painter.text(egui::pos2(text_rect.left(), rect.center().y), egui::Align2::LEFT_CENTER, &server.name, font, ui.visuals().text_color());
    painter.text(
        egui::pos2(text_rect.left() + name_width + 8.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        &server.host,
        egui::TextStyle::Small.resolve(ui.style()),
        ui.visuals().weak_text_color(),
    );

    let actions = egui::Rect::from_min_max(egui::pos2(rect.right() - ACTIONS_WIDTH, rect.top()), rect.right_bottom());
    let mut buttons = ui.new_child(egui::UiBuilder::new().max_rect(actions).layout(Layout::right_to_left(Align::Center)));
    let mut action = None;
    if icon_button(&mut buttons, icons::TRASH, "Delete").clicked() {
        action = Some(Action::Delete(server.name.clone()));
    }
    if icon_button(&mut buttons, icons::PENCIL_SIMPLE, "Edit").clicked() {
        action = Some(Action::Edit(server.clone()));
    }
    if action.is_none() && row.clicked() {
        action = Some(Action::Open(server.clone()));
    }
    if !server.alt_hosts.is_empty() {
        row.context_menu(|ui| {
            for host in std::iter::once(&server.host).chain(&server.alt_hosts) {
                if ui.button(format!("Connect via {host}")).clicked() {
                    action = Some(Action::OpenVia(server.clone(), host.clone()));
                    ui.close();
                }
            }
        });
    }
    if let Some((dragged, after)) = dropped {
        action = Some(Action::Move { dragged, target: server.name.clone(), after });
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        Server { name: "Web1".into(), host: "10.0.0.5".into(), tags: vec!["Prod".into()], ..Server::default() }
    }

    #[test]
    fn filter_matches_name_host_and_tags_case_insensitively() {
        for filter in ["", "web", "10.0", "prod"] {
            assert!(matches(&server(), filter), "{filter}");
        }
        assert!(!matches(&server(), "db"));
    }
}
