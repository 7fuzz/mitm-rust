//! Run block: a pasted set of shell commands runs in one long-lived remote shell per session and comes back as a single
//! result, so a multi-command paste (heredocs included) can be handed on in one copy. Functions, variables and the
//! working directory carry over from one run to the next.
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use zeroize::Zeroize;
use egui::{Key, Modifiers};

use super::keyfile::create_private_dir;
use super::launch::{self, Launch};
use mitm_core::agent_control::host::{ExecError, RunOutput};
use tokio::sync::oneshot;

use super::store::Server;

const OUTPUT_CAP: usize = 8 << 20;
const HISTORY: usize = 20;
const SHOWN_LINES: usize = 500;
const INPUT_MAX_HEIGHT: f32 = 120.0;
const CONNECTION_KEPT_SECS: u32 = 120;
const TOOLTIP_CHARS: usize = 2000;

/// Askpass helpers are named by tag, so runs keep clear of the session tags and the passphrase probes.
static RUN_TAG: AtomicU16 = AtomicU16::new(50_000);

/// What the remote end runs: whichever shell exists, reading its commands from stdin.
const REMOTE_SHELL: &str = "exec \"$(command -v bash || command -v sh)\"";

enum Event {
    Line(String),
    Exited(Option<i32>),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
enum Status {
    Running,
    Exited(Option<i32>),
    Failed(String),
}

struct Run {
    serial: u64,
    block: String,
    output: String,
    truncated: bool,
    status: Status,
    path: Option<PathBuf>,
    by_agent: bool,
    events: mpsc::Receiver<Event>,
}

impl Run {
    fn new(serial: u64, block: String) -> (Self, mpsc::Sender<Event>) {
        let (tx, events) = mpsc::channel();
        let run = Self {
            serial,
            block,
            output: String::new(),
            truncated: false,
            status: Status::Running,
            path: None,
            by_agent: false,
            events,
        };
        (run, tx)
    }

    /// Returns true on the poll that sees the run end.
    fn poll(&mut self) -> bool {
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
        finished
    }

    fn push(&mut self, line: &str) {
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

    fn running(&self) -> bool {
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

struct RunShell {
    child: Child,
    stdin: ChildStdin,
    shared: Arc<Shared>,
    /// Whether this shell holds a sudo password; it lives only as long as the shell does.
    has_sudo: bool,
    _keep: Box<dyn Send>,
}

impl RunShell {
    fn spawn(mut command: Command, keep: impl Send + 'static, ctx: &egui::Context) -> Result<Self, String> {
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
        Ok(Self { child, stdin, shared, has_sudo: false, _keep: Box::new(keep) })
    }

    fn alive(&self) -> bool {
        self.shared.alive.load(Ordering::Relaxed)
    }

    /// The block travels as one base64 line evaluated with stdin closed, so a command that reads stdin cannot swallow
    /// what follows, and definitions made by the block stay in the shell.
    fn submit(&mut self, block: &str, events: mpsc::Sender<Event>) -> Result<(), String> {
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
        // A grandchild can keep the output pipe open after the shell is gone, so the run is ended here.
        self.shared.ended();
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

fn runtime_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) => PathBuf::from(dir).join("mitm-ssh"),
        None => std::env::temp_dir().join(format!("mitm-ssh-{}", std::process::id())),
    }
}

fn private_dir(dir: &Path) -> Result<(), String> {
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

fn command_for(server: &Server) -> Result<(Command, Launch), String> {
    let dir = runtime_dir();
    if let Some(parent) = dir.parent().filter(|_| std::env::var_os("XDG_RUNTIME_DIR").is_none()) {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    private_dir(&dir)?;
    let launch = launch::prepare(server, RUN_TAG.fetch_add(1, Ordering::Relaxed))?;
    let mut args = connection_options(&dir, !launch.env.is_empty());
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

struct AgentJob {
    serial: u64,
    command: String,
    timeout: Duration,
    reply: oneshot::Sender<Result<RunOutput, ExecError>>,
    deadline: Instant,
    timed_out: bool,
    /// Set while the user is asked for the sudo password the command needs.
    asked_at: Option<Instant>,
}

#[derive(Default)]
struct SudoPrompt {
    password: String,
    reveal: bool,
    focused: bool,
}

const SUDO_PROMPT_WAIT: Duration = Duration::from_secs(120);

/// Makes `sudo` in the remote shell read the password from a shell variable, so it never appears in a command line,
/// the history or the output. A leading `-n` is dropped because it would forbid reading it.
fn sudo_setup(password: &str) -> String {
    let quoted = password.replace('\'', "'\\''");
    format!(
        "__mitm_sudo_pw='{quoted}'\nsudo() {{ if [ \"$1\" = -n ]; then shift; fi; printf '%s\\n' \"$__mitm_sudo_pw\" | command sudo -S -p '' \"$@\"; }}"
    )
}

const SUDO_FORGET: &str = "unset -f sudo; unset __mitm_sudo_pw";

#[derive(Default)]
pub struct RunPanel {
    pub open: bool,
    input: String,
    runs: Vec<Run>,
    shell: Option<RunShell>,
    agent_job: Option<AgentJob>,
    sudo_prompt: Option<SudoPrompt>,
    next_serial: u64,
    error: Option<String>,
}

impl RunPanel {
    pub fn show(&mut self, ui: &mut egui::Ui, server: &Server) {
        let busy = self.runs.iter().any(Run::running);
        let input_id = ui.make_persistent_id("ssh_run_input");
        let submit = ui.memory(|m| m.has_focus(input_id)) && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let ready = !busy && !self.input.trim().is_empty();
            if ui.add_enabled(ready, egui::Button::new("Run")).on_hover_text("Ctrl+Enter").clicked() || (submit && ready) {
                self.run(ui.ctx(), server);
            }
            if busy && ui.button("Stop").clicked() {
                self.shell = None;
            }
            if self.shell.is_some() && ui.button("New shell").on_hover_text("Forget functions, variables and the working directory").clicked() {
                self.shell = None;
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
        ui.separator();
        let mut reuse = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (index, run) in self.runs.iter().enumerate() {
                if run_view(ui, run, index == 0) {
                    reuse = Some(run.block.clone());
                }
            }
        });
        if let Some(block) = reuse {
            self.input = block;
        }
    }

    fn run(&mut self, ctx: &egui::Context, server: &Server) {
        if let Err(e) = self.start(ctx, server) {
            self.error = Some(e);
        }
    }

    fn start(&mut self, ctx: &egui::Context, server: &Server) -> Result<(), String> {
        let block = self.input.trim_end().to_string();
        self.begin(ctx, server, block, false)?;
        self.input.clear();
        Ok(())
    }

    fn begin(&mut self, ctx: &egui::Context, server: &Server, block: String, by_agent: bool) -> Result<u64, String> {
        self.begin_with(ctx, server, block, None, by_agent)
    }

    /// `payload` is what the shell runs when it differs from the `block` shown in the history.
    fn begin_with(&mut self, ctx: &egui::Context, server: &Server, block: String, payload: Option<String>, by_agent: bool) -> Result<u64, String> {
        if !self.shell.as_ref().is_some_and(RunShell::alive) {
            let (command, launch) = command_for(server)?;
            self.shell = Some(RunShell::spawn(command, launch, ctx)?);
        }
        let (mut run, events) = Run::new(self.next_serial, block.clone());
        run.by_agent = by_agent;
        self.next_serial += 1;
        self.shell.as_mut().expect("shell started").submit(payload.as_deref().unwrap_or(&block), events)?;
        let serial = run.serial;
        self.runs.insert(0, run);
        self.runs.truncate(HISTORY);
        self.error = None;
        Ok(serial)
    }

    /// Advances every run and answers the agent when its run has ended or ran out of time.
    pub fn tick(&mut self, server: &str, auto_copy: bool, ctx: &egui::Context) {
        for run in &mut self.runs {
            if run.poll() {
                run.finish(server, auto_copy && !run.by_agent, ctx);
            }
        }
        let Some(mut job) = self.agent_job.take() else { return };
        if let Some(asked) = job.asked_at {
            if self.sudo_prompt.is_some() && asked.elapsed() < SUDO_PROMPT_WAIT {
                ctx.request_repaint_after(Duration::from_millis(500));
                self.agent_job = Some(job);
            } else {
                self.sudo_prompt = None;
                let _ = job.reply.send(Err(ExecError::SudoNeedsPassword));
            }
            return;
        }
        let outcome = self.runs.iter().find(|r| r.serial == job.serial).and_then(|run| agent_result(run, job.timed_out));
        match outcome {
            Some(Err(ExecError::SudoNeedsPassword)) if !self.has_sudo() => {
                job.asked_at = Some(Instant::now());
                self.sudo_prompt = Some(SudoPrompt::default());
                self.agent_job = Some(job);
            }
            Some(result) => {
                if result == Err(ExecError::SudoNeedsPassword) {
                    self.forget_sudo();
                }
                let _ = job.reply.send(result);
            }
            None if !job.timed_out && Instant::now() >= job.deadline => {
                job.timed_out = true;
                self.shell = None;
                self.agent_job = Some(job);
            }
            None => {
                ctx.request_repaint_after(Duration::from_millis(100));
                self.agent_job = Some(job);
            }
        }
    }

    pub fn has_sudo(&self) -> bool {
        self.shell.as_ref().is_some_and(|s| s.has_sudo && s.alive())
    }

    /// Takes the sudo password out of the remote shell; a busy shell is dropped instead, which does the same.
    pub fn forget_sudo(&mut self) {
        if !self.has_sudo() {
            return;
        }
        if self.runs.iter().any(Run::running) {
            self.shell = None;
        } else if let Some(shell) = &mut self.shell {
            let (events, _unused) = mpsc::channel();
            let _ = shell.submit(SUDO_FORGET, events);
            shell.has_sudo = false;
        }
    }

    pub fn asking_for_sudo(&self) -> bool {
        self.sudo_prompt.is_some()
    }

    /// Runs the waiting agent command again with the password in place.
    fn supply_sudo(&mut self, ctx: &egui::Context, server: &Server, mut password: String) {
        let Some(mut job) = self.agent_job.take() else { return };
        let payload = format!("{}\n{}", sudo_setup(&password), job.command);
        password.zeroize();
        match self.begin_with(ctx, server, job.command.clone(), Some(payload), true) {
            Ok(serial) => {
                if let Some(shell) = &mut self.shell {
                    shell.has_sudo = true;
                }
                job.serial = serial;
                job.asked_at = None;
                job.timed_out = false;
                job.deadline = Instant::now() + job.timeout;
                self.agent_job = Some(job);
            }
            Err(e) => {
                let _ = job.reply.send(Err(ExecError::Disconnected(e)));
            }
        }
    }

    fn cancel_sudo(&mut self) {
        self.sudo_prompt = None;
        if let Some(job) = self.agent_job.take() {
            let _ = job.reply.send(Err(ExecError::SudoNeedsPassword));
        }
    }

    pub fn sudo_window(&mut self, ctx: &egui::Context, server: &Server, id: u64) {
        let Some(prompt) = &mut self.sudo_prompt else { return };
        let command = self.agent_job.as_ref().map(|j| j.command.clone()).unwrap_or_default();
        let (mut submit, mut cancel) = (false, false);
        egui::Window::new(format!("sudo password for {}", server.name)).id(egui::Id::new(("sudo_prompt", id))).order(egui::Order::Foreground).collapsible(false).resizable(false).show(ctx, |ui| {
            ui.set_max_width(480.0);
            ui.add(egui::Label::new(egui::RichText::new(command).monospace()).wrap());
            ui.horizontal(|ui| {
                let edit = ui.add(egui::TextEdit::singleline(&mut prompt.password).password(!prompt.reveal).hint_text("sudo password"));
                if !std::mem::replace(&mut prompt.focused, true) {
                    edit.request_focus();
                }
                if ui.small_button(if prompt.reveal { "Hide" } else { "Show" }).clicked() {
                    prompt.reveal = !prompt.reveal;
                }
                submit = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            });
            ui.horizontal(|ui| {
                submit |= ui.add_enabled(!prompt.password.is_empty(), egui::Button::new("Continue")).clicked();
                cancel = ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape));
            });
        });
        if cancel {
            self.cancel_sudo();
        } else if submit {
            let password = std::mem::take(&mut prompt.password);
            self.sudo_prompt = None;
            self.supply_sudo(ctx, server, password);
        }
    }

    pub fn start_agent(&mut self, ctx: &egui::Context, server: &Server, command: &str, timeout: Duration, reply: oneshot::Sender<Result<RunOutput, ExecError>>) {
        if self.agent_job.is_some() || self.runs.iter().any(Run::running) {
            let _ = reply.send(Err(ExecError::Busy));
            return;
        }
        match self.begin(ctx, server, command.to_string(), true) {
            Ok(serial) => {
                self.agent_job = Some(AgentJob { serial, command: command.to_string(), timeout, reply, deadline: Instant::now() + timeout, timed_out: false, asked_at: None })
            }
            Err(e) => {
                let _ = reply.send(Err(ExecError::Disconnected(e)));
            }
        }
    }

    pub fn agent_running(&self) -> Option<&str> {
        let job = self.agent_job.as_ref()?;
        self.runs.iter().find(|r| r.serial == job.serial).map(|r| r.block.as_str())
    }
}

fn agent_result(run: &Run, timed_out: bool) -> Option<Result<RunOutput, ExecError>> {
    match &run.status {
        Status::Running => None,
        Status::Failed(error) => Some(Err(ExecError::Disconnected(error.clone()))),
        Status::Exited(None) if timed_out => Some(Err(ExecError::TimedOut)),
        Status::Exited(None) => Some(Err(ExecError::Disconnected("The shell was stopped".into()))),
        Status::Exited(Some(code)) if *code != 0 && asks_for_sudo_password(&run.output) => Some(Err(ExecError::SudoNeedsPassword)),
        Status::Exited(code) => Some(Ok(RunOutput { text: strip_ansi(&run.output), exit: *code, truncated: run.truncated })),
    }
}

fn asks_for_sudo_password(output: &str) -> bool {
    ["sudo: a password is required", "sudo: a terminal is required", "incorrect password attempt", "Sorry, try again"].iter().any(|m| output.contains(m))
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Returns true when the run's command should go back into the input.
fn run_view(ui: &mut egui::Ui, run: &Run, newest: bool) -> bool {
    let first_line: String = run.block.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().chars().take(80).collect();
    let status = match &run.status {
        Status::Running => "running".to_string(),
        Status::Exited(Some(code)) => format!("exit {code}"),
        Status::Exited(None) => "stopped".into(),
        Status::Failed(_) => "failed".into(),
    };
    let mut reuse = false;
    let header = egui::CollapsingHeader::new(format!("{status}  {first_line}")).id_salt(run.serial).default_open(newest).show(ui, |ui| {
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
    header.header_response.on_hover_text(full);
    reuse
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

    fn agent_panel() -> (RunPanel, egui::Context) {
        let panel = RunPanel { shell: Some(local_shell()), ..RunPanel::default() };
        (panel, egui::Context::default())
    }

    fn agent_run(panel: &mut RunPanel, ctx: &egui::Context, command: &str, timeout: Duration) -> Result<RunOutput, ExecError> {
        let (reply, mut answer) = oneshot::channel();
        panel.start_agent(ctx, &Server::default(), command, timeout, reply);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            panel.tick("web", false, ctx);
            if let Ok(result) = answer.try_recv() {
                return result;
            }
            assert!(Instant::now() < deadline, "agent run never answered");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn an_agent_command_returns_its_output_and_exit_code_and_shows_in_the_history() {
        let (mut panel, ctx) = agent_panel();
        let out = agent_run(&mut panel, &ctx, "echo hi; echo oops >&2; (exit 4)", Duration::from_secs(20)).unwrap();
        assert_eq!(out, RunOutput { text: "hi\noops\n".into(), exit: Some(4), truncated: false });
        assert!(panel.runs[0].by_agent);
        assert_eq!(panel.runs[0].block, "echo hi; echo oops >&2; (exit 4)");
    }

    #[test]
    fn the_agent_gets_busy_while_a_command_runs() {
        let (mut panel, ctx) = agent_panel();
        let (first, _kept) = oneshot::channel();
        panel.start_agent(&ctx, &Server::default(), "sleep 5", Duration::from_secs(20), first);
        let (second, mut answer) = oneshot::channel();
        panel.start_agent(&ctx, &Server::default(), "echo no", Duration::from_secs(20), second);
        assert_eq!(answer.try_recv().unwrap(), Err(ExecError::Busy));
    }

    #[test]
    fn a_command_past_its_timeout_is_stopped_and_reported() {
        let (mut panel, ctx) = agent_panel();
        let result = agent_run(&mut panel, &ctx, "sleep 30", Duration::from_millis(200));
        assert_eq!(result, Err(ExecError::TimedOut));
    }

    fn fake_sudo_shell() -> (RunShell, PathBuf) {
        let dir = std::env::temp_dir().join(format!("mitm-fake-sudo-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("sudo");
        let body = "#!/bin/sh\nif [ \"$1\" = -S ]; then\n  read pw\n  shift 3\n  [ \"$pw\" = hunter2 ] || { echo 'Sorry, try again.' >&2; echo 'sudo: 1 incorrect password attempt' >&2; exit 1; }\n  exec \"$@\"\nfi\necho 'sudo: a password is required' >&2\nexit 1\n";
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let mut command = Command::new("bash");
        command.env("PATH", format!("{}:{}", dir.display(), std::env::var("PATH").unwrap_or_default()));
        (RunShell::spawn(command, (), &egui::Context::default()).unwrap(), dir)
    }

    /// Runs an agent command, typing `password` into the sudo prompt when it appears.
    fn agent_run_typing(panel: &mut RunPanel, ctx: &egui::Context, command: &str, password: Option<&str>) -> Result<RunOutput, ExecError> {
        let (reply, mut answer) = oneshot::channel();
        panel.start_agent(ctx, &Server::default(), command, Duration::from_secs(20), reply);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            panel.tick("web", false, ctx);
            if panel.asking_for_sudo() {
                match password {
                    Some(password) => {
                        panel.sudo_prompt = None;
                        panel.supply_sudo(ctx, &Server::default(), password.to_string());
                    }
                    None => panel.cancel_sudo(),
                }
            }
            if let Ok(result) = answer.try_recv() {
                return result;
            }
            assert!(Instant::now() < deadline, "agent run never answered");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_command_that_needs_sudo_waits_for_the_password_then_runs_and_the_password_stays_out_of_sight() {
        let (shell, dir) = fake_sudo_shell();
        let (mut panel, ctx) = (RunPanel { shell: Some(shell), ..RunPanel::default() }, egui::Context::default());
        let out = agent_run_typing(&mut panel, &ctx, "sudo -n echo rooted", Some("hunter2")).unwrap();
        assert_eq!(out.text, "rooted\n");
        assert!(panel.has_sudo());
        let shown: String = panel.runs.iter().map(|r| format!("{}{}", r.block, r.output)).collect();
        assert!(!shown.contains("hunter2"));
        let again = agent_run_typing(&mut panel, &ctx, "sudo echo again", None).unwrap();
        assert_eq!(again.text, "again\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancelling_the_prompt_or_a_wrong_password_reports_sudo_needs_password() {
        let (shell, dir) = fake_sudo_shell();
        let (mut panel, ctx) = (RunPanel { shell: Some(shell), ..RunPanel::default() }, egui::Context::default());
        assert_eq!(agent_run_typing(&mut panel, &ctx, "sudo ls", None), Err(ExecError::SudoNeedsPassword));
        assert!(panel.sudo_prompt.is_none() && !panel.has_sudo());
        assert_eq!(agent_run_typing(&mut panel, &ctx, "sudo ls", Some("wrong")), Err(ExecError::SudoNeedsPassword));
        assert!(!panel.has_sudo());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn forgetting_the_password_removes_the_function_from_the_shell() {
        let (shell, dir) = fake_sudo_shell();
        let (mut panel, ctx) = (RunPanel { shell: Some(shell), ..RunPanel::default() }, egui::Context::default());
        agent_run_typing(&mut panel, &ctx, "sudo true", Some("hunter2")).unwrap();
        panel.forget_sudo();
        assert!(!panel.has_sudo());
        let out = agent_run_typing(&mut panel, &ctx, "echo \"[${__mitm_sudo_pw-unset}] $(type -t sudo)\"", None).unwrap();
        assert_eq!(out.text, "[unset] file\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn terminal_escapes_are_stripped_from_what_the_agent_sees() {
        assert_eq!(strip_ansi("\x1b[1;31mred\x1b[0m \x1b]0;title\x07plain \x1b]8;;u\x1b\\link"), "red plain link");
    }

    #[test]
    fn pagers_are_off_in_the_remote_shell() {
        let (mut panel, ctx) = agent_panel();
        let out = agent_run(&mut panel, &ctx, "echo $PAGER $SYSTEMD_PAGER", Duration::from_secs(20)).unwrap();
        assert_eq!(out.text, "cat cat\n");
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
    fn connection_is_shared_and_never_waits_for_input_unless_a_passphrase_is_stored() {
        let dir = Path::new("/run/x");
        let batch = connection_options(dir, false);
        assert!(batch.contains(&"ControlMaster=auto".to_string()));
        assert!(batch.contains(&"ControlPath=/run/x/%C".to_string()));
        assert!(batch.contains(&"BatchMode=yes".to_string()));
        assert!(!connection_options(dir, true).contains(&"BatchMode=yes".to_string()));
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
