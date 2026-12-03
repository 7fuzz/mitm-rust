//! Run block: a pasted set of shell commands runs on the server over a shared ssh connection and comes back as one
//! result, so a multi-command paste (heredocs included) can be handed on in a single copy.
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Duration;

use base64::Engine;
use egui::{Key, Modifiers};

use super::keyfile::create_private_dir;
use super::launch::{self, Launch};
use super::store::Server;

const OUTPUT_CAP: usize = 8 << 20;
const HISTORY: usize = 20;
const SHOWN_LINES: usize = 500;
const CONNECTION_KEPT_SECS: u32 = 120;

/// Askpass helpers are named by tag, so runs keep clear of the session tags and the passphrase probes.
static RUN_TAG: AtomicU16 = AtomicU16::new(50_000);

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
    stop: Arc<AtomicBool>,
    events: mpsc::Receiver<Event>,
}

impl Run {
    fn start(serial: u64, mut command: Command, block: String, keep: impl Send + 'static, ctx: &egui::Context) -> Self {
        let (tx, events) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (ctx, flag) = (ctx.clone(), stop.clone());
        std::thread::spawn(move || {
            let _keep = keep;
            let last = execute(&mut command, &tx, &flag, &ctx);
            let _ = tx.send(last);
            ctx.request_repaint();
        });
        Self { serial, block, output: String::new(), truncated: false, status: Status::Running, path: None, stop, events }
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
        self.stop.store(true, Ordering::Relaxed);
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn execute(command: &mut Command, tx: &mpsc::Sender<Event>, stop: &AtomicBool, ctx: &egui::Context) -> Event {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return Event::Failed(e.to_string()),
    };
    let readers = [
        pump(child.stdout.take().expect("stdout piped"), tx, ctx),
        pump(child.stderr.take().expect("stderr piped"), tx, ctx),
    ];
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if stop.load(Ordering::Relaxed) => {
                let _ = child.kill();
                break child.wait();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => break Err(e),
        }
    };
    for reader in readers {
        let _ = reader.join();
    }
    match status {
        Ok(status) => Event::Exited(status.code()),
        Err(e) => Event::Failed(e.to_string()),
    }
}

fn pump(pipe: impl Read + Send + 'static, tx: &mpsc::Sender<Event>, ctx: &egui::Context) -> JoinHandle<()> {
    let (tx, ctx) = (tx.clone(), ctx.clone());
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(pipe);
        let mut line = Vec::new();
        while matches!(reader.read_until(b'\n', &mut line), Ok(n) if n > 0) {
            let _ = tx.send(Event::Line(String::from_utf8_lossy(&line).into_owned()));
            ctx.request_repaint();
            line.clear();
        }
    })
}

/// The block travels as an argument rather than on stdin, so a command that reads stdin cannot swallow the rest of
/// it. Stderr is folded into stdout on the remote side to keep the two in the order they were produced.
fn remote_command(block: &str) -> String {
    let script = base64::engine::general_purpose::STANDARD.encode(format!("exec 2>&1\n{block}\n"));
    format!("exec \"$(command -v bash || command -v sh)\" -c \"$(printf %s {script} | base64 -d)\"")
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

fn command_for(server: &Server, block: &str) -> Result<(Command, Launch), String> {
    let dir = runtime_dir();
    if let Some(parent) = dir.parent().filter(|_| std::env::var_os("XDG_RUNTIME_DIR").is_none()) {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    private_dir(&dir)?;
    let launch = launch::prepare(server, RUN_TAG.fetch_add(1, Ordering::Relaxed))?;
    let mut args = connection_options(&dir, !launch.env.is_empty());
    args.extend(launch.args.iter().cloned());
    args.push(remote_command(block));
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

#[derive(Default)]
pub struct RunPanel {
    pub open: bool,
    input: String,
    runs: Vec<Run>,
    next_serial: u64,
    error: Option<String>,
}

impl RunPanel {
    pub fn show(&mut self, ui: &mut egui::Ui, server: &Server, auto_copy: bool) {
        for run in &mut self.runs {
            if run.poll() {
                run.finish(&server.name, auto_copy, ui.ctx());
            }
        }
        let input_id = ui.make_persistent_id("ssh_run_input");
        let submit = ui.memory(|m| m.has_focus(input_id)) && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
        ui.add_space(4.0);
        ui.add(
            egui::TextEdit::multiline(&mut self.input)
                .id(input_id)
                .font(egui::TextStyle::Monospace)
                .hint_text("Commands")
                .desired_rows(4)
                .desired_width(f32::INFINITY),
        );
        ui.horizontal(|ui| {
            let ready = !self.input.trim().is_empty();
            if ui.add_enabled(ready, egui::Button::new("Run")).on_hover_text("Ctrl+Enter").clicked() || (submit && ready) {
                self.run(ui.ctx(), server);
            }
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (index, run) in self.runs.iter().enumerate() {
                run_view(ui, run, index == 0);
            }
        });
    }

    fn run(&mut self, ctx: &egui::Context, server: &Server) {
        match command_for(server, self.input.trim_end()) {
            Ok((command, launch)) => {
                let serial = self.next_serial;
                self.next_serial += 1;
                let block = std::mem::take(&mut self.input);
                self.runs.insert(0, Run::start(serial, command, block, launch, ctx));
                self.runs.truncate(HISTORY);
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }
}

fn run_view(ui: &mut egui::Ui, run: &Run, newest: bool) {
    let first_line: String = run.block.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().chars().take(80).collect();
    let status = match &run.status {
        Status::Running => "running".to_string(),
        Status::Exited(Some(code)) => format!("exit {code}"),
        Status::Exited(None) => "stopped".into(),
        Status::Failed(_) => "failed".into(),
    };
    egui::CollapsingHeader::new(format!("{status}  {first_line}")).id_salt(run.serial).default_open(newest).show(ui, |ui| {
        ui.horizontal(|ui| {
            if ui.small_button("Copy").clicked() {
                ui.ctx().copy_text(run.output.clone());
            }
            if let Some(path) = &run.path {
                if ui.small_button("Copy path").clicked() {
                    ui.ctx().copy_text(path.to_string_lossy().into_owned());
                }
            }
            if run.running() && ui.small_button("Stop").clicked() {
                run.stop.store(true, Ordering::Relaxed);
            }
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_locally(block: &str) -> (Run, String) {
        let ctx = egui::Context::default();
        let mut command = Command::new("sh");
        command.arg("-c").arg(remote_command(block));
        let mut run = Run::start(0, command, block.into(), (), &ctx);
        while !run.poll() {
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = run.output.clone();
        (run, output)
    }

    #[test]
    fn several_commands_with_pipes_and_a_heredoc_run_as_pasted() {
        let (run, output) = run_locally("echo one\nprintf 'a\\nb\\n' | sort -r\ncat <<'EOF'\nquoted $HOME\nEOF\n");
        assert_eq!(output, "one\nb\na\nquoted $HOME\n");
        assert_eq!(run.status, Status::Exited(Some(0)));
    }

    #[test]
    fn stderr_lands_in_order_with_stdout_and_the_exit_code_is_kept() {
        let (run, output) = run_locally("echo before\necho oops >&2\necho after\nexit 3");
        assert_eq!(output, "before\noops\nafter\n");
        assert_eq!(run.status, Status::Exited(Some(3)));
    }

    #[test]
    fn a_command_reading_stdin_cannot_swallow_the_rest_of_the_block() {
        let (_, output) = run_locally("cat >/dev/null\necho still here");
        assert_eq!(output, "still here\n");
    }

    #[test]
    fn quotes_and_non_ascii_survive_the_trip() {
        let (_, output) = run_locally("echo \"it's \\\"fine\\\" — ünï\"");
        assert_eq!(output, "it's \"fine\" — ünï\n");
    }

    #[test]
    fn a_missing_program_fails_the_run_instead_of_hanging() {
        let ctx = egui::Context::default();
        let mut run = Run::start(0, Command::new("/nonexistent/ssh"), String::new(), (), &ctx);
        while !run.poll() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(run.status, Status::Failed(_)));
    }

    #[test]
    fn stopping_ends_a_run_that_would_never_finish() {
        let ctx = egui::Context::default();
        let mut command = Command::new("sleep");
        command.arg("30");
        let mut run = Run::start(0, command, String::new(), (), &ctx);
        run.stop.store(true, Ordering::Relaxed);
        while !run.poll() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(run.status, Status::Exited(None));
    }

    #[test]
    fn output_past_the_cap_is_cut_with_a_marker() {
        let (tx, events) = mpsc::channel();
        drop(tx);
        let mut run = Run {
            serial: 0,
            block: String::new(),
            output: String::new(),
            truncated: false,
            status: Status::Running,
            path: None,
            stop: Arc::default(),
            events,
        };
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
    fn server_options_come_before_the_host_and_the_block_after_it() {
        let server = Server { name: "web".into(), host: "10.0.0.5".into(), user: "deploy".into(), ..Server::default() };
        let (command, _launch) = command_for(&server, "uptime").unwrap();
        let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let host = args.iter().position(|a| a == "deploy@10.0.0.5").unwrap();
        assert!(args.iter().position(|a| a == "ControlMaster=auto").unwrap() < host);
        assert_eq!(host, args.len() - 2);
        assert!(args.last().unwrap().contains("base64 -d"));
    }
}
