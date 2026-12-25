//! Runs the agent's commands. A worker per tab talks to the tab's remote shell directly, so a command runs as soon as
//! it is asked for, whether or not the window is drawing; the UI only records what ran and shows the dialogs.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mitm_core::agent_control::host::{ExecError, RunOutput, Transfer, Transferred};
use tokio::sync::{mpsc, oneshot};
use zeroize::Zeroize;

use super::host::UiEvent;
use super::run::{mentions_sudo, Run, SharedShell, Status};
use super::store::Server;
use super::transfer::{self, Tools};

const SUDO_ASK_WAIT: Duration = Duration::from_secs(120);
const KILL_GRACE: Duration = Duration::from_secs(5);
const POLL_EVERY: Duration = Duration::from_millis(20);

pub struct TabExec {
    tab: String,
    sudo_password: Mutex<String>,
    shell: SharedShell,
    ctx: egui::Context,
    events: mpsc::UnboundedSender<UiEvent>,
    /// Commands for one tab run one after another; a caller that gives up while waiting its turn never runs.
    gate: tokio::sync::Mutex<()>,
    ended: AtomicBool,
    current: Mutex<Option<String>>,
}

impl TabExec {
    pub fn new(tab: String, server: Server, shell: SharedShell, ctx: egui::Context, events: mpsc::UnboundedSender<UiEvent>) -> Arc<Self> {
        Arc::new(Self { tab, sudo_password: Mutex::new(server.sudo_password.clone()), shell, ctx, events, gate: Default::default(), ended: AtomicBool::new(false), current: Mutex::new(None) })
    }

    pub fn set_ended(&self, ended: bool) {
        self.ended.store(ended, Ordering::Relaxed);
    }

    pub fn set_sudo_password(&self, password: &str) {
        let mut held = self.sudo_password.lock().unwrap();
        if *held != password {
            *held = password.to_string();
        }
    }

    pub fn shell(&self) -> &SharedShell {
        &self.shell
    }

    pub fn current(&self) -> Option<String> {
        self.current.lock().unwrap().clone()
    }

    pub fn can_transfer(&self) -> Result<(), ExecError> {
        match self.shell.target() {
            Some(_) if !self.ended.load(Ordering::Relaxed) => Ok(()),
            _ => Err(ExecError::Failed(super::run::NOT_CONNECTED.into())),
        }
    }

    /// Rides on the connection the user opened; with none open it fails and opens nothing.
    pub async fn transfer(&self, agent: &str, transfer: Transfer, timeout: Duration) -> Result<Transferred, ExecError> {
        if self.ended.load(Ordering::Relaxed) {
            return Err(ExecError::Disconnected("The session ended".into()));
        }
        let target = self.shell.target().ok_or_else(|| ExecError::Failed(super::run::NOT_CONNECTED.into()))?;
        let (log, agent) = (self.shell.transfers().clone(), agent.to_string());
        let copied = tokio::task::spawn_blocking(move || log.copy(&agent, &target, &transfer, timeout, &Tools::default())).await;
        match copied.map_err(|e| ExecError::Failed(e.to_string()))? {
            Ok(done) => Ok(done),
            Err(error @ transfer::Error::NotConnected(_)) => Err(ExecError::Failed(error.to_string())),
            Err(transfer::Error::TimedOut) => Err(ExecError::TimedOut),
            Err(transfer::Error::Failed(why)) => Err(ExecError::Failed(why)),
        }
    }

    pub async fn run(&self, agent: &str, command: &str, timeout: Duration) -> Result<RunOutput, ExecError> {
        let _turn = self.gate.lock().await;
        if self.ended.load(Ordering::Relaxed) {
            return Err(ExecError::Disconnected("The session ended".into()));
        }
        *self.current.lock().unwrap() = Some(command.to_string());
        let result = self.with_sudo(agent, command, timeout).await;
        *self.current.lock().unwrap() = None;
        result
    }

    async fn with_sudo(&self, agent: &str, command: &str, timeout: Duration) -> Result<RunOutput, ExecError> {
        let first = self.attempt(agent, command, None, timeout).await;
        if first != Err(ExecError::SudoNeedsPassword) {
            return first;
        }
        let had_password = self.shell.has_sudo();
        self.shell.forget_sudo();
        if !had_password {
            if let Some(mut saved) = self.saved_password() {
                let result = self.attempt(agent, command, Some(&saved), timeout).await;
                saved.zeroize();
                if result != Err(ExecError::SudoNeedsPassword) {
                    return result;
                }
                self.shell.forget_sudo();
            }
        }
        let Some(mut password) = self.ask_password(command).await else { return Err(ExecError::SudoNeedsPassword) };
        let result = self.attempt(agent, command, Some(&password), timeout).await;
        password.zeroize();
        if result == Err(ExecError::SudoNeedsPassword) {
            self.shell.forget_sudo();
        }
        result
    }

    fn saved_password(&self) -> Option<String> {
        let saved = self.sudo_password.lock().unwrap().clone();
        (!saved.is_empty()).then_some(saved)
    }

    async fn ask_password(&self, command: &str) -> Option<String> {
        let (reply, answer) = oneshot::channel();
        self.events.send(UiEvent::NeedSudo { tab: self.tab.clone(), command: command.to_string(), reply }).ok()?;
        self.ctx.request_repaint();
        tokio::time::timeout(SUDO_ASK_WAIT, answer).await.ok()?.ok()?
    }

    async fn attempt(&self, agent: &str, command: &str, password: Option<&str>, timeout: Duration) -> Result<RunOutput, ExecError> {
        let payload = match password {
            Some(password) => format!("{}\n{command}", sudo_setup(password)),
            None => command.to_string(),
        };
        let (mut run, events) = Run::new(0, command.to_string());
        run.agent = Some(agent.to_string());
        self.shell.submit_existing(&payload, events).map_err(ExecError::Disconnected)?;
        if password.is_some() {
            self.shell.mark_sudo();
        }
        let shell = self.shell.clone();
        let (run, timed_out) = tokio::task::spawn_blocking(move || wait_for(run, &shell, timeout)).await.map_err(|e| ExecError::Disconnected(e.to_string()))?;
        let result = agent_result(&run, timed_out).unwrap_or_else(|| Err(ExecError::Disconnected("The shell did not answer".into())));
        let _ = self.events.send(UiEvent::Ran { tab: self.tab.clone(), run });
        self.ctx.request_repaint();
        result
    }
}

/// Collects a run's output until it ends; past the deadline the shell is killed, which ends the run as stopped.
fn wait_for(mut run: Run, shell: &SharedShell, timeout: Duration) -> (Run, bool) {
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    loop {
        run.poll();
        if !run.running() {
            return (run, timed_out);
        }
        if !timed_out && Instant::now() >= deadline {
            timed_out = true;
            shell.kill();
        } else if timed_out && Instant::now() >= deadline + KILL_GRACE {
            run.status = Status::Failed("The shell did not stop".into());
            return (run, timed_out);
        }
        std::thread::sleep(POLL_EVERY);
    }
}

/// Makes `sudo` read the password from a shell variable, so it never appears in a command line, the history or the
/// output. A `sudo` on PATH (not a function, which only bash children inherit) calls the real one with `-A`, so `sh -c`,
/// scripts and `xargs` get it too and stdin stays the caller's. A leading `-n` is dropped because it would forbid
/// asking. The password sits in the environment of everything run from this shell until it is forgotten.
pub(super) fn sudo_setup(password: &str) -> String {
    let quoted = password.replace('\'', "'\\''");
    let setup = r#"__mitm_sudo_dir=$(mktemp -d)
printf '#!/bin/sh\nprintf "%%s\\n" "$__mitm_sudo_pw"\n' > "$__mitm_sudo_dir/ask"
printf '#!/bin/sh\nif [ "$1" = -n ]; then shift; fi\nexec "%s" -A "$@"\n' "$(command -v sudo)" > "$__mitm_sudo_dir/sudo"
chmod 700 "$__mitm_sudo_dir/ask" "$__mitm_sudo_dir/sudo"
export __mitm_sudo_pw __mitm_sudo_dir SUDO_ASKPASS="$__mitm_sudo_dir/ask" PATH="$__mitm_sudo_dir:$PATH""#;
    format!("__mitm_sudo_pw='{quoted}'\n{setup}")
}



fn agent_result(run: &Run, timed_out: bool) -> Option<Result<RunOutput, ExecError>> {
    match &run.status {
        Status::Running => None,
        Status::Failed(error) => Some(Err(ExecError::Disconnected(error.clone()))),
        Status::Exited(None) if timed_out => Some(Err(ExecError::TimedOut)),
        Status::Exited(None) => Some(Err(ExecError::Disconnected("The shell was stopped".into()))),
        Status::Exited(Some(code)) if (*code != 0 || mentions_sudo(&run.block)) && asks_for_sudo_password(&run.output) => Some(Err(ExecError::SudoNeedsPassword)),
        Status::Exited(code) => Some(Ok(RunOutput { text: strip_ansi(&run.output), exit: *code, truncated: run.truncated })),
    }
}

pub(super) fn asks_for_sudo_password(output: &str) -> bool {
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


#[cfg(test)]
mod tests;
