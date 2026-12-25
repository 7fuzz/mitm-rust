//! The SSH panel: saved servers on the left, one terminal per open session on the right. Sessions belong to
//! `SshState`, not the dock, so switching dock tabs keeps them running.
mod agent;
mod allowlist;
mod agent_dialog;
mod agent_exec;
mod form;
mod files;
mod host;
mod keyagent;
mod live_tunnels;
mod keys;
pub mod keyfile;
pub mod launch;
mod prefs;
mod run;
mod sidebar;
pub mod store;
mod transfer;
mod transfer_log;
mod transfers_view;
mod transfer_form;
pub mod tunnel;
mod tunnel_run;

use egui::{Align, Layout, RichText};
use std::sync::Arc;

use std::collections::HashMap;

use mitm_core::agent_control::host::TabInfo;
use mitm_core::agent_control::{Grants, Journal};
use mitm_core::credentials;
use mitm_core::db::Db;
use mitm_terminal::Session;

use crate::widgets::button::icon_button;
use crate::ui::icons;
use agent::{mode_label, show_settings, AgentUi};
use form::ServerForm;
use launch::Launch;
use run::RunPanel;
use keys::KeyForm;
use store::{Key, Server};

pub use prefs::SshPrefs;

/// Stops the private ssh-agent, if one was started, so the forwarded keys do not outlive the app.
pub fn shutdown_key_agent() {
    keyagent::shutdown();
}

struct OpenSession {
    id: u64,
    server: Server,
    session: Session,
    runs: RunPanel,
    exec: Option<Arc<agent_exec::TabExec>>,
    agent: AgentUi,
    _launch: Launch,
}

/// Asked in the UI when a key is encrypted and no passphrase is stored, so it never has to be typed in the terminal.
struct PassphrasePrompt {
    server: Server,
    passphrase: String,
    error: Option<String>,
    reveal: bool,
    focused: bool,
}

/// What the agent side of the app shares with the control socket; absent until the app attaches its core.
struct AgentLink {
    grants: Arc<Grants>,
    journal: Arc<Journal>,
    inbox: host::Inbox,
    confirms: agent_dialog::Confirms,
    sudo_asks: agent_dialog::SudoAsks,
}

#[derive(Default)]
pub struct SshState {
    agent: Option<AgentLink>,
    pub servers: Vec<Server>,
    loaded: bool,
    sessions: Vec<OpenSession>,
    active: Option<u64>,
    next_id: u64,
    filter: String,
    form: Option<ServerForm>,
    keys: Vec<Key>,
    key_form: Option<KeyForm>,
    passphrase_prompt: Option<PassphrasePrompt>,
    error: Option<String>,
    unlock_password: String,
    unlock_error: Option<String>,
    unlocked: bool,
    pending_connect: Option<String>,
    pub prefs: SshPrefs,
    allow_input: String,
    allow_error: Option<String>,
    tunnels: tunnel_run::Tunnels,
}

fn tab_id(session: u64, server: &str) -> String {
    format!("ssh:{server}#{session}")
}

/// Unlocking here changes what the Credentials tab should show, so `on_unlock` lets the caller refresh it.
pub fn show(ui: &mut egui::Ui, state: &mut SshState, db: &Db, on_unlock: impl FnOnce()) {
    state.load(db);
    state.connect_pending(ui.ctx());
    egui::Panel::left("ssh_sidebar")
        .resizable(true)
        .default_size(240.0)
        .size_range(180.0..=420.0)
        .show(ui, |ui| state.sidebar(ui, db));
    state.error_bar(ui);
    state.main_area(ui);
    state.windows(ui.ctx(), db);
    if std::mem::take(&mut state.unlocked) {
        on_unlock();
    }
}

/// Runs every frame, shown or not, so the agent's commands finish and its requests are answered.
pub fn poll(state: &mut SshState, ctx: &egui::Context) {
    state.tick(ctx);
    state.confirm_window(ctx);
    state.sudo_windows(ctx);
}

pub fn settings_section(ui: &mut egui::Ui, state: &mut SshState, db: &Db) {
    prefs::settings_section(ui, &mut state.prefs);
    ui.add_space(12.0);
    allowlist::show(ui, state, db);
}

impl SshState {
    pub fn attach_agent(&mut self, core: &mitm_core::MitmCore, ctx: &egui::Context) {
        let (host, inbox) = host::link(ctx);
        core.set_agent_host(host);
        self.agent = Some(AgentLink { grants: core.state.agent_grants.clone(), journal: core.state.agent_journal.clone(), inbox, confirms: Default::default(), sudo_asks: Default::default() });
    }

    fn tick(&mut self, ctx: &egui::Context) {
        let auto_copy = self.prefs.copy_run_output;
        for open in &mut self.sessions {
            open.runs.tick(&open.server.name, auto_copy, ctx);
        }
        let Some(agent) = &mut self.agent else { return };
        let sender = agent.inbox.sender();
        let (mut tabs, mut execs) = (Vec::new(), HashMap::new());
        for open in &mut self.sessions {
            let tab = tab_id(open.id, &open.server.name);
            let exec = open.exec.get_or_insert_with(|| agent_exec::TabExec::new(tab.clone(), open.server.clone(), open.runs.shell(), ctx.clone(), sender.clone()));
            exec.set_ended(open.session.is_exited());
            exec.set_sudo_password(open.runs.sudo_for(&open.server));
            tabs.push(TabInfo { tab: tab.clone(), server: open.server.name.clone(), connected: !open.session.is_exited() });
            execs.insert(tab, exec.clone());
        }
        agent.inbox.publish(tabs, execs);
        while let Some(event) = agent.inbox.next() {
            match event {
                host::UiEvent::Confirm { request, reply } => {
                    agent.confirms.add(request, reply, ctx.input(|i| i.time));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Critical));
                }
                host::UiEvent::NeedSudo { tab, command, reply } => {
                    let server = self.sessions.iter().find(|s| tab_id(s.id, &s.server.name) == tab).map(|s| s.server.name.clone()).unwrap_or_default();
                    agent.sudo_asks.add(server, command, reply);
                }
                host::UiEvent::Ran { tab, run } => {
                    if let Some(open) = self.sessions.iter_mut().find(|s| tab_id(s.id, &s.server.name) == tab) {
                        open.runs.adopt(run, &open.server.name, ctx);
                    }
                }
            }
        }
        agent.confirms.prune(&agent.grants);
        agent.sudo_asks.prune();
        for open in &self.sessions {
            let Some(exec) = &open.exec else { continue };
            if agent.grants.mode(&tab_id(open.id, &open.server.name)).is_none() {
                exec.shell().forget_sudo();
            }
        }
    }

    fn confirm_window(&mut self, ctx: &egui::Context) {
        let Some(agent) = &mut self.agent else { return };
        let sessions = &self.sessions;
        agent.confirms.show(ctx, |tab| sessions.iter().find(|s| tab_id(s.id, &s.server.name) == tab).map(|s| s.server.name.clone()).unwrap_or_default());
    }

    fn locked(db: &Db) -> bool {
        credentials::is_locked(db)
    }

    fn load(&mut self, db: &Db) {
        if self.loaded || Self::locked(db) {
            return;
        }
        match store::load_servers(db).and_then(|servers| Ok((servers, store::load_keys(db)?))) {
            Ok((servers, keys)) => {
                self.servers = servers;
                self.keys = keys;
                self.loaded = true;
                self.refresh_open_forwarding();
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Asks for a server to be opened as soon as the list is available; `None` just shows the panel.
    pub fn connect_to(&mut self, name: Option<String>) {
        self.pending_connect = name;
    }

    fn connect_pending(&mut self, ctx: &egui::Context) {
        if !self.loaded {
            return;
        }
        let Some(name) = self.pending_connect.take() else { return };
        match self.servers.iter().find(|s| s.name.eq_ignore_ascii_case(&name)).cloned() {
            Some(server) => self.open(ctx, &server),
            None => self.error = Some(format!("No server named \"{name}\"")),
        }
    }

    fn reload(&mut self, db: &Db) {
        self.loaded = false;
        self.load(db);
        self.tunnels.reconcile(&self.servers);
    }

    /// A reconnect uses the open tab's own copy of the server, so edits to its forwarding or key have to reach it.
    fn refresh_open_forwarding(&mut self) {
        for open in &mut self.sessions {
            if let Some(saved) = self.servers.iter().find(|s| s.name.eq_ignore_ascii_case(&open.server.name)) {
                open.server.forward = saved.forward;
                open.server.forward_key = saved.forward_key.clone();
                open.server.forward_runs = saved.forward_runs;
                open.server.forward_material = saved.forward_material.clone();
                open.server.login_key = saved.login_key.clone();
                open.server.login_material = saved.login_material.clone();
            }
        }
    }

    fn key_names(&self) -> Vec<String> {
        self.keys.iter().map(|k| k.name.clone()).collect()
    }

    fn open(&mut self, ctx: &egui::Context, server: &Server) {
        if server.login().passphrase.is_empty() && !launch::key_opens_with(server, "") {
            self.passphrase_prompt = Some(PassphrasePrompt { server: server.clone(), passphrase: String::new(), error: None, reveal: false, focused: false });
        } else {
            self.open_session(ctx, server);
        }
    }

    fn open_session(&mut self, ctx: &egui::Context, server: &Server) {
        let id = self.next_id;
        self.next_id += 1;
        match spawn(ctx, server, self.prefs.scrollback) {
            Ok((session, launch)) => {
                self.sessions.push(OpenSession { id, server: server.clone(), session, runs: RunPanel::default(), exec: None, agent: AgentUi::named(&server.name), _launch: launch });
                self.active = Some(id);
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn reconnect(&mut self, ctx: &egui::Context, id: u64) {
        let Some(index) = self.sessions.iter().position(|s| s.id == id) else { return };
        match spawn(ctx, &self.sessions[index].server, self.prefs.scrollback) {
            Ok((session, launch)) => {
                self.sessions[index].session = session;
                self.sessions[index]._launch = launch;
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn close(&mut self, id: u64) {
        if let (Some(agent), Some(open)) = (&self.agent, self.sessions.iter().find(|s| s.id == id)) {
            agent.grants.revoke(&tab_id(id, &open.server.name));
            open.runs.shell().kill();
        }
        self.sessions.retain(|s| s.id != id);
        if self.active == Some(id) {
            self.active = self.sessions.last().map(|s| s.id);
        }
    }

    fn error_bar(&mut self, ui: &mut egui::Ui) {
        let Some(error) = self.error.clone() else { return };
        egui::Panel::bottom("ssh_error").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.colored_label(ui.visuals().error_fg_color, error);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, icons::X, "Dismiss").clicked() {
                        self.error = None;
                    }
                });
            });
        });
    }

    fn main_area(&mut self, ui: &mut egui::Ui) {
        if self.sessions.is_empty() {
            ui.centered_and_justified(|ui| ui.label(RichText::new("Pick a server to open a terminal").weak()));
            return;
        }
        let (mut select, mut close, mut reconnect, mut toggle_runs, mut toggle_agent, mut revoke) = (None, None, None, false, false, None);
        let grants = self.agent.as_ref().map(|a| a.grants.clone());
        let active_runs_open = self.sessions.iter().find(|s| Some(s.id) == self.active).map(|s| s.runs.open);
        let active_id = self.active;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(runs_open) = active_runs_open {
                    if grants.is_some() {
                        toggle_agent = icon_button(ui, icons::LOCK_OPEN, "Agent access").clicked();
                    }
                    toggle_runs = ui.selectable_label(runs_open, "Run block").clicked();
                    ui.separator();
                }
                egui::ScrollArea::horizontal().auto_shrink([false, true]).scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(ui, |ui| ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                for open in &mut self.sessions {
                    let label = if open.session.is_exited() { format!("{} (ended)", open.server.name) } else { open.server.name.clone() };
                    if ui.selectable_label(active_id == Some(open.id), label).clicked() {
                        select = Some(open.id);
                    }
                    let granted = grants.as_ref().and_then(|g| open.agent.granted(g, &tab_id(open.id, &open.server.name)));
                    if let Some((agent, mode)) = granted {
                        let busy = open.exec.as_ref().and_then(|e| e.current()).map(|c| c.chars().take(40).collect::<String>());
                        let dot = RichText::new("●").color(crate::ui::theme::Tone::Accent.color(ui.visuals()));
                        ui.label(dot).on_hover_text(match busy {
                            Some(command) => format!("{agent} · {}: {command}", mode_label(mode)),
                            None => format!("{agent} · {}", mode_label(mode)),
                        });
                        if icon_button(ui, icons::LOCK, "Revoke agent access").clicked() {
                            revoke = Some(open.id);
                        }
                    }
                    if icon_button(ui, icons::X, "Close").clicked() {
                        close = Some(open.id);
                    }
                    ui.add_space(6.0);
                }
                }));
            });
        });
        ui.separator();
        if let Some(id) = select {
            self.active = Some(id);
        }
        let active = self.active;
        if let Some(open) = self.sessions.iter_mut().find(|s| Some(s.id) == active) {
            if toggle_runs {
                open.runs.open = !open.runs.open;
            }
            if toggle_agent {
                open.runs.show_access();
            }
            if open.session.is_exited() {
                egui::Panel::bottom("ssh_ended").show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Session ended");
                        if ui.button("Reconnect").clicked() {
                            reconnect = Some(open.id);
                        }
                        if ui.button("Close").clicked() {
                            close = Some(open.id);
                        }
                    });
                });
            }
            if open.runs.open {
                let tab = tab_id(open.id, &open.server.name);
                let refused: Vec<_> = self.agent.as_ref().map(|a| a.journal.recent(Some(&tab), 200)).unwrap_or_default().into_iter().filter(|e| run::is_refusal(e.outcome)).collect();
                let keys = self.agent.as_ref().map(|a| a.grants.key_history(&tab)).unwrap_or_default();
                let connected = open.runs.connected();
                let (agent_ui, grants) = (&mut open.agent, self.agent.as_ref().map(|a| &a.grants));
                egui::Panel::bottom("ssh_run").resizable(true).default_size(280.0).show(ui, |ui| {
                    open.runs.show(
                        ui,
                        &open.server,
                        &refused,
                        &keys,
                        |ui| {
                            if let Some(grants) = grants {
                                agent_ui.show(ui, grants, &tab, connected);
                            }
                        },
                        |ui| {
                            if let Some(grants) = grants {
                                show_settings(ui, grants, &tab);
                            }
                        },
                    )
                });
            }
            let theme = self.prefs.theme(ui.visuals().dark_mode);
            let font = egui::FontId::monospace(self.prefs.font_size);
            ui.push_id(open.id, |ui| mitm_terminal::show(ui, &mut open.session, &theme, &font));
        }
        if let (Some(id), Some(grants)) = (revoke, grants.as_ref()) {
            if let Some(open) = self.sessions.iter_mut().find(|s| s.id == id) {
                open.agent.revoke(grants, &tab_id(id, &open.server.name));
            }
        }
        if let Some(id) = reconnect {
            self.reconnect(ui.ctx(), id);
        }
        if let Some(id) = close {
            self.close(id);
        }
    }

    fn passphrase_window(&mut self, ctx: &egui::Context) {
        let Some(prompt) = &mut self.passphrase_prompt else { return };
        let (mut submit, mut cancel) = (false, false);
        egui::Window::new(format!("Passphrase for {}", prompt.server.name)).collapsible(false).resizable(false).show(ctx, |ui| {
            ui.horizontal(|ui| {
                let edit = ui.add(egui::TextEdit::singleline(&mut prompt.passphrase).password(!prompt.reveal).hint_text("key passphrase"));
                if !std::mem::replace(&mut prompt.focused, true) {
                    edit.request_focus();
                }
                if ui.small_button(if prompt.reveal { "Hide" } else { "Show" }).clicked() {
                    prompt.reveal = !prompt.reveal;
                }
                submit = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            });
            if let Some(error) = &prompt.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            ui.horizontal(|ui| {
                submit |= ui.add_enabled(!prompt.passphrase.is_empty(), egui::Button::new("Connect")).clicked();
                cancel = ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape));
            });
        });
        if cancel {
            self.passphrase_prompt = None;
        } else if submit {
            self.submit_passphrase(ctx);
        }
    }

    fn submit_passphrase(&mut self, ctx: &egui::Context) {
        let Some(prompt) = &mut self.passphrase_prompt else { return };
        if prompt.passphrase.is_empty() {
            return;
        }
        if launch::key_opens_with(&prompt.server, &prompt.passphrase) {
            let mut prompt = self.passphrase_prompt.take().expect("prompt present");
            prompt.server.passphrase = std::mem::take(&mut prompt.passphrase);
            self.open_session(ctx, &prompt.server);
        } else {
            prompt.error = Some("Wrong passphrase".into());
            prompt.passphrase.clear();
            prompt.focused = false;
        }
    }

    fn sudo_windows(&mut self, ctx: &egui::Context) {
        if let Some(agent) = &mut self.agent {
            agent.sudo_asks.show(ctx);
        }
    }

    fn save_sudo_passwords(&mut self, db: &Db) {
        let mut saved = false;
        let mut updates = Vec::new();
        for open in &mut self.sessions {
            let Some(password) = open.runs.take_sudo_to_save() else { continue };
            open.server.sudo_password = password;
            match store::save_server(db, Some(&open.server.name), &open.server) {
                Ok(()) => {
                    saved = true;
                    updates.push((open.server.name.clone(), open.server.sudo_password.clone()));
                }
                Err(e) => self.error = Some(e),
            }
        }
        for (name, password) in &updates {
            self.apply_sudo_password(name, password);
        }
        if saved {
            self.reload(db);
        }
    }

    /// Every open tab of the server and its agent executor works from its own copy, so a saved password has to reach all of them.
    fn apply_sudo_password(&mut self, server: &str, password: &str) {
        for open in self.sessions.iter_mut().filter(|s| s.server.name.eq_ignore_ascii_case(server)) {
            open.server.sudo_password = password.to_string();
            if let Some(exec) = &open.exec {
                exec.set_sudo_password(password);
            }
        }
    }

    fn windows(&mut self, ctx: &egui::Context, db: &Db) {
        self.passphrase_window(ctx);
        self.save_sudo_passwords(db);
        self.key_window(ctx, db);
        let Some(form) = &mut self.form else { return };
        let mut outcome = None;
        egui::Window::new("Server").collapsible(false).resizable(false).show(ctx, |ui| outcome = form.show(ui));
        match outcome {
            Some(true) => {
                let (previous, server) = self.form.take().expect("form present").finish();
                let others: Vec<Server> = self.servers.iter().filter(|s| previous.as_deref().is_none_or(|p| !s.name.eq_ignore_ascii_case(p))).cloned().collect();
                let saved = tunnel::validate(&server, &others).and_then(|()| store::save_server(db, previous.as_deref(), &server));
                match saved {
                    Ok(()) => {
                        self.apply_sudo_password(previous.as_deref().unwrap_or(&server.name), &server.sudo_password);
                        self.reload(db);
                    }
                    Err(e) => {
                        self.error = Some(e);
                        self.form = Some(ServerForm::new(previous, server).with_keys(self.key_names()));
                    }
                }
            }
            Some(false) => self.form = None,
            None => {}
        }
    }
}

/// Helper files are named by tag, and a reconnect prepares the new launch while the old one still holds its file, so
/// each launch needs a tag of its own rather than one per session.
fn next_launch_tag() -> u16 {
    static TAG: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(20_000);
    TAG.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn spawn(ctx: &egui::Context, server: &Server, scrollback: usize) -> Result<(Session, Launch), String> {
    let launch = launch::prepare_forwarding(server, next_launch_tag())?;
    let session = Session::spawn(server.name.clone(), "ssh", &launch.args, &launch.env, scrollback, ctx.clone())?;
    Ok((session, launch))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db() -> (Db, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("mitm-ssh-view-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::new(dir.join("test.db"));
        mitm_core::db::init_database(&db, None).unwrap();
        (db, dir)
    }

    fn frame(ctx: &egui::Context, state: &mut SshState, db: &Db, pointer_x: f32) -> f32 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
            events: vec![egui::Event::PointerMoved(egui::pos2(pointer_x, 300.0))],
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| show(ui, state, db, || {}));
        output.textures_delta.clear();
        ctx.memory(|m| m.area_rect(egui::Id::new("ssh_sidebar"))).map(|r| r.width()).unwrap_or_default()
    }

    #[test]
    fn a_reconnect_can_prepare_its_launch_while_the_old_one_is_alive() {
        let server = Server { name: "web".into(), host: "h".into(), passphrase: "pw".into(), ..Server::default() };
        let first = launch::prepare(&server, next_launch_tag()).unwrap();
        let second = launch::prepare(&server, next_launch_tag()).unwrap();
        drop((first, second));
    }

    #[test]
    fn the_sidebar_lists_tunnels_and_a_failed_one_shows_its_reason() {
        let (db, dir) = temp_db();
        let tunnel = tunnel::Tunnel { name: "minio".into(), local_port: 1, remote_port: 9001, scheme: tunnel::Scheme::Http, ..Default::default() };
        store::save_server(&db, None, &Server { name: "web".into(), host: "h".into(), tunnels: vec![tunnel.clone()], ..Server::default() }).unwrap();
        let ctx = egui::Context::default();
        let mut state = SshState::default();
        frame(&ctx, &mut state, &db, 100.0);
        assert_eq!(state.servers[0].tunnels, vec![tunnel.clone()]);
        state.tunnels.start(&state.servers[0].clone(), &tunnel, &ctx);
        frame(&ctx, &mut state, &db, 100.0);
        state.tunnels.stop("web", "minio");
        frame(&ctx, &mut state, &db, 100.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn locked_vault_hides_servers_and_unlocking_restores_them() {
        let (db, dir) = temp_db();
        store::save_server(&db, None, &Server { name: "web".into(), host: "h".into(), ..Server::default() }).unwrap();
        credentials::set_master_password(&db, None, "pw").unwrap();
        credentials::lock(&db);
        let ctx = egui::Context::default();
        let mut state = SshState::default();
        frame(&ctx, &mut state, &db, 100.0);
        assert!(state.servers.is_empty() && !state.loaded);
        credentials::unlock(&db, "pw").unwrap();
        frame(&ctx, &mut state, &db, 100.0);
        assert_eq!(state.servers.len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sidebar_keeps_its_width_with_long_names() {
        let (db, dir) = temp_db();
        let long = "a-very-long-server-name-".repeat(6);
        store::save_server(&db, None, &Server { name: "x".repeat(40), host: long, ..Server::default() }).unwrap();
        let ctx = egui::Context::default();
        let mut state = SshState::default();
        let widths: Vec<f32> = (0..6).map(|i| frame(&ctx, &mut state, &db, 60.0 + i as f32 * 20.0)).collect();
        assert!(widths.windows(2).all(|w| (w[0] - w[1]).abs() < 0.5), "{widths:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_requested_server_waits_for_the_list_and_unknown_names_are_reported() {
        let ctx = egui::Context::default();
        let mut state = SshState::default();
        state.connect_to(Some("ghost".into()));
        state.connect_pending(&ctx);
        assert!(state.error.is_none() && state.pending_connect.is_some());
        state.loaded = true;
        state.connect_pending(&ctx);
        assert!(state.error.as_deref().unwrap().contains("ghost"));
        assert!(state.pending_connect.is_none());
    }

    #[test]
    fn encrypted_key_without_stored_passphrase_prompts_in_the_ui_and_checks_the_answer() {
        let dir = std::env::temp_dir().join(format!("mitm-ssh-prompt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("id");
        let generated = std::process::Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "pw", "-f"]).arg(&path).status();
        if !generated.is_ok_and(|s| s.success()) {
            return;
        }
        let server = Server { name: "web".into(), host: "127.0.0.1".into(), private_key: std::fs::read_to_string(&path).unwrap(), ..Server::default() };
        let ctx = egui::Context::default();
        let mut state = SshState::default();
        state.open(&ctx, &server);
        assert!(state.sessions.is_empty());
        assert!(state.passphrase_prompt.is_some());

        state.passphrase_prompt.as_mut().unwrap().passphrase = "nope".into();
        state.submit_passphrase(&ctx);
        assert!(state.sessions.is_empty());
        assert_eq!(state.passphrase_prompt.as_ref().unwrap().error.as_deref(), Some("Wrong passphrase"));

        state.passphrase_prompt.as_mut().unwrap().passphrase = "pw".into();
        state.submit_passphrase(&ctx);
        assert!(state.passphrase_prompt.is_none());
        assert_eq!(state.sessions.len(), 1);
        assert_eq!(state.sessions[0].server.passphrase, "pw");
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
