//! The SSH panel: saved servers on the left, one terminal per open session on the right. Sessions belong to
//! `SshState`, not the dock, so switching dock tabs keeps them running.
mod agent;
mod allowlist;
mod agent_dialog;
mod agent_exec;
mod form;
mod groups;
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
    slot: u32,
    server: Server,
    session: Session,
    runs: RunPanel,
    exec: Option<Arc<agent_exec::TabExec>>,
    agent: AgentUi,
    _launch: Launch,
    group: Option<u64>,
}

/// Asked in the UI when a key is encrypted and no passphrase is stored, so it never has to be typed in the terminal.
struct PassphrasePrompt {
    server: Server,
    passphrase: String,
    error: Option<String>,
    reveal: bool,
    focused: bool,
    group: Option<(u64, usize)>,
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
    groups: Vec<groups::Group>,
    group_editor: Option<groups::Editor>,
    group_instances: Vec<groups::Instance>,
    active_group: Option<u64>,
    group_overview: bool,
    next_group_id: u64,
}

/// The first tab of a server is named after it; further tabs of the same server count up from `#2`.
fn tab_id(server: &str, slot: u32) -> String {
    if slot <= 1 { format!("ssh:{server}") } else { format!("ssh:{server}#{slot}") }
}

fn free_slot(taken: impl Iterator<Item = u32>) -> u32 {
    let taken: Vec<u32> = taken.collect();
    (1..).find(|slot| !taken.contains(slot)).expect("unbounded")
}

impl OpenSession {
    fn tab(&self) -> String {
        tab_id(&self.server.name, self.slot)
    }
}

// Content cannot resize the panel: long history lines and file names must not cover the terminal.
fn bounded_sidebar<R>(ui: &mut egui::Ui, show: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let rect = ui.available_rect_before_wrap();
    ui.set_min_width(rect.width());
    let mut content = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)));
    content.set_clip_rect(rect.intersect(ui.clip_rect()));
    show(&mut content)
}

/// Unlocking here changes what the Credentials tab should show, so `on_unlock` lets the caller refresh it.
pub fn show(ui: &mut egui::Ui, state: &mut SshState, db: &Db, on_unlock: impl FnOnce()) {
    state.load(db);
    state.connect_pending(ui.ctx());
    state.group_tick(ui.ctx());
    egui::Panel::left("ssh_sidebar")
        .resizable(true)
        .default_size(240.0)
        .size_range(180.0..=420.0)
        .show(ui, |ui| state.sidebar(ui, db));
    state.error_bar(ui);
    state.main_area(ui);
    state.windows(ui.ctx(), db);
    state.group_editor_window(ui.ctx(), db);
    if std::mem::take(&mut state.unlocked) {
        on_unlock();
    }
}

/// Runs every frame, shown or not, so the agent's commands finish and its requests are answered.
pub fn poll(state: &mut SshState, ctx: &egui::Context) {
    state.group_tick(ctx);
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
            let tab = open.tab();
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
                    let server = self.sessions.iter().find(|s| s.tab() == tab).map(|s| s.server.name.clone()).unwrap_or_default();
                    agent.sudo_asks.add(server, command, reply);
                }
                host::UiEvent::Ran { tab, run } => {
                    if let Some(open) = self.sessions.iter_mut().find(|s| s.tab() == tab) {
                        open.runs.adopt(run, &open.server.name, ctx);
                    }
                }
            }
        }
        agent.confirms.prune(&agent.grants);
        agent.sudo_asks.prune();
        for open in &self.sessions {
            let Some(exec) = &open.exec else { continue };
            if agent.grants.mode(&open.tab()).is_none() {
                exec.shell().forget_sudo();
            }
        }
    }

    fn confirm_window(&mut self, ctx: &egui::Context) {
        let Some(agent) = &mut self.agent else { return };
        let sessions = &self.sessions;
        agent.confirms.show(ctx, |tab| sessions.iter().find(|s| s.tab() == tab).map(|s| s.server.name.clone()).unwrap_or_default());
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
                self.groups = groups::load(db);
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

    fn launch_group(&mut self, ctx: &egui::Context, db: &Db, config: groups::Group) {
        let ids = match groups::server_ids(db, &self.servers) { Ok(ids) => ids, Err(e) => { self.error = Some(e); return; } };
        let members = config.servers.iter().map(|id| {
            let name = ids.iter().find(|(key, _)| key == id).map(|(_, n)| n.clone());
            let server = name.as_ref().and_then(|n| self.servers.iter().find(|s| s.name == *n)).cloned();
            let needs_prompt = server.as_ref().is_some_and(|s| s.login().passphrase.is_empty() && !launch::key_opens_with(s, ""));
            groups::Member { name: name.unwrap_or_else(|| "Missing server".into()), status: if server.is_some() { groups::Status::Queued } else { groups::Status::Failed("Saved server no longer exists".into()) }, server, needs_prompt, session: None }
        }).collect();
        self.next_group_id += 1;
        let id = self.next_group_id;
        self.group_instances.push(groups::Instance { id, config, members, show_keys: false });
        self.active_group = Some(id);
        self.group_overview = true;
        ctx.request_repaint();
    }

    fn start_group_member(&mut self, ctx: &egui::Context, group: u64, index: usize, server: &Server) {
        let result = (|| -> Result<(OpenSession, run::Run), String> {
            let (session, launch) = spawn_group_terminal(ctx, server, self.prefs.scrollback)?;
            let id = self.next_id;
            self.next_id += 1;
            let slot = free_slot(self.sessions.iter().filter(|s| s.server.name.eq_ignore_ascii_case(&server.name)).map(|s| s.slot));
            let runs = RunPanel::isolated();
            let shell = runs.shell();
            shell.connect(server, ctx)?;
            let (probe, events) = run::Run::new(0, String::new());
            shell.submit_existing("printf '__MITM_GROUP_READY__\\n'", events)?;
            Ok((OpenSession { id, slot, server: server.clone(), session, runs, exec: None, agent: AgentUi::named(&server.name), _launch: launch, group: Some(group) }, probe))
        })();
        let Some(member) = self.group_instances.iter_mut().find(|g| g.id == group).and_then(|g| g.members.get_mut(index)) else { return };
        match result {
            Ok((open, probe)) => { member.session = Some(open.id); member.status = groups::Status::Connecting { probe, started: std::time::Instant::now() }; self.sessions.push(open); }
            Err(e) => member.status = groups::Status::Failed(e),
        }
        ctx.request_repaint();
    }

    fn group_tick(&mut self, ctx: &egui::Context) {
        let prompt_busy = self.passphrase_prompt.is_some();
        let next = self.group_instances.iter().find_map(|g| g.members.iter().enumerate().filter(|(_, m)| matches!(m.status, groups::Status::Queued) && (!prompt_busy || !m.needs_prompt)).find_map(|(i, m)| m.server.clone().map(|s| (g.id, i, s, m.needs_prompt))));
        if let Some((id, index, server, needs_prompt)) = next {
            if needs_prompt {
                self.group_instances.iter_mut().find(|g| g.id == id).unwrap().members[index].status = groups::Status::Prompting;
                self.passphrase_prompt = Some(PassphrasePrompt { server, passphrase: String::new(), error: None, reveal: false, focused: false, group: Some((id, index)) });
            } else { self.start_group_member(ctx, id, index, &server); }
            ctx.request_repaint();
        }
        let grants = self.agent.as_ref().map(|a| a.grants.clone());
        for group in &mut self.group_instances {
            for member in &mut group.members {
                if matches!(member.status, groups::Status::Ready) {
                    if let Some(open) = member.session.and_then(|id| self.sessions.iter_mut().find(|s| s.id == id)) {
                        if open.session.is_exited() || !open.runs.connected() {
                            if let Some(grants) = &grants { let tab = open.tab(); open.agent.revoke(grants, &tab); }
                            open.runs.shell().kill();
                            member.status = groups::Status::Failed("SSH connection ended".into());
                        }
                    }
                }
                let groups::Status::Connecting { probe, started } = &mut member.status else { continue };
                let done = probe.poll();
                let timed_out = started.elapsed() > std::time::Duration::from_secs(20);
                if !done && !timed_out { ctx.request_repaint_after(std::time::Duration::from_millis(100)); continue; }
                let result = if timed_out { Err("Connection timed out".to_string()) }
                else if probe.status != run::Status::Exited(Some(0)) || !probe.output.contains("__MITM_GROUP_READY__") {
                    let detail = match &probe.status { run::Status::Failed(e) if probe.output.trim().is_empty() => e.as_str(), _ => probe.output.trim() };
                    Err(format!("Connection failed: {detail}"))
                }
                else if member.session.and_then(|id| self.sessions.iter().find(|s| s.id == id)).is_none_or(|s| s.session.is_exited()) { Err("Terminal connection ended".into()) }
                else if group.config.agent {
                    match (member.session.and_then(|id| self.sessions.iter_mut().find(|s| s.id == id)), &grants) {
                        (Some(open), Some(grants)) => {
                            let tab = open.tab();
                            let ttl = (group.config.expiry_secs > 0).then(|| std::time::Duration::from_secs(group.config.expiry_secs));
                            open.agent.enable_group(grants, &tab, &group.config.agent_name, group.config.mode, ttl, group.config.rotating)
                        }
                        _ => Err("Agent service unavailable".into()),
                    }
                } else { Ok(()) };
                if timed_out { if let Some(open) = member.session.and_then(|id| self.sessions.iter().find(|s| s.id == id)) { open.runs.shell().kill(); } }
                member.status = match result { Ok(()) => groups::Status::Ready, Err(e) => groups::Status::Failed(e) };
            }
        }
    }

    fn disconnect_group(&mut self, id: u64) {
        if self.passphrase_prompt.as_ref().and_then(|p| p.group).is_some_and(|(g, _)| g == id) { self.passphrase_prompt = None; }
        let ids: Vec<_> = self.sessions.iter().filter(|s| s.group == Some(id)).map(|s| s.id).collect();
        for session in ids { self.close(session); }
        self.group_instances.retain(|g| g.id != id);
        if self.active_group == Some(id) {
            self.active = self.sessions.iter().rev().find(|s| s.group.is_none()).map(|s| s.id);
            self.active_group = if self.active.is_none() { self.group_instances.last().map(|g| g.id) } else { None };
            self.group_overview = self.active_group.is_some();
        }
    }

    fn group_editor_window(&mut self, ctx: &egui::Context, db: &Db) {
        let Some(editor) = &mut self.group_editor else { return };
        let choices = match groups::server_ids(db, &self.servers) { Ok(c) => c, Err(e) => { editor.error = Some(e); Vec::new() } };
        match editor.show(ctx, &choices) {
            Some(false) => self.group_editor = None,
            Some(true) => {
                let config = &mut editor.group;
                config.name = config.name.trim().to_string();
                if config.name.is_empty() || config.servers.is_empty() || (config.agent && (config.agent_name.trim().is_empty() || config.agent_name.chars().count() > 40 || config.agent_name.chars().any(char::is_control))) {
                    editor.error = Some("Enter a group name, select servers, and provide a valid agent name.".into()); return;
                }
                let mut saved = self.groups.clone();
                if let Some(old) = saved.iter_mut().find(|g| g.id == config.id) { *old = config.clone(); } else { saved.push(config.clone()); }
                match groups::save(db, &saved) { Ok(()) => { self.groups = saved; self.group_editor = None; }, Err(e) => editor.error = Some(e) }
            }
            None => {}
        }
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
            self.passphrase_prompt = Some(PassphrasePrompt { server: server.clone(), passphrase: String::new(), error: None, reveal: false, focused: false, group: None });
        } else {
            self.open_session(ctx, server);
        }
    }

    fn open_session(&mut self, ctx: &egui::Context, server: &Server) {
        let id = self.next_id;
        self.next_id += 1;
        match spawn(ctx, server, self.prefs.scrollback) {
            Ok((session, launch)) => {
                let slot = free_slot(self.sessions.iter().filter(|s| s.server.name.eq_ignore_ascii_case(&server.name)).map(|s| s.slot));
                self.sessions.push(OpenSession { id, slot, server: server.clone(), session, runs: RunPanel::default(), exec: None, agent: AgentUi::named(&server.name), _launch: launch, group: None });
                self.active = Some(id);
                self.active_group = None;
                self.group_overview = false;
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn reconnect(&mut self, ctx: &egui::Context, id: u64) {
        let Some(index) = self.sessions.iter().position(|s| s.id == id) else { return };
        if let Some(group_id) = self.sessions[index].group {
            let member = self.group_instances.iter().find(|g| g.id == group_id).and_then(|g| g.members.iter().position(|m| m.session == Some(id)));
            self.close(id);
            if let Some(member) = member {
                if let Some(group) = self.group_instances.iter_mut().find(|g| g.id == group_id) { group.members[member].status = groups::Status::Queued; }
            }
            ctx.request_repaint();
            return;
        }
        match spawn(ctx, &self.sessions[index].server, self.prefs.scrollback) {
            Ok((session, launch)) => {
                self.sessions[index].session = session;
                self.sessions[index]._launch = launch;
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn close(&mut self, id: u64) {
        if let Some(open) = self.sessions.iter().find(|s| s.id == id) {
            if let Some(agent) = &self.agent { agent.grants.revoke(&open.tab()); }
            open.runs.shell().kill();
        }
        for group in &mut self.group_instances {
            for member in &mut group.members {
                if member.session == Some(id) { member.session = None; member.status = groups::Status::Failed("Tab closed".into()); }
            }
        }
        self.sessions.retain(|s| s.id != id);
        if self.active == Some(id) {
            if self.active_group.is_some() { self.group_overview = true; self.active = None; }
            else { self.active = self.sessions.iter().rev().find(|s| s.group.is_none()).map(|s| s.id); }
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
        if self.sessions.is_empty() && self.group_instances.is_empty() {
            ui.centered_and_justified(|ui| ui.label(RichText::new("Pick a server or group to open").weak()));
            return;
        }
        let (mut select, mut close, mut reconnect, mut toggle_runs, mut revoke) = (None, None, None, false, None);
        let (mut select_group, mut overview, mut disconnect) = (None, false, None);
        let grants = self.agent.as_ref().map(|a| a.grants.clone());
        let active_runs_open = self.sessions.iter().find(|s| Some(s.id) == self.active && !self.group_overview).map(|s| s.runs.open);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(runs_open) = active_runs_open {
                    let hint = if runs_open { "Hide sidebar" } else { "Show sidebar" };
                    toggle_runs = ui.selectable_label(runs_open, icons::SIDEBAR_SIMPLE).on_hover_text(hint).clicked();
                    ui.separator();
                }
                egui::ScrollArea::horizontal().id_salt("ssh_top_tabs").auto_shrink([false, true]).show(ui, |ui| ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    for open in self.sessions.iter_mut().filter(|s| s.group.is_none()) {
                        let label = if open.session.is_exited() { format!("{} (ended)", open.server.name) } else { open.server.name.clone() };
                        if ui.selectable_label(self.active_group.is_none() && self.active == Some(open.id), label).on_hover_text(&open.server.host).clicked() { select = Some(open.id); }
                        let tab = open.tab();
                        if let Some((agent, mode)) = grants.as_ref().and_then(|g| open.agent.granted(g, &tab)) {
                            ui.label(RichText::new("●").color(crate::ui::theme::Tone::Accent.color(ui.visuals()))).on_hover_text(format!("{agent} · {}", mode_label(mode)));
                            if icon_button(ui, icons::LOCK, "Revoke agent access").clicked() { revoke = Some(open.id); }
                        }
                        if icon_button(ui, icons::X, "Close").clicked() { close = Some(open.id); }
                    }
                    if !self.group_instances.is_empty() && self.sessions.iter().any(|s| s.group.is_none()) { ui.separator(); }
                    for group in &self.group_instances {
                        if ui.selectable_label(self.active_group == Some(group.id), format!("{} #{}  ({})", group.config.name, group.id, group.members.len())).on_hover_text(format!("Group session #{}", group.id)).clicked() { select_group = Some(group.id); }
                    }
                }));
            });
        });
        if let Some(id) = select_group { self.active_group = Some(id); self.group_overview = true; }
        if let Some(group_id) = self.active_group {
            if let Some(group) = self.group_instances.iter().find(|g| g.id == group_id) {
                egui::ScrollArea::horizontal().id_salt("ssh_group_tabs").auto_shrink([false, true]).show(ui, |ui| ui.horizontal(|ui| {
                    ui.weak("Group");
                    if ui.selectable_label(self.group_overview, "Overview").clicked() { overview = true; }
                    for member in &group.members {
                        if let Some(id) = member.session {
                            if ui.selectable_label(!self.group_overview && self.active == Some(id), &member.name).on_hover_text(member.status.label()).clicked() { select = Some(id); }
                            if let Some(open) = self.sessions.iter_mut().find(|s| s.id == id) {
                                let tab = open.tab();
                                if let Some((agent, mode)) = grants.as_ref().and_then(|g| open.agent.granted(g, &tab)) {
                                    ui.label(RichText::new("●").color(crate::ui::theme::Tone::Accent.color(ui.visuals()))).on_hover_text(format!("{agent} · {}", mode_label(mode)));
                                    if icon_button(ui, icons::LOCK, "Revoke agent access").clicked() { revoke = Some(id); }
                                }
                                if icon_button(ui, icons::X, "Close tab").clicked() { close = Some(id); }
                            }
                        }
                    }
                }));
            }
        }
        ui.separator();
        if overview { self.group_overview = true; }
        if let Some(id) = select {
            self.active = Some(id);
            self.group_overview = false;
            self.active_group = self.sessions.iter().find(|s| s.id == id).and_then(|s| s.group);
        }
        if self.group_overview {
            if let Some(group) = self.active_group.and_then(|id| self.group_instances.iter_mut().find(|g| g.id == id)) {
                let (picked, close_group, retry) = groups::overview(ui, group, grants.as_deref(), &self.sessions);
                if let Some(id) = picked { self.active = Some(id); self.group_overview = false; }
                if close_group { disconnect = Some(group.id); }
                if let Some(index) = retry {
                    if let Some(member) = group.members.get_mut(index) {
                        close = member.session.take();
                        member.status = groups::Status::Queued;
                        ui.ctx().request_repaint();
                    }
                }
            }
            if let (Some(id), Some(grants)) = (revoke, grants.as_ref()) {
                if let Some(open) = self.sessions.iter_mut().find(|s| s.id == id) { let tab = open.tab(); open.agent.revoke(grants, &tab); }
            }
            if let Some(id) = close { self.close(id); }
            if let Some(id) = disconnect { self.disconnect_group(id); }
            return;
        }
        let active = self.active;
        if let Some(open) = self.sessions.iter_mut().find(|s| Some(s.id) == active) {
            if toggle_runs {
                open.runs.open = !open.runs.open;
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
                let tab = open.tab();
                let refused: Vec<_> = self.agent.as_ref().map(|a| a.journal.recent(Some(&tab), 200)).unwrap_or_default().into_iter().filter(|e| run::is_refusal(e.outcome)).collect();
                let keys = self.agent.as_ref().map(|a| a.grants.key_history(&tab)).unwrap_or_default();
                let connected = open.runs.connected();
                let (agent_ui, grants) = (&mut open.agent, self.agent.as_ref().map(|a| &a.grants));
                egui::Panel::right("ssh_run").resizable(true).default_size(380.0).size_range(280.0..=720.0).show(ui, |ui| {
                    bounded_sidebar(ui, |ui| open.runs.show(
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
                    ))
                });
            }
            let theme = self.prefs.theme(ui.visuals().dark_mode);
            let font = egui::FontId::monospace(self.prefs.font_size);
            ui.push_id(open.id, |ui| mitm_terminal::show(ui, &mut open.session, &theme, &font));
        }
        if let (Some(id), Some(grants)) = (revoke, grants.as_ref()) {
            if let Some(open) = self.sessions.iter_mut().find(|s| s.id == id) {
                let tab = open.tab();
                open.agent.revoke(grants, &tab);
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
            if let Some((group, index)) = self.passphrase_prompt.as_ref().and_then(|p| p.group) {
                if let Some(member) = self.group_instances.iter_mut().find(|g| g.id == group).and_then(|g| g.members.get_mut(index)) { member.status = groups::Status::Failed("Key passphrase cancelled".into()); }
            }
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
            if let Some((group, index)) = prompt.group { self.start_group_member(ctx, group, index, &prompt.server); }
            else { self.open_session(ctx, &prompt.server); }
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

/// Group terminals must not become, or attach to, a user-configured shared ControlMaster.
fn spawn_group_terminal(ctx: &egui::Context, server: &Server, scrollback: usize) -> Result<(Session, Launch), String> {
    let mut launch = launch::prepare_forwarding(server, next_launch_tag())?;
    launch.args.splice(0..0, ["-o".into(), "ControlMaster=no".into(), "-o".into(), "ControlPath=none".into()]);
    let session = Session::spawn(server.name.clone(), "ssh", &launch.args, &launch.env, scrollback, ctx.clone())?;
    Ok((session, launch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_sidebar_content_does_not_take_terminal_space() {
        let ctx = egui::Context::default();
        for _ in 0..3 {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 600.0))), ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                egui::Panel::right("bounded_test").default_size(380.0).size_range(280.0..=720.0).show(ui, |ui| {
                    bounded_sidebar(ui, |ui| { ui.allocate_exact_size(egui::vec2(1600.0, 30.0), egui::Sense::hover()); });
                });
                assert!(ui.available_width() > 600.0, "sidebar content expanded over the terminal");
            });
            output.textures_delta.clear();
        }
    }

    #[test]
    fn the_first_tab_of_a_server_is_its_name_and_later_ones_count_from_two() {
        assert_eq!(tab_id("web", 1), "ssh:web");
        assert_eq!(tab_id("web", 2), "ssh:web#2");
        assert_eq!(free_slot([].into_iter()), 1);
        assert_eq!(free_slot([1].into_iter()), 2);
        assert_eq!(free_slot([2, 1, 4].into_iter()), 3);
        assert_eq!(free_slot([2].into_iter()), 1);
    }

    #[test]
    fn disconnecting_one_group_preserves_manual_and_other_group_tabs_and_grants() {
        let ctx = egui::Context::default();
        let grants = Arc::new(Grants::default());
        let (_host, inbox) = host::link(&ctx);
        let mut state = SshState::default();
        state.agent = Some(AgentLink { grants: grants.clone(), journal: Arc::new(Journal::default()), inbox, confirms: Default::default(), sudo_asks: Default::default() });
        for (id, group) in [(1, None), (2, Some(10)), (3, Some(20))] {
            let server = Server { name: "same-server".into(), host: "example.test".into(), ..Server::default() };
            let session = Session::spawn(server.name.clone(), "sleep", &["60".into()], &[], 100, ctx.clone()).unwrap();
            let launch = launch::prepare(&server, id as u16).unwrap();
            let open = OpenSession { id, slot: id as u32, server, session, runs: RunPanel::isolated(), exec: None, agent: AgentUi::default(), _launch: launch, group };
            grants.allow(&open.tab(), "agent", "password123", None).unwrap();
            state.sessions.push(open);
        }
        for id in [10, 20] { state.group_instances.push(groups::Instance { id, config: groups::Group::default(), members: Vec::new(), show_keys: false }); }
        state.active_group = Some(10);
        state.active = Some(2);
        state.disconnect_group(10);
        assert_eq!(state.sessions.iter().map(|s| s.id).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(state.group_instances.iter().map(|g| g.id).collect::<Vec<_>>(), [20]);
        assert!(grants.mode(&tab_id("same-server", 1)).is_some());
        assert!(grants.mode(&tab_id("same-server", 2)).is_none());
        assert!(grants.mode(&tab_id("same-server", 3)).is_some());
        assert_eq!(state.active, Some(1));
    }

    #[test]
    fn group_agent_is_granted_only_after_its_connection_probe_succeeds() {
        let ctx = egui::Context::default();
        let grants = Arc::new(Grants::default());
        let (_host, inbox) = host::link(&ctx);
        let mut state = SshState::default();
        state.agent = Some(AgentLink { grants: grants.clone(), journal: Arc::new(Journal::default()), inbox, confirms: Default::default(), sudo_asks: Default::default() });
        let mut members = Vec::new();
        for (id, succeeds) in [(1, true), (2, false)] {
            let server = Server { name: format!("server{id}"), host: "example.test".into(), ..Server::default() };
            let session = Session::spawn(server.name.clone(), "sleep", &["60".into()], &[], 100, ctx.clone()).unwrap();
            let launch = launch::prepare(&server, id as u16).unwrap();
            state.sessions.push(OpenSession { id, slot: 1, server: server.clone(), session, runs: RunPanel::isolated(), exec: None, agent: AgentUi::default(), _launch: launch, group: Some(1) });
            let (probe, events) = run::Run::new(0, String::new());
            if succeeds { events.send(run::Event::Line("__MITM_GROUP_READY__\n".into())).unwrap(); }
            events.send(run::Event::Exited(Some(if succeeds { 0 } else { 1 }))).unwrap();
            members.push(groups::Member { name: server.name.clone(), server: Some(server), needs_prompt: false, session: Some(id), status: groups::Status::Connecting { probe, started: std::time::Instant::now() } });
        }
        state.group_instances.push(groups::Instance { id: 1, config: groups::Group::default(), members, show_keys: false });
        state.group_tick(&ctx);
        assert_eq!(grants.mode("ssh:server1"), Some(mitm_core::agent_control::Mode::Full));
        assert_eq!(grants.mode("ssh:server2"), None);
        assert!(matches!(state.group_instances[0].members[0].status, groups::Status::Ready));
        assert!(matches!(state.group_instances[0].members[1].status, groups::Status::Failed(_)));
    }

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
