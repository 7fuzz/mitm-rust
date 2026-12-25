//! Run block: a pasted set of shell commands runs in one long-lived remote shell per session and comes back as a single
//! result, so a multi-command paste (heredocs included) can be handed on in one copy. Functions, variables and the
//! working directory carry over from one run to the next.
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use base64::Engine;
use chrono::{DateTime, Datelike, Local};
use mitm_core::agent_control::{JournalEntry, KeyEvent, Outcome};
use egui::{Key, Modifiers};

use zeroize::Zeroize;

use super::agent_exec::{asks_for_sudo_password, sudo_setup};
use super::keyfile::create_private_dir;
use super::launch::{self, Launch};

use super::store::Server;
use super::live_tunnels::LiveTunnels;
use super::transfer::Target;
use super::transfer_log::TransferLog;
use super::transfer_form::TransferForm;
use crate::ui::icons;
use crate::ui::theme::Tone;
use crate::widgets::button::icon_button;

const OUTPUT_CAP: usize = 8 << 20;
const HISTORY: usize = 20;
const SHOWN_LINES: usize = 500;
const INPUT_MAX_HEIGHT: f32 = 120.0;
const CONNECTION_KEPT_SECS: u32 = 120;
const TOOLTIP_CHARS: usize = 2000;

/// Askpass helpers are named by tag, so runs keep clear of the session tags and the passphrase probes.
static RUN_TAG: AtomicU16 = AtomicU16::new(50_000);

/// What the remote end runs: whichever shell exists, reading its commands from stdin.
pub(super) const SUDO_FORGET: &str = "if [ -n \"$__mitm_sudo_dir\" ]; then rm -rf \"$__mitm_sudo_dir\"; PATH=\":$PATH:\"; PATH=${PATH//:\"$__mitm_sudo_dir\":/:}; PATH=${PATH#:}; PATH=${PATH%:}; fi; unset -f sudo; unset __mitm_sudo_pw __mitm_sudo_dir SUDO_ASKPASS";

const REMOTE_SHELL: &str = "exec \"$(command -v bash || command -v sh)\"";

pub(super) enum Event {
    Line(String),
    Exited(Option<i32>),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Status {
    Running,
    Exited(Option<i32>),
    Failed(String),
}

pub(super) struct Run {
    pub(super) serial: u64,
    pub(super) block: String,
    pub(super) output: String,
    pub(super) truncated: bool,
    pub(super) status: Status,
    path: Option<PathBuf>,
    pub(super) agent: Option<String>,
    pub(super) at_ms: i64,
    ended_ms: Option<i64>,
    events: mpsc::Receiver<Event>,
}

impl Run {
    pub(super) fn new(serial: u64, block: String) -> (Self, mpsc::Sender<Event>) {
        let (tx, events) = mpsc::channel();
        let run = Self {
            serial,
            block,
            output: String::new(),
            truncated: false,
            status: Status::Running,
            path: None,
            agent: None,
            at_ms: chrono::Utc::now().timestamp_millis(),
            ended_ms: None,
            events,
        };
        (run, tx)
    }

    /// Returns true on the poll that sees the run end.
    pub(super) fn poll(&mut self) -> bool {
        let mut finished = false;
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Line(line) => self.push(&line),
                Event::Exited(code) => {
                    self.status = Status::Exited(code);
                    finished = true;
                }
                Event::Failed(error) => {
                    self.status = Status::Failed(error);
                    finished = true;
                }
            }
        }
        if finished {
            self.ended_ms = Some(chrono::Utc::now().timestamp_millis());
        }
        finished
    }

    pub(super) fn push(&mut self, line: &str) {
        if self.output.len() + line.len() <= OUTPUT_CAP {
            self.output.push_str(line);
        } else if !std::mem::replace(&mut self.truncated, true) {
            self.output.push_str("\n[output truncated]\n");
        }
    }

    fn finish(&mut self, server: &str, auto_copy: bool, ctx: &egui::Context) {
        self.path = write_output(server, self.serial, &self.output).ok();
        if auto_copy {
            ctx.copy_text(self.output.clone());
        }
    }

    pub(super) fn running(&self) -> bool {
        self.status == Status::Running
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Where the shell's output goes: to whichever run is in flight, with a marker line telling where it ends.
struct Shared {
    /// One sender per submitted block, oldest first: the shell runs them in order, so output belongs to the front one.
    current: Mutex<std::collections::VecDeque<mpsc::Sender<Event>>>,
    marker: String,
    alive: AtomicBool,
    killed: AtomicBool,
}

impl Shared {
    fn send(&self, event: Event) {
        if let Some(tx) = self.current.lock().unwrap().front() {
            let _ = tx.send(event);
        }
    }

    fn finish(&self, event: Event) {
        if let Some(tx) = self.current.lock().unwrap().pop_front() {
            let _ = tx.send(event);
        }
    }

    fn line(&self, line: String) {
        match line.find(&self.marker) {
            Some(at) => {
                if at > 0 {
                    self.send(Event::Line(line[..at].to_string()));
                }
                self.finish(Event::Exited(line[at + self.marker.len()..].trim().parse().ok()));
            }
            None => self.send(Event::Line(line)),
        }
    }

    fn ended(&self) {
        self.alive.store(false, Ordering::Relaxed);
        let killed = self.killed.load(Ordering::Relaxed);
        let waiting: Vec<_> = self.current.lock().unwrap().drain(..).collect();
        for tx in waiting {
            let _ = tx.send(if killed { Event::Exited(None) } else { Event::Failed("Shell ended".into()) });
        }
    }
}

pub(super) struct RunShell {
    child: Child,
    stdin: ChildStdin,
    shared: Arc<Shared>,
    /// Whether this shell holds a sudo password; it lives only as long as the shell does.
    pub(super) has_sudo: bool,
    target: Option<Target>,
    owned_control: bool,
    _keep: Box<dyn Send>,
}

impl RunShell {
    pub(super) fn spawn(mut command: Command, keep: impl Send + 'static, ctx: &egui::Context) -> Result<Self, String> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|e| e.to_string())?;
        let shared = Arc::new(Shared {
            current: Mutex::default(),
            marker: format!("__MITM_END_{}__", uuid::Uuid::new_v4().simple()),
            alive: AtomicBool::new(true),
            killed: AtomicBool::new(false),
        });
        let mut stdin = child.stdin.take().expect("stdin piped");
        pump(child.stdout.take().expect("stdout piped"), &shared, ctx, true);
        pump(child.stderr.take().expect("stderr piped"), &shared, ctx, false);
        stdin.write_all(b"exec 2>&1\nexport PAGER=cat SYSTEMD_PAGER=cat GIT_PAGER=cat\n").map_err(|e| e.to_string())?;
        Ok(Self { child, stdin, shared, has_sudo: false, target: None, owned_control: false, _keep: Box::new(keep) })
    }

    fn connected_to(mut self, target: Target, owned_control: bool) -> Self {
        self.target = Some(target);
        self.owned_control = owned_control;
        self
    }

    pub(super) fn alive(&self) -> bool {
        self.shared.alive.load(Ordering::Relaxed)
    }

    /// The block travels as one base64 line evaluated with stdin closed, so a command that reads stdin cannot swallow
    /// what follows, and definitions made by the block stay in the shell.
    pub(super) fn submit(&mut self, block: &str, events: mpsc::Sender<Event>) -> Result<(), String> {
        self.shared.current.lock().unwrap().push_back(events);
        let script = base64::engine::general_purpose::STANDARD.encode(block);
        let line = format!("eval \"$(printf %s {script} | base64 -d)\" </dev/null; printf '{}%s\\n' $?\n", self.shared.marker);
        let sent = self.stdin.write_all(line.as_bytes()).and_then(|()| self.stdin.flush());
        sent.map_err(|e| {
            self.shared.current.lock().unwrap().pop_back();
            format!("Shell is gone: {e}")
        })
    }
}

impl Drop for RunShell {
    fn drop(&mut self) {
        self.shared.killed.store(true, Ordering::Relaxed);
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Group sockets are private to this tab, so also stop a persisted master after its shell exits.
        if self.owned_control {
            if let Some(target) = &self.target {
                let _ = Command::new("ssh").args(target.exit_args()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
            }
        }
        // A grandchild can keep the output pipe open after the shell is gone, so the run is ended here.
        self.shared.ended();
    }
}

/// The run shell, held by the panel and by the agent's worker so either can use it without the other being awake.
#[derive(Clone, Default)]
pub struct SharedShell(Arc<Mutex<Option<RunShell>>>, TransferLog, Option<PathBuf>);

impl SharedShell {
    #[cfg(test)]
    pub(super) fn with(shell: RunShell) -> Self {
        Self(Arc::new(Mutex::new(Some(shell))), TransferLog::default(), None)
    }

    pub(super) fn transfers(&self) -> &TransferLog {
        &self.1
    }

    pub(super) fn submit(&self, server: &Server, ctx: &egui::Context, block: &str, events: mpsc::Sender<Event>) -> Result<(), String> {
        let mut slot = self.0.lock().unwrap();
        if !slot.as_ref().is_some_and(RunShell::alive) {
            let dir = self.2.clone().unwrap_or_else(runtime_dir);
            let (command, launch) = command_for_at(server, &dir)?;
            *slot = Some(RunShell::spawn(command, launch, ctx)?.connected_to(Target::of(server, &dir), self.2.is_some()));
        }
        slot.as_mut().expect("shell started").submit(block, events)
    }

    /// For callers that must not open a connection themselves: it fails when the shell is not already running.
    pub(super) fn submit_existing(&self, block: &str, events: mpsc::Sender<Event>) -> Result<(), String> {
        let mut slot = self.0.lock().unwrap();
        match slot.as_mut().filter(|s| s.alive()) {
            Some(shell) => shell.submit(block, events),
            None => Err(NOT_CONNECTED.into()),
        }
    }

    /// Opens the connection without running anything; only the user's own action calls this.
    pub(super) fn connect(&self, server: &Server, ctx: &egui::Context) -> Result<(), String> {
        let mut slot = self.0.lock().unwrap();
        if !slot.as_ref().is_some_and(RunShell::alive) {
            let dir = self.2.clone().unwrap_or_else(runtime_dir);
            let (command, launch) = command_for_at(server, &dir)?;
            *slot = Some(RunShell::spawn(command, launch, ctx)?.connected_to(Target::of(server, &dir), self.2.is_some()));
        }
        Ok(())
    }

    /// Where the open connection goes, for copies that ride on it; none while it is closed.
    pub(super) fn target(&self) -> Option<Target> {
        self.0.lock().unwrap().as_ref().filter(|s| s.alive()).and_then(|s| s.target.clone())
    }

    pub(super) fn connected(&self) -> bool {
        self.0.lock().unwrap().as_ref().is_some_and(RunShell::alive)
    }

    pub fn exists(&self) -> bool {
        self.0.lock().unwrap().is_some()
    }

    /// Ends the shell and whatever runs in it; their runs end as stopped.
    pub fn kill(&self) {
        let shell = self.0.lock().unwrap().take();
        drop(shell);
    }

    pub(super) fn has_sudo(&self) -> bool {
        self.0.lock().unwrap().as_ref().is_some_and(|s| s.has_sudo && s.alive())
    }

    pub(super) fn mark_sudo(&self) {
        if let Some(shell) = self.0.lock().unwrap().as_mut() {
            shell.has_sudo = true;
        }
    }

    /// Queued behind whatever runs now, so the password stays until that has finished.
    pub(super) fn forget_sudo(&self) {
        if let Some(shell) = self.0.lock().unwrap().as_mut().filter(|s| s.has_sudo) {
            let (events, _unused) = mpsc::channel();
            let _ = shell.submit(SUDO_FORGET, events);
            shell.has_sudo = false;
        }
    }
}

fn pump(pipe: impl Read + Send + 'static, shared: &Arc<Shared>, ctx: &egui::Context, is_stdout: bool) {
    let (shared, ctx) = (shared.clone(), ctx.clone());
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(pipe);
        let mut line = Vec::new();
        while matches!(reader.read_until(b'\n', &mut line), Ok(n) if n > 0) {
            shared.line(String::from_utf8_lossy(&line).into_owned());
            ctx.request_repaint();
            line.clear();
        }
        if is_stdout {
            shared.ended();
            ctx.request_repaint();
        }
    });
}

pub(super) fn runtime_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) => PathBuf::from(dir).join("mitm-ssh"),
        None => std::env::temp_dir().join(format!("mitm-ssh-{}", std::process::id())),
    }
}

pub(super) fn private_dir(dir: &Path) -> Result<(), String> {
    match create_private_dir(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(format!("Creating {}: {e}", dir.display())),
        _ => Ok(()),
    }
}

/// Later runs reuse the first run's connection, so authentication happens once; without a stored passphrase ssh must
/// never wait for input it cannot get.
fn connection_options(control_dir: &Path, interactive_auth: bool) -> Vec<String> {
    let mut options = vec![
        "-T".to_string(),
        "-o".into(),
        "ControlMaster=auto".into(),
        "-o".into(),
        format!("ControlPath={}/%C", control_dir.display()),
        "-o".into(),
        format!("ControlPersist={CONNECTION_KEPT_SECS}"),
    ];
    if !interactive_auth {
        options.extend(["-o".into(), "BatchMode=yes".into()]);
    }
    options
}

/// What the agent is told when it asks to run before the user has opened the connection.
pub(super) const NOT_CONNECTED: &str = "The run connection is not open. The user opens it with Connect in the Run panel; an agent never opens connections.";

#[cfg(test)]
pub(super) fn command_for(server: &Server) -> Result<(Command, Launch), String> {
    command_for_at(server, &runtime_dir())
}

fn command_for_at(server: &Server, dir: &Path) -> Result<(Command, Launch), String> {
    let base = runtime_dir();
    if let Some(parent) = base.parent().filter(|_| std::env::var_os("XDG_RUNTIME_DIR").is_none()) {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    if dir != base { private_dir(&base)?; }
    private_dir(dir)?;
    let tag = RUN_TAG.fetch_add(1, Ordering::Relaxed);
    let launch = if server.forward_runs { launch::prepare_forwarding(server, tag)? } else { launch::prepare(server, tag)? };
    let mut args = connection_options(dir, !launch.env.is_empty());
    args.extend(launch.args.iter().cloned());
    args.push(REMOTE_SHELL.to_string());
    let mut command = Command::new("ssh");
    command.args(args).envs(launch.env.iter().cloned());
    Ok((command, launch))
}

fn write_output(server: &str, serial: u64, output: &str) -> Result<PathBuf, String> {
    use std::io::Write;
    let dir = runtime_dir().join("runs");
    private_dir(dir.parent().expect("runs dir has a parent"))?;
    private_dir(&dir)?;
    let name: String = server.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let path = dir.join(format!("{}-{name}-{serial}.txt", chrono::Local::now().format("%Y%m%d-%H%M%S")));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(&path)
        .and_then(|mut file| file.write_all(output.as_bytes()))
        .map_err(|e| e.to_string())?;
    Ok(path)
}

fn tail(text: &str, lines: usize) -> (&str, usize) {
    let total = text.lines().count();
    if total <= lines {
        return (text, total);
    }
    let start = text.match_indices('\n').nth(total - lines - 1).map_or(0, |(i, _)| i + 1);
    (&text[start..], total)
}

#[derive(Default, Clone, Copy, PartialEq)]
enum View {
    #[default]
    You,
    Agent,
    Access,
    Tunnels,
    Settings,
    Transfers,
    Files,
}

#[derive(Default)]
pub struct RunPanel {
    pub open: bool,
    view: View,
    input: String,
    runs: Vec<Run>,
    shell: SharedShell,
    next_serial: u64,
    error: Option<String>,
    /// Runs whose result has been opened at least once; the rest carry a mark.
    seen: std::collections::HashSet<u64>,
    sudo_ask: Option<SudoPrompt>,
    sudo_to_save: Option<String>,
    copy_form: TransferForm,
    files: super::files::Files,
    live: LiveTunnels,
    tab_sudo: zeroize::Zeroizing<String>,
    sudo_draft: zeroize::Zeroizing<String>,
    sudo_reveal: bool,
}

struct SudoPrompt {
    block: String,
    password: String,
    reveal: bool,
    focused: bool,
}

impl Drop for SudoPrompt {
    fn drop(&mut self) {
        self.password.zeroize();
    }
}

pub(super) fn mentions_sudo(block: &str) -> bool {
    block.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-')).any(|word| word == "sudo")
}

impl RunPanel {
    /// Group tabs use their own control socket, so closing one cannot end another tab's connection.
    pub(super) fn isolated() -> Self {
        let tag = uuid::Uuid::new_v4().simple().to_string();
        Self { shell: SharedShell(Arc::default(), TransferLog::default(), Some(runtime_dir().join(&tag[..12]))), ..Self::default() }
    }

    /// The password this tab uses: its own when one is set in Settings, else the one saved with the server.
    pub fn sudo_for<'a>(&'a self, server: &'a Server) -> &'a str {
        if self.tab_sudo.is_empty() { &server.sudo_password } else { &self.tab_sudo }
    }

    fn sudo_source(&self, server: &Server) -> &'static str {
        match (self.tab_sudo.is_empty(), server.sudo_password.is_empty()) {
            (false, _) => "this tab",
            (true, false) => "server default",
            (true, true) => "none",
        }
    }

    fn sudo_settings(&mut self, ui: &mut egui::Ui, server: &Server) {
        let source = self.sudo_source(server);
        ui.horizontal(|ui| {
            ui.label("Sudo password");
            ui.weak(source);
        });
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut *self.sudo_draft).password(!self.sudo_reveal).hint_text("For this tab only").desired_width(200.0));
            if ui.small_button(if self.sudo_reveal { "Hide" } else { "Show" }).clicked() {
                self.sudo_reveal = !self.sudo_reveal;
            }
            if ui.add_enabled(!self.sudo_draft.is_empty(), egui::Button::new("Set")).clicked() {
                self.tab_sudo = zeroize::Zeroizing::new(std::mem::take(&mut *self.sudo_draft));
                self.shell.forget_sudo();
            }
            if !self.tab_sudo.is_empty() && ui.button("Use server default").clicked() {
                self.tab_sudo = Default::default();
                self.shell.forget_sudo();
            }
        });
        ui.separator();
    }

    pub fn connected(&self) -> bool {
        self.shell.connected()
    }

    pub fn take_sudo_to_save(&mut self) -> Option<String> {
        self.sudo_to_save.take()
    }

    pub fn show(&mut self, ui: &mut egui::Ui, server: &Server, refused: &[JournalEntry], keys: &[KeyEvent], access: impl FnOnce(&mut egui::Ui), settings: impl FnOnce(&mut egui::Ui)) {
        let busy = self.runs.iter().any(Run::running);
        let agent_unseen = self.runs.iter().filter(|r| r.agent.is_some() && !self.seen.contains(&r.serial)).count();
        ui.add_space(4.0);
        egui::ScrollArea::horizontal().id_salt("ssh_run_tabs").auto_shrink([false, true]).show(ui, |ui| ui.horizontal(|ui| {
            ui.selectable_value(&mut self.view, View::You, "You");
            ui.selectable_value(&mut self.view, View::Agent, if agent_unseen > 0 { format!("Agent ({agent_unseen} new)") } else { "Agent".into() });
            ui.selectable_value(&mut self.view, View::Access, "Access");
            ui.selectable_value(&mut self.view, View::Tunnels, if self.live.len() > 0 { format!("Tunnels ({})", self.live.len()) } else { "Tunnels".into() });
            let copying = self.shell.transfers().running();
            ui.selectable_value(&mut self.view, View::Transfers, if copying > 0 { format!("Transfers ({copying})") } else { "Transfers".into() });
            ui.selectable_value(&mut self.view, View::Files, "Files");
            ui.selectable_value(&mut self.view, View::Settings, "Settings");
            if !self.shell.connected() && ui.small_button("Connect").on_hover_text("Open the run connection; the AI agent can only run once it is open").clicked() {
                if let Err(e) = self.shell.connect(server, ui.ctx()) {
                    self.error = Some(e);
                }
            }
        }));
        if self.view == View::You {
            self.command_block(ui, server, busy);
        }
        self.sudo_window(ui.ctx(), server);
        self.copy_form.show(ui.ctx(), &self.shell);
        self.live.sync(&self.shell, &server.tunnels, ui.ctx());
        ui.separator();
        if self.view == View::Files {
            let password = zeroize::Zeroizing::new(self.sudo_for(server).to_string());
            self.files.show(ui, &self.shell, server, &password);
            return;
        }
        if self.view == View::Transfers {
            super::transfers_view::show(ui, self.shell.transfers());
            return;
        }
        if self.view == View::Settings {
            self.sudo_settings(ui, server);
            settings(ui);
            return;
        }
        if self.view == View::Tunnels {
            self.live.show(ui, &self.shell);
            return;
        }
        if self.view == View::Access {
            access(ui);
            return;
        }
        let agent_view = self.view == View::Agent;
        let mut reuse = None;
        let mut force = None;
        let unseen = self.runs.iter().filter(|r| r.agent.is_some() == agent_view && !self.seen.contains(&r.serial)).count();
        ui.horizontal(|ui| {
            if icon_button(ui, icons::CARET_DOWN, "Expand all").clicked() {
                force = Some(true);
            }
            if icon_button(ui, icons::CARET_UP, "Collapse all").clicked() {
                force = Some(false);
            }
            if unseen > 0 {
                ui.colored_label(Tone::Accent.color(ui.visuals()), format!("{unseen} new"));
            }
        });
        let now = chrono::Local::now();
        let shown_refusals = if agent_view { refused } else { &[] };
        let mut items: Vec<Item> = self.runs.iter().filter(|r| r.agent.is_some() == agent_view).map(Item::Run).chain(shown_refusals.iter().map(Item::Refused)).collect();
        items.sort_by_key(|item| std::cmp::Reverse(item.at_ms()));
        let mut opened = Vec::new();
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (index, item) in items.iter().enumerate() {
                match item {
                    Item::Run(run) => {
                        let key = run.agent.as_ref().and_then(|_| key_at(keys, run.at_ms));
                        let row = RunRow { new: !self.seen.contains(&run.serial), start_open: index == 0 && run.agent.is_none(), force, now, key };
                        let shown = run_view(ui, run, &row);
                        if shown.reuse {
                            reuse = Some(run.block.clone());
                        }
                        if shown.opened {
                            opened.push(run.serial);
                        }
                    }
                    Item::Refused(entry) => refused_view(ui, entry, now, key_at(keys, entry.at_ms).filter(|_| entry.outcome != Outcome::BadPassphrase)),
                }
            }
        });
        self.seen.extend(opened);
        if let Some(block) = reuse {
            self.input = block;
        }
    }

    fn command_block(&mut self, ui: &mut egui::Ui, server: &Server, busy: bool) {
        let input_id = ui.make_persistent_id("ssh_run_input");
        let submit = ui.memory(|m| m.has_focus(input_id)) && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
        ui.horizontal(|ui| {
            let ready = !busy && !self.input.trim().is_empty();
            if ui.add_enabled(ready, egui::Button::new("Run")).on_hover_text("Ctrl+Enter").clicked() || (submit && ready) {
                self.run(ui.ctx(), server);
            }
            if busy && ui.button("Stop").clicked() {
                self.shell.kill();
            }
            if server.sudo_password.is_empty() {
                if ui.button("Sudo").on_hover_text("Save the sudo password on this server; the block and the agent use it without asking").clicked() {
                    self.sudo_ask = Some(SudoPrompt { block: String::new(), password: String::new(), reveal: false, focused: false });
                }
            } else if ui.button("Forget sudo").on_hover_text("Remove the sudo password saved on this server").clicked() {
                self.shell.forget_sudo();
                self.sudo_to_save = Some(String::new());
            }
            match self.sudo_source(server) {
                "none" => ui.weak("sudo not set"),
                source => ui.colored_label(ui.visuals().selection.bg_fill, format!("sudo set ({source})")),
            };
            if ui.add_enabled(self.shell.connected(), egui::Button::new("Copy files")).on_hover_text("Upload or download over the open connection").clicked() {
                self.copy_form.open = true;
            }
            if self.shell.exists() && ui.button("New shell").on_hover_text("Forget functions, variables and the working directory").clicked() {
                self.shell.kill();
            }
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        });
        egui::ScrollArea::vertical().id_salt("ssh_run_input_scroll").max_height(INPUT_MAX_HEIGHT).show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut self.input)
                    .id(input_id)
                    .font(egui::TextStyle::Monospace)
                    .hint_text("Commands")
                    .desired_rows(4)
                    .desired_width(f32::INFINITY),
            );
        });
    }

    fn run(&mut self, ctx: &egui::Context, server: &Server) {
        if let Err(e) = self.start(ctx, server) {
            self.error = Some(e);
        }
    }

    fn start(&mut self, ctx: &egui::Context, server: &Server) -> Result<(), String> {
        let block = self.input.trim_end().to_string();
        if mentions_sudo(&block) && !self.shell.has_sudo() {
            let saved = self.sudo_for(server).to_string();
            if !saved.is_empty() {
                self.begin(ctx, server, block, Some(&saved))?;
                self.input.clear();
                return Ok(());
            }
            self.sudo_ask = Some(SudoPrompt { block, password: String::new(), reveal: false, focused: false });
            return Ok(());
        }
        self.begin(ctx, server, block, None)?;
        self.input.clear();
        Ok(())
    }

    fn sudo_window(&mut self, ctx: &egui::Context, server: &Server) {
        let Some(ask) = self.sudo_ask.as_mut() else { return };
        let (mut submit, mut cancel) = (false, false);
        egui::Window::new(format!("sudo password for {}", server.name)).id(egui::Id::new("run_sudo")).order(egui::Order::Foreground).anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO).collapsible(false).resizable(false).show(ctx, |ui| {
            ui.set_max_width(480.0);
            ui.horizontal(|ui| {
                let edit = ui.add(egui::TextEdit::singleline(&mut ask.password).password(!ask.reveal).hint_text("sudo password"));
                if !std::mem::replace(&mut ask.focused, true) {
                    edit.request_focus();
                }
                if ui.small_button(if ask.reveal { "Hide" } else { "Show" }).clicked() {
                    ask.reveal = !ask.reveal;
                }
                submit = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            });
            ui.horizontal(|ui| {
                let action = if ask.block.is_empty() { "Store" } else { "Run" };
                submit |= ui.add_enabled(!ask.password.is_empty(), egui::Button::new(action)).clicked();
                cancel = ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape));
            });
        });
        if cancel {
            self.sudo_ask = None;
        } else if submit {
            let Some(mut ask) = self.sudo_ask.take() else { return };
            let block = std::mem::take(&mut ask.block);
            if block.is_empty() {
                self.sudo_to_save = Some(std::mem::take(&mut ask.password));
                self.error = None;
                return;
            }
            match self.begin(ctx, server, block, Some(&ask.password)) {
                Ok(()) => self.input.clear(),
                Err(e) => self.error = Some(e),
            }
        }
    }

    fn begin(&mut self, ctx: &egui::Context, server: &Server, block: String, password: Option<&str>) -> Result<(), String> {
        let (run, events) = Run::new(self.next_serial, block.clone());
        let payload = match password {
            Some(password) => format!("{}\n{block}", sudo_setup(password)),
            None => block,
        };
        self.shell.submit(server, ctx, &payload, events)?;
        if password.is_some() {
            self.shell.mark_sudo();
        }
        self.next_serial += 1;
        self.runs.insert(0, run);
        self.runs.truncate(HISTORY);
        self.error = None;
        Ok(())
    }

    pub fn tick(&mut self, server: &str, auto_copy: bool, ctx: &egui::Context) {
        for run in &mut self.runs {
            if run.poll() {
                if run.agent.is_none() && matches!(run.status, Status::Exited(Some(code)) if code != 0) && asks_for_sudo_password(&run.output) {
                    self.shell.forget_sudo();
                }
                run.finish(server, auto_copy && run.agent.is_none(), ctx);
            }
        }
    }

    pub fn shell(&self) -> SharedShell {
        self.shell.clone()
    }

    /// Adds a run the agent's worker has finished, so it shows in the history like any other.
    pub fn adopt(&mut self, mut run: Run, server: &str, ctx: &egui::Context) {
        run.serial = self.next_serial;
        self.next_serial += 1;
        run.finish(server, false, ctx);
        self.runs.insert(0, run);
        self.runs.truncate(HISTORY);
    }
}

enum Item<'a> {
    Run(&'a Run),
    Refused(&'a JournalEntry),
}

impl Item<'_> {
    fn at_ms(&self) -> i64 {
        match self {
            Item::Run(run) => run.at_ms,
            Item::Refused(entry) => entry.at_ms,
        }
    }
}

/// The agent calls that never ran, so the history shows what was asked as well as what happened.
pub fn is_refusal(outcome: Outcome) -> bool {
    matches!(outcome, Outcome::RejectedByUser | Outcome::BlockedByMode | Outcome::NotGranted | Outcome::BadPassphrase)
}

fn refused_view(ui: &mut egui::Ui, entry: &JournalEntry, now: DateTime<Local>, key: Option<&str>) {
    let label = match entry.outcome {
        Outcome::RejectedByUser => "rejected",
        Outcome::BlockedByMode => "blocked",
        Outcome::NotGranted => "not granted",
        _ => "bad passphrase",
    };
    let first_line: String = entry.command.lines().next().unwrap_or_default().chars().take(80).collect();
    ui.horizontal(|ui| {
        ui.weak(when_label(at_local(entry.at_ms), now));
        ui.colored_label(Tone::Danger.color(ui.visuals()), format!("{} · {label}", entry.agent));
        if let Some(key) = key {
            ui.weak(egui::RichText::new(key).monospace()).on_hover_text("The passphrase this call used");
        }
        ui.add(egui::Label::new(egui::RichText::new(first_line).monospace()).truncate()).on_hover_text(if entry.detail.is_empty() { entry.command.clone() } else { format!("{}\n{}", entry.command, entry.detail) });
        if ui.small_button("Copy command").clicked() {
            ui.ctx().copy_text(entry.command.clone());
        }
    });
}

/// The passphrase that was valid when a call started, which is the one that call used.
fn key_at(keys: &[KeyEvent], at_ms: i64) -> Option<&str> {
    keys.iter().rev().find(|key| key.at_ms <= at_ms).map(|key| key.passphrase.as_str())
}

struct RunRow<'a> {
    new: bool,
    key: Option<&'a str>,
    start_open: bool,
    force: Option<bool>,
    now: DateTime<Local>,
}

struct RowResult {
    /// The run's command should go back into the input.
    reuse: bool,
    opened: bool,
}

fn at_local(at_ms: i64) -> DateTime<Local> {
    DateTime::from_timestamp_millis(at_ms).unwrap_or_default().with_timezone(&Local)
}

/// Time of day for today, and enough of the date for anything older.
fn when_label(at: DateTime<Local>, now: DateTime<Local>) -> String {
    let days_ago = (now.date_naive() - at.date_naive()).num_days();
    match days_ago {
        0 => at.format("%H:%M:%S").to_string(),
        1 => at.format("Yesterday %H:%M").to_string(),
        _ if at.year() == now.year() => at.format("%b %d %H:%M").to_string(),
        _ => at.format("%Y-%m-%d %H:%M").to_string(),
    }
}

fn took(ms: i64) -> String {
    match ms.max(0) {
        ms if ms < 1000 => format!("{ms}ms"),
        ms if ms < 60_000 => format!("{:.1}s", ms as f64 / 1000.0),
        ms => format!("{}m {:02}s", ms / 60_000, ms % 60_000 / 1000),
    }
}

fn status_tone(status: &Status) -> Tone {
    match status {
        Status::Running => Tone::Info,
        Status::Exited(Some(0)) => Tone::Success,
        Status::Exited(Some(_)) | Status::Failed(_) => Tone::Danger,
        Status::Exited(None) => Tone::Caution,
    }
}

fn header_text(ui: &egui::Ui, run: &Run, row: &RunRow<'_>) -> egui::text::LayoutJob {
    let visuals = ui.visuals();
    let (body, mono) = (egui::TextStyle::Body.resolve(ui.style()), egui::TextStyle::Monospace.resolve(ui.style()));
    let mut job = egui::text::LayoutJob::default();
    let mut part = |text: String, font: &egui::FontId, color: egui::Color32| job.append(&text, 0.0, egui::TextFormat::simple(font.clone(), color));
    if row.new {
        part("●  ".into(), &body, Tone::Accent.color(visuals));
    }
    part(format!("{}  ", when_label(at_local(run.at_ms), row.now)), &body, visuals.weak_text_color());
    part(format!("{}  ", run.agent.as_deref().unwrap_or("you")), &body, if run.agent.is_some() { Tone::Accent.color(visuals) } else { visuals.weak_text_color() });
    if let Some(key) = row.key {
        part(format!("{key}  "), &mono, visuals.weak_text_color());
    }
    let status = match &run.status {
        Status::Running => "running".to_string(),
        Status::Exited(Some(code)) => format!("exit {code}"),
        Status::Exited(None) => "stopped".into(),
        Status::Failed(_) => "failed".into(),
    };
    part(format!("{status}  "), &body, status_tone(&run.status).color(visuals));
    if let Some(ended) = run.ended_ms {
        part(format!("{}  ", took(ended - run.at_ms)), &body, visuals.weak_text_color());
    }
    let first_line: String = run.block.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().chars().take(80).collect();
    part(first_line, &mono, visuals.text_color());
    job.wrap.max_width = (ui.available_width() - 30.0).max(40.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job
}

fn run_view(ui: &mut egui::Ui, run: &Run, row: &RunRow<'_>) -> RowResult {
    let mut reuse = false;
    let header = egui::CollapsingHeader::new(header_text(ui, run, row)).id_salt(run.serial).default_open(row.start_open).open(row.force).show(ui, |ui| {
        ui.horizontal(|ui| {
            if ui.small_button("Copy").clicked() {
                ui.ctx().copy_text(run.output.clone());
            }
            if let Some(path) = &run.path {
                if ui.small_button("Copy path").clicked() {
                    ui.ctx().copy_text(path.to_string_lossy().into_owned());
                }
            }
            if ui.small_button("Copy command").clicked() {
                ui.ctx().copy_text(run.block.clone());
            }
            reuse = ui.small_button("Edit").on_hover_text("Put the command back in the input").clicked();
        });
        if let Status::Failed(error) = &run.status {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let (shown, total) = tail(&run.output, SHOWN_LINES);
        if shown.len() < run.output.len() {
            ui.weak(format!("Last {SHOWN_LINES} of {total} lines; Copy has all of them"));
        }
        ui.add(egui::TextEdit::multiline(&mut &*shown).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY).desired_rows(1));
    });
    let full: String = run.block.chars().take(TOOLTIP_CHARS).collect();
    let opened = header.body_returned.is_some();
    header.header_response.on_hover_text(full);
    RowResult { reuse, opened }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn local_shell() -> RunShell {
        RunShell::spawn(Command::new("bash"), (), &egui::Context::default()).unwrap()
    }

    fn run_in(shell: &mut RunShell, block: &str) -> Run {
        let (mut run, events) = Run::new(0, block.into());
        shell.submit(block, events).unwrap();
        wait(&mut run);
        run
    }

    #[test]
    fn sudo_is_spotted_as_a_word_only() {
        assert!(mentions_sudo("apt update && sudo apt upgrade"));
        assert!(mentions_sudo("echo hi;sudo -S ls"));
        assert!(!mentions_sudo("pseudo --help"));
        assert!(!mentions_sudo("ls /home/sudoers_backup"));
    }

    fn wait(run: &mut Run) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !run.poll() {
            assert!(Instant::now() < deadline, "run never finished");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn several_commands_with_pipes_and_a_heredoc_run_as_pasted() {
        let run = run_in(&mut local_shell(), "echo one\nprintf 'a\\nb\\n' | sort -r\ncat <<'EOF'\nquoted $HOME\nEOF\n");
        assert_eq!(run.output, "one\nb\na\nquoted $HOME\n");
        assert_eq!(run.status, Status::Exited(Some(0)));
    }

    #[test]
    fn a_function_defined_in_one_run_is_there_for_the_next() {
        let mut shell = local_shell();
        run_in(&mut shell, "Q() { echo \"query: $*\"; }\nname=db\ncd /tmp");
        let run = run_in(&mut shell, "Q $name -e 'select 1'\npwd");
        assert_eq!(run.output, "query: db -e select 1\n/tmp\n");
    }

    #[test]
    fn stderr_lands_in_order_with_stdout_and_the_exit_code_is_kept() {
        let mut shell = local_shell();
        let run = run_in(&mut shell, "echo before\necho oops >&2\necho after\n(exit 3)");
        assert_eq!(run.output, "before\noops\nafter\n");
        assert_eq!(run.status, Status::Exited(Some(3)));
    }

    #[test]
    fn output_without_a_final_newline_is_kept_as_is() {
        let run = run_in(&mut local_shell(), "printf abc");
        assert_eq!(run.output, "abc");
    }

    #[test]
    fn a_command_reading_stdin_cannot_swallow_the_rest_of_the_block_or_the_next_one() {
        let mut shell = local_shell();
        let first = run_in(&mut shell, "cat >/dev/null\necho still here");
        assert_eq!(first.output, "still here\n");
        assert_eq!(run_in(&mut shell, "echo next").output, "next\n");
    }

    #[test]
    fn quotes_and_non_ascii_survive_the_trip() {
        let run = run_in(&mut local_shell(), "echo \"it's \\\"fine\\\" — ünï\"");
        assert_eq!(run.output, "it's \"fine\" — ünï\n");
    }

    #[test]
    fn a_block_that_exits_the_shell_fails_its_run_and_the_shell_is_replaceable() {
        let mut shell = local_shell();
        let run = run_in(&mut shell, "echo bye\nexit 0");
        assert_eq!(run.status, Status::Failed("Shell ended".into()));
        assert_eq!(run.output, "bye\n");
        assert!(!shell.alive());
    }

    #[test]
    fn dropping_the_shell_stops_a_run_that_would_never_finish() {
        let mut shell = local_shell();
        let (mut run, events) = Run::new(0, String::new());
        shell.submit("sleep 30", events).unwrap();
        drop(shell);
        wait(&mut run);
        assert_eq!(run.status, Status::Exited(None));
    }

    #[test]
    fn only_calls_that_never_ran_are_listed_apart_from_the_runs() {
        use Outcome::*;
        let apart: Vec<_> = [Ran, ApprovedByUser, RejectedByUser, BlockedByMode, NotGranted, TimedOut, BadPassphrase, Failed].into_iter().filter(|o| is_refusal(*o)).collect();
        assert_eq!(apart, [RejectedByUser, BlockedByMode, NotGranted, BadPassphrase]);
    }

    fn local(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Local> {
        use chrono::TimeZone;
        Local.with_ymd_and_hms(y, m, d, h, min, 7).unwrap()
    }

    #[test]
    fn the_time_shows_the_date_only_when_it_is_not_today() {
        let now = local(2026, 12, 9, 15, 30);
        assert_eq!(when_label(local(2026, 12, 9, 9, 5), now), "09:05:07");
        assert_eq!(when_label(local(2026, 12, 8, 23, 59), now), "Yesterday 23:59");
        assert_eq!(when_label(local(2026, 12, 1, 8, 0), now), "Dec 01 08:00");
        assert_eq!(when_label(local(2025, 12, 31, 8, 0), now), "2025-12-31 08:00");
    }

    #[test]
    fn durations_read_in_the_unit_that_fits() {
        assert_eq!([took(-5), took(340), took(1200), took(59_900), took(125_000)], ["0ms", "340ms", "1.2s", "59.9s", "2m 05s"]);
    }

    #[test]
    fn a_finished_run_records_when_it_ended() {
        let mut shell = local_shell();
        let run = run_in(&mut shell, "echo hi");
        assert!(run.ended_ms.is_some_and(|end| end >= run.at_ms));
    }

    #[test]
    fn only_the_newest_own_run_opens_by_itself_and_counts_as_seen() {
        let mut panel = RunPanel { open: true, ..RunPanel::default() };
        for (serial, agent) in [(0, None), (1, Some("claude".to_string())), (2, None)] {
            let (mut run, _tx) = Run::new(serial, format!("cmd {serial}"));
            run.agent = agent;
            run.status = Status::Exited(Some(0));
            run.at_ms += serial as i64;
            panel.runs.insert(0, run);
        }
        let ctx = egui::Context::default();
        let mut frame = || ctx.run_ui(egui::RawInput::default(), |ui| panel.show(ui, &Server::default(), &[], &[], |_| {}, |_| {})).textures_delta.clear();
        frame();
        frame();
        assert_eq!(panel.seen, std::collections::HashSet::from([2]));
    }

    #[test]
    fn a_missing_program_fails_to_start() {
        assert!(RunShell::spawn(Command::new("/nonexistent/ssh"), (), &egui::Context::default()).is_err());
    }

    #[test]
    fn output_past_the_cap_is_cut_with_a_marker() {
        let (mut run, _tx) = Run::new(0, String::new());
        let chunk = "x".repeat(1 << 20);
        for _ in 0..10 {
            run.push(&chunk);
        }
        assert!(run.output.len() < OUTPUT_CAP + 64);
        assert!(run.output.ends_with("[output truncated]\n"));
    }

    #[test]
    fn tail_keeps_the_last_lines_and_reports_the_total() {
        assert_eq!(tail("a\nb\nc\nd\n", 2), ("c\nd\n", 4));
        assert_eq!(tail("a\nb\n", 5), ("a\nb\n", 2));
        assert_eq!(tail("a\nb\nc", 1), ("c", 3));
    }

    #[test]
    fn group_run_connections_have_distinct_private_control_paths() {
        let first = RunPanel::isolated();
        let second = RunPanel::isolated();
        assert!(first.shell.2.is_some());
        assert_ne!(first.shell.2, second.shell.2);
        assert_ne!(first.shell.2, RunPanel::default().shell.2);
    }

    #[test]
    fn connection_is_shared_and_never_waits_for_input_unless_a_passphrase_is_stored() {
        let dir = Path::new("/run/x");
        let batch = connection_options(dir, false);
        assert!(batch.contains(&"ControlMaster=auto".to_string()));
        assert!(batch.contains(&"ControlPath=/run/x/%C".to_string()));
        assert!(batch.contains(&"BatchMode=yes".to_string()));
        assert!(!connection_options(dir, true).contains(&"BatchMode=yes".to_string()));
    }

    #[test]
    fn a_tab_password_wins_over_the_server_default_until_it_is_dropped() {
        let server = Server { sudo_password: "default".into(), ..Server::default() };
        let mut panel = RunPanel::default();
        assert_eq!(panel.sudo_for(&server), "default");
        panel.tab_sudo = zeroize::Zeroizing::new("mine".into());
        assert_eq!(panel.sudo_for(&server), "mine");
        panel.tab_sudo = Default::default();
        assert_eq!(panel.sudo_for(&server), "default");
    }

    #[test]
    fn server_options_come_before_the_host_and_the_shell_after_it() {
        let server = Server { name: "web".into(), host: "10.0.0.5".into(), user: "deploy".into(), ..Server::default() };
        let (command, _launch) = command_for(&server).unwrap();
        let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let host = args.iter().position(|a| a == "deploy@10.0.0.5").unwrap();
        assert!(args.iter().position(|a| a == "ControlMaster=auto").unwrap() < host);
        assert_eq!(host, args.len() - 2);
        assert_eq!(args.last().unwrap(), REMOTE_SHELL);
    }
}
