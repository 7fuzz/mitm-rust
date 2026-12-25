//! Saved SSH group definitions and one independently managed instance per launch.
use std::time::Instant;
use egui::RichText;
use mitm_core::agent_control::Mode;
use mitm_core::db::Db;
use serde::{Deserialize, Serialize};
use super::run::Run;
use super::store::Server;

const KEY: &str = "ssh_groups";

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Group {
    pub id: String,
    pub name: String,
    /// Credential IDs, not mutable server names.
    pub servers: Vec<String>,
    pub agent: bool,
    pub agent_name: String,
    pub mode: Mode,
    pub expiry_secs: u64,
    pub rotating: bool,
}
impl Default for Group {
    fn default() -> Self {
        Self { id: uuid::Uuid::new_v4().to_string(), name: String::new(), servers: Vec::new(), agent: true, agent_name: "agent".into(), mode: Mode::Full, expiry_secs: 1800, rotating: true }
    }
}

pub(super) struct Instance {
    pub id: u64,
    pub config: Group,
    pub members: Vec<Member>,
    pub show_keys: bool,
}
pub(super) struct Member {
    pub name: String,
    pub server: Option<Server>,
    pub needs_prompt: bool,
    pub session: Option<u64>,
    pub status: Status,
}
pub(super) enum Status {
    Queued,
    Prompting,
    Connecting { probe: Run, started: Instant },
    Ready,
    Failed(String),
}
impl Status {
    pub fn label(&self) -> &str {
        match self { Self::Queued => "Queued", Self::Prompting => "Waiting for key passphrase", Self::Connecting { .. } => "Connecting", Self::Ready => "Connected", Self::Failed(_) => "Failed" }
    }
}

pub(super) fn load(db: &Db) -> Vec<Group> {
    mitm_core::db::get_preference(db, KEY).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}
pub(super) fn save(db: &Db, groups: &[Group]) -> Result<(), String> {
    mitm_core::db::set_preference(db, KEY, &serde_json::to_string(groups).map_err(|e| e.to_string())?)
}
/// Resolve saved IDs via credentials, filtering out keys and deleted servers.
pub(super) fn server_ids(db: &Db, servers: &[Server]) -> Result<Vec<(String, String)>, String> {
    let entries = mitm_core::credentials::list_credentials(db).map_err(|e| e.to_string())?;
    Ok(servers.iter().filter_map(|s| entries.iter().find(|c| c.vault.eq_ignore_ascii_case(super::store::VAULT) && c.name.eq_ignore_ascii_case(&s.name)).map(|c| (c.id.clone(), s.name.clone()))).collect())
}

pub(super) struct Editor { pub group: Group, pub error: Option<String> }
impl Editor {
    pub fn show(&mut self, ctx: &egui::Context, choices: &[(String, String)]) -> Option<bool> {
        let mut result = None;
        egui::Window::new("SSH group").id(egui::Id::new("ssh_group_editor")).collapsible(false).resizable(true).show(ctx, |ui| {
            ui.label("Group name");
            ui.add(egui::TextEdit::singleline(&mut self.group.name).desired_width(300.0));
            ui.add_space(6.0);
            ui.strong("Servers");
            egui::ScrollArea::vertical().id_salt("ssh_group_editor_servers").max_height(180.0).show(ui, |ui| {
                let missing: Vec<_> = self.group.servers.iter().filter(|id| !choices.iter().any(|(available, _)| available == *id)).cloned().collect();
                for id in missing {
                    ui.horizontal(|ui| {
                        ui.colored_label(ui.visuals().error_fg_color, "Missing saved server");
                        if ui.small_button("Remove").clicked() { self.group.servers.retain(|selected| selected != &id); }
                    });
                }
                for (id, name) in choices {
                    let mut selected = self.group.servers.contains(id);
                    if ui.checkbox(&mut selected, name).changed() {
                        if selected { self.group.servers.push(id.clone()); } else { self.group.servers.retain(|s| s != id); }
                    }
                }
            });
            ui.separator();
            ui.checkbox(&mut self.group.agent, "Enable agent when group opens");
            ui.add_enabled_ui(self.group.agent, |ui| {
                ui.horizontal(|ui| { ui.label("Agent name"); ui.text_edit_singleline(&mut self.group.agent_name); });
                ui.horizontal(|ui| {
                    ui.label("Access");
                    for (mode, label) in [(Mode::ReadOnly, "Read-only"), (Mode::Ask, "Ask"), (Mode::Full, "Full")] { ui.selectable_value(&mut self.group.mode, mode, label); }
                });
                ui.horizontal(|ui| {
                    ui.label("Expires");
                    egui::ComboBox::from_id_salt("ssh_group_expiry").selected_text(match self.group.expiry_secs { 1800 => "30 minutes", 7200 => "2 hours", _ => "Until tab closes" }).show_ui(ui, |ui| {
                        for (secs, label) in [(1800, "30 minutes"), (7200, "2 hours"), (0, "Until tab closes")] { ui.selectable_value(&mut self.group.expiry_secs, secs, label); }
                    });
                });
                ui.checkbox(&mut self.group.rotating, "New passphrase after every command");
            });
            if let Some(error) = &self.error { ui.colored_label(ui.visuals().error_fg_color, error); }
            ui.horizontal(|ui| {
                if ui.button("Save group").clicked() { result = Some(true); }
                if ui.button("Cancel").clicked() { result = Some(false); }
            });
        });
        result
    }
}

pub(super) fn overview(ui: &mut egui::Ui, instance: &mut Instance, grants: Option<&mitm_core::agent_control::Grants>, sessions: &[super::OpenSession]) -> (Option<u64>, bool, Option<usize>) {
    let mut select = None;
    let mut disconnect = false;
    let mut retry = None;
    ui.heading(&instance.config.name);
    ui.weak(format!("Group session #{} · {} server(s)", instance.id, instance.members.len()));
    if instance.config.agent { ui.label(format!("Group setting: {} · {}", instance.config.agent_name, super::agent::mode_label(instance.config.mode))); }
    ui.horizontal(|ui| {
        if ui.button(if instance.show_keys { "Hide passphrases" } else { "Show passphrases" }).clicked() { instance.show_keys = !instance.show_keys; }
        if let Some(grants) = grants {
            let details: Vec<_> = instance.members.iter().filter_map(|m| m.session).filter_map(|id| sessions.iter().find(|s| s.id == id)).filter_map(|open| {
                let tab = open.tab();
                grants.current_passphrase(&tab).map(|key| format!("tab: {tab}\npassphrase: {key}"))
            }).collect();
            if ui.add_enabled(!details.is_empty(), egui::Button::new("Copy all agent details")).clicked() { ui.ctx().copy_text(details.join("\n\n")); }
        }
    });
    ui.separator();
    egui::ScrollArea::vertical().show(ui, |ui| {
        for (index, member) in instance.members.iter().enumerate() {
            ui.horizontal_wrapped(|ui| {
                ui.strong(&member.name);
                ui.weak(member.status.label());
                if let Status::Failed(error) = &member.status { ui.colored_label(ui.visuals().error_fg_color, error); if member.server.is_some() && ui.small_button("Retry").clicked() { retry = Some(index); } }
                if let Some(id) = member.session {
                    if ui.button("Open tab").clicked() { select = Some(id); }
                    if let Some(open) = sessions.iter().find(|s| s.id == id) {
                        if let Some(grants) = grants {
                            let tab = open.tab();
                            if let Some(key) = grants.current_passphrase(&tab) {
                                ui.label(RichText::new("Agent enabled").weak());
                                if instance.show_keys { ui.add(egui::Label::new(RichText::new(&key).monospace()).selectable(true)); }
                                if ui.small_button("Copy agent details").clicked() { ui.ctx().copy_text(format!("tab: {tab}\npassphrase: {key}")); }
                            }
                        }
                    }
                }
            });
            ui.separator();
        }
        if ui.button("Disconnect group").clicked() { disconnect = true; }
        ui.weak("Closes this group's tabs and revokes their agent access. Other tabs remain open.");
    });
    (select, disconnect, retry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_groups_follow_server_renames_and_keep_missing_ids() {
        let dir = std::env::temp_dir().join(format!("ssh-groups-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::new(dir.join("db"));
        mitm_core::db::init_database(&db, None).unwrap();
        let mut server = Server { name: "alpha".into(), host: "example.test".into(), ..Server::default() };
        super::super::store::save_server(&db, None, &server).unwrap();
        let ids = server_ids(&db, &[server.clone()]).unwrap();
        let group = Group { name: "Development".into(), servers: vec![ids[0].0.clone()], ..Group::default() };
        save(&db, &[group.clone()]).unwrap();
        server.name = "renamed".into();
        super::super::store::save_server(&db, Some("alpha"), &server).unwrap();
        let loaded = load(&db);
        assert_eq!(loaded[0].servers, group.servers);
        assert_eq!(server_ids(&db, &[server]).unwrap()[0], (group.servers[0].clone(), "renamed".into()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
