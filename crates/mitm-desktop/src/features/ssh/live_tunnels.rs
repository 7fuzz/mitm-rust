//! Port forwards on the connection the run shell already holds, added and dropped with `ssh -O forward` / `-O cancel`.
//! The saved tunnels of a server join when the user opens that connection; none of this can open one.
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};

use super::run::SharedShell;
use super::transfer::{Target, Tools};
use super::tunnel::{Scheme, Tunnel};
use super::tunnel_run::port_in_use;

const POLL: Duration = Duration::from_millis(100);
const MASTER_WAIT: Duration = Duration::from_secs(90);

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Opening,
    Up,
    Failed(String),
}

struct Live {
    tunnel: Tunnel,
    default: bool,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
pub struct LiveTunnels {
    items: Vec<Live>,
    target: Option<Target>,
    defaults_done: bool,
    draft: Draft,
    error: Option<String>,
}

struct Draft {
    name: String,
    local: String,
    host: String,
    remote: String,
    scheme: Scheme,
}

impl Default for Draft {
    fn default() -> Self {
        Self { name: String::new(), local: String::new(), host: "127.0.0.1".into(), remote: String::new(), scheme: Scheme::None }
    }
}

impl Draft {
    fn tunnel(&self) -> Result<Tunnel, String> {
        let port = |text: &str| text.trim().parse::<u16>().ok().filter(|p| *p != 0);
        let (Some(local_port), Some(remote_port)) = (port(&self.local), port(&self.remote)) else { return Err("Both ports must be 1-65535".into()) };
        let host = if self.host.trim().is_empty() { "127.0.0.1" } else { self.host.trim() };
        let name = if self.name.trim().is_empty() { format!(":{local_port}") } else { self.name.trim().to_string() };
        Ok(Tunnel { name, local_port, remote_host: host.into(), remote_port, scheme: self.scheme })
    }
}

/// What a forward needs from the outside, so tests can stand in for ssh and for the connection.
#[derive(Clone)]
struct Env {
    tools: Tools,
    alive: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl LiveTunnels {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Called every frame: forwards the server's saved tunnels once per connection, and drops everything when the
    /// connection ended, since the forwards die with it.
    pub fn sync(&mut self, shell: &SharedShell, saved: &[Tunnel], ctx: &egui::Context) {
        let Some(target) = shell.target() else {
            self.forget();
            return;
        };
        self.target = Some(target.clone());
        if !self.defaults_done {
            self.defaults_done = true;
            for tunnel in saved {
                self.open(&target, tunnel.clone(), true, Self::env(shell), ctx);
            }
        }
    }

    fn env(shell: &SharedShell) -> Env {
        let shell = shell.clone();
        Env { tools: Tools::default(), alive: Arc::new(move || shell.connected()) }
    }

    fn open(&mut self, target: &Target, tunnel: Tunnel, default: bool, env: Env, ctx: &egui::Context) {
        if self.items.iter().any(|l| l.tunnel.local_port == tunnel.local_port) {
            self.error = Some(format!("Port {} is already forwarded", tunnel.local_port));
            return;
        }
        let state = Arc::new(Mutex::new(State::Opening));
        self.items.push(Live { tunnel: tunnel.clone(), default, state: state.clone() });
        let (target, ctx) = (target.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = forward(&target, &tunnel, &env);
            *state.lock().unwrap() = result.map_or_else(State::Failed, |()| State::Up);
            ctx.request_repaint();
        });
    }

    fn close(&mut self, index: usize) {
        let live = self.items.remove(index);
        let up = *live.state.lock().unwrap() == State::Up;
        if let (Some(target), true) = (self.target.clone(), up) {
            std::thread::spawn(move || {
                let _ = run(&Tools::default(), target.forward_args("cancel", &live.tunnel.forward()));
            });
        }
    }

    fn forget(&mut self) {
        while !self.items.is_empty() {
            self.close(0);
        }
        self.target = None;
        self.defaults_done = false;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, shell: &SharedShell) {
        let connected = shell.connected();
        let mut add = false;
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.draft.name).hint_text("Name").desired_width(90.0));
            ui.add(egui::TextEdit::singleline(&mut self.draft.local).hint_text("Local port").desired_width(70.0));
            ui.add(egui::TextEdit::singleline(&mut self.draft.host).hint_text("Remote host").desired_width(110.0));
            ui.add(egui::TextEdit::singleline(&mut self.draft.remote).hint_text("Remote port").desired_width(70.0));
            egui::ComboBox::from_id_salt("live_tunnel_scheme").selected_text(self.draft.scheme.label()).width(60.0).show_ui(ui, |ui| {
                for scheme in Scheme::ALL {
                    ui.selectable_value(&mut self.draft.scheme, scheme, scheme.label());
                }
            });
            add = ui.add_enabled(connected, egui::Button::new("Add")).clicked();
        });
        if add {
            match (self.draft.tunnel(), shell.target()) {
                (Ok(tunnel), Some(target)) => {
                    self.error = None;
                    self.open(&target, tunnel, false, Self::env(shell), ui.ctx());
                    self.draft = Draft::default();
                }
                (Err(e), _) => self.error = Some(e),
                (_, None) => self.error = Some(super::run::NOT_CONNECTED.into()),
            }
        }
        if !connected {
            ui.weak("Connect first");
        }
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        ui.separator();
        let mut closing = None;
        for (index, live) in self.items.iter().enumerate() {
            let state = live.state.lock().unwrap().clone();
            ui.horizontal(|ui| {
                ui.label(&live.tunnel.name);
                ui.label(RichText::new(format!(":{} -> {}:{}", live.tunnel.local_port, live.tunnel.remote_host, live.tunnel.remote_port)).weak().small());
                if live.default {
                    ui.label(RichText::new("default").weak().small());
                }
                match &state {
                    State::Opening => drop(ui.spinner()),
                    State::Up => {}
                    State::Failed(reason) => drop(ui.colored_label(ui.visuals().error_fg_color, reason)),
                }
                if let (Some(url), State::Up) = (live.tunnel.url(), &state) {
                    if ui.small_button("Open").clicked() {
                        let _ = crate::util::files::open_external(url);
                    }
                }
                if ui.small_button("Disconnect").clicked() {
                    closing = Some(index);
                }
            });
        }
        if let Some(index) = closing {
            self.close(index);
        }
    }
}

fn run(tools: &Tools, args: Vec<String>) -> Result<(), String> {
    let output = Command::new(&tools.ssh).args(args).stdin(Stdio::null()).stdout(Stdio::null()).output().map_err(|e| format!("ssh: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let message = String::from_utf8_lossy(&output.stderr);
    Err(message.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("ssh failed").trim().to_string())
}

/// Waits for the connection to be up, since the user may still be typing a passphrase, then adds the forward.
fn forward(target: &Target, tunnel: &Tunnel, env: &Env) -> Result<(), String> {
    let deadline = Instant::now() + MASTER_WAIT;
    while run(&env.tools, target.check_args()).is_err() {
        if !(env.alive)() {
            return Err("The connection closed".into());
        }
        if Instant::now() >= deadline {
            return Err("The connection did not come up".into());
        }
        std::thread::sleep(POLL);
    }
    if port_in_use(tunnel.local_port) {
        return Err(format!("Port {} is in use", tunnel.local_port));
    }
    run(&env.tools, target.forward_args("forward", &tunnel.forward()))
}

#[cfg(test)]
mod tests;
