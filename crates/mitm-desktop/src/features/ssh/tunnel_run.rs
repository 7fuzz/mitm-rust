//! Keeps each started tunnel alive with its own `ssh -N -L`, one thread per tunnel. A tunnel that drops is retried with
//! a growing pause until it is stopped; a taken local port is reported instead of moved.
use std::collections::HashMap;
use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::launch;
use super::store::Server;
use super::tunnel::Tunnel;

const POLL: Duration = Duration::from_millis(150);
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LONGEST_RETRY: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connecting,
    Up,
    Failed(String),
}

struct Running {
    spec: Tunnel,
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<Status>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub struct Tunnels {
    running: HashMap<(String, String), Running>,
    program: String,
}

impl Default for Tunnels {
    fn default() -> Self {
        Self { running: HashMap::new(), program: "ssh".into() }
    }
}

fn key(server: &str, tunnel: &str) -> (String, String) {
    (server.to_lowercase(), tunnel.to_lowercase())
}

impl Tunnels {
    #[cfg(test)]
    fn with_program(program: String) -> Self {
        Self { running: HashMap::new(), program }
    }

    pub fn status(&self, server: &str, tunnel: &str) -> Option<Status> {
        self.running.get(&key(server, tunnel)).map(|r| r.status.lock().unwrap().clone())
    }

    pub fn start(&mut self, server: &Server, tunnel: &Tunnel, ctx: &egui::Context) {
        let key = key(&server.name, &tunnel.name);
        if self.running.contains_key(&key) {
            return;
        }
        let run = Running { spec: tunnel.clone(), stop: Arc::default(), status: Arc::new(Mutex::new(Status::Connecting)) };
        let worker = Worker { program: self.program.clone(), server: server.clone(), tunnel: tunnel.clone(), stop: run.stop.clone(), status: run.status.clone(), ctx: ctx.clone() };
        std::thread::spawn(move || worker.supervise());
        self.running.insert(key, run);
    }

    pub fn stop(&mut self, server: &str, tunnel: &str) {
        self.running.remove(&key(server, tunnel));
    }

    /// Stops what no longer exists or was edited since it started; the user starts it again with the new settings.
    pub fn reconcile(&mut self, servers: &[Server]) {
        self.running.retain(|(server, name), run| {
            servers.iter().find(|s| s.name.eq_ignore_ascii_case(server)).is_some_and(|s| s.tunnels.iter().any(|t| t.name.eq_ignore_ascii_case(name) && *t == run.spec))
        });
    }
}

struct Worker {
    program: String,
    server: Server,
    tunnel: Tunnel,
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<Status>>,
    ctx: egui::Context,
}

fn next_tag() -> u16 {
    static TAG: AtomicU16 = AtomicU16::new(50_000);
    TAG.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn port_in_use(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err()
}

fn listening(port: u16) -> bool {
    TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_millis(100)).is_ok()
}

/// The server's connection options, then the forward, then `user@host`. Without a saved passphrase ssh must not try
/// to ask on the terminal, so it runs in batch mode and fails with its own message instead.
pub(super) fn forward_args(connection: &[String], tunnel: &Tunnel, has_passphrase: bool) -> Vec<String> {
    let (target, options) = connection.split_last().expect("a launch always ends with the target");
    let mut args = options.to_vec();
    args.extend(["-N", "-T", "-o", "ExitOnForwardFailure=yes", "-o", "LogLevel=ERROR"].map(String::from));
    if !has_passphrase {
        args.extend(["-o".into(), "BatchMode=yes".into()]);
    }
    args.extend(["-L".into(), tunnel.forward(), target.clone()]);
    args
}

impl Worker {
    fn set(&self, status: Status) {
        *self.status.lock().unwrap() = status;
        self.ctx.request_repaint();
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn pause(&self, total: Duration) {
        let mut waited = Duration::ZERO;
        while waited < total && !self.stopped() {
            std::thread::sleep(POLL);
            waited += POLL;
        }
    }

    fn supervise(self) {
        let mut retry = FIRST_RETRY;
        while !self.stopped() {
            self.set(Status::Connecting);
            match self.attempt() {
                Attempt::Stopped => return,
                Attempt::Dropped(reason) => {
                    retry = FIRST_RETRY;
                    self.set(Status::Failed(reason));
                }
                Attempt::Failed(reason) => self.set(Status::Failed(reason)),
            }
            self.pause(retry);
            retry = (retry * 2).min(LONGEST_RETRY);
        }
    }

    fn attempt(&self) -> Attempt {
        if port_in_use(self.tunnel.local_port) {
            return Attempt::Failed(format!("Port {} is in use", self.tunnel.local_port));
        }
        let launch = match launch::prepare(&self.server, next_tag()) {
            Ok(launch) => launch,
            Err(e) => return Attempt::Failed(e),
        };
        let mut command = Command::new(&self.program);
        command.args(forward_args(&launch.args, &self.tunnel, !self.server.login().passphrase.is_empty()));
        command.envs(launch.env.iter().cloned()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => return Attempt::Failed(format!("Starting ssh: {e}")),
        };
        let outcome = self.watch(&mut child);
        let _ = child.kill();
        let _ = child.wait();
        outcome
    }

    fn watch(&self, child: &mut Child) -> Attempt {
        let mut up = false;
        loop {
            if self.stopped() {
                return Attempt::Stopped;
            }
            if let Ok(Some(status)) = child.try_wait() {
                let mut message = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut message);
                }
                let message = message.trim();
                let reason = if message.is_empty() { format!("ssh exited ({status})") } else { message.lines().last().unwrap_or(message).to_string() };
                return if up { Attempt::Dropped(reason) } else { Attempt::Failed(reason) };
            }
            if !up && listening(self.tunnel.local_port) {
                up = true;
                self.set(Status::Up);
            }
            std::thread::sleep(POLL);
        }
    }
}

enum Attempt {
    Stopped,
    /// Was up and then dropped, so the next try starts again from the short pause.
    Dropped(String),
    Failed(String),
}

impl Drop for Tunnels {
    fn drop(&mut self) {
        self.running.clear();
        std::thread::sleep(POLL * 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tunnel(port: u16) -> Tunnel {
        Tunnel { name: "t".into(), local_port: port, remote_port: 9001, ..Tunnel::default() }
    }

    fn free_port() -> u16 {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port()
    }

    fn fake_ssh(body: &str) -> (std::path::PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("mitm-fake-ssh-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ssh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let program = path.to_string_lossy().into_owned();
        (dir, program)
    }

    fn wait_for(tunnels: &Tunnels, matches: impl Fn(&Status) -> bool) -> Option<Status> {
        for _ in 0..60 {
            if let Some(status) = tunnels.status("web", "t").filter(&matches) {
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }

    fn server() -> Server {
        Server { name: "web".into(), host: "h".into(), ..Server::default() }
    }

    #[test]
    fn forward_args_keep_the_target_last_and_batch_mode_follows_the_passphrase() {
        let connection: Vec<String> = ["-p", "22", "me@h"].map(String::from).into();
        let args = forward_args(&connection, &tunnel(9001), false);
        assert_eq!(args.last().unwrap(), "me@h");
        assert!(args.windows(2).any(|w| w[0] == "-L" && w[1] == "127.0.0.1:9001:127.0.0.1:9001"));
        assert!(args.contains(&"BatchMode=yes".to_string()) && args.contains(&"-N".to_string()));
        assert!(!forward_args(&connection, &tunnel(9001), true).contains(&"BatchMode=yes".to_string()));
    }

    #[test]
    fn a_taken_port_is_seen_before_ssh_is_started() {
        let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = held.local_addr().unwrap().port();
        assert!(port_in_use(port) && listening(port));
        drop(held);
        assert!(!port_in_use(port));
    }

    #[test]
    fn ssh_failing_shows_its_last_error_line() {
        let (dir, program) = fake_ssh("echo 'Permission denied (publickey).' >&2\nexit 255");
        let mut tunnels = Tunnels::with_program(program);
        tunnels.start(&server(), &tunnel(free_port()), &egui::Context::default());
        let status = wait_for(&tunnels, |s| matches!(s, Status::Failed(_)));
        assert_eq!(status, Some(Status::Failed("Permission denied (publickey).".into())));
        drop(tunnels);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_port_in_use_fails_without_starting_ssh() {
        let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = held.local_addr().unwrap().port();
        let mut tunnels = Tunnels::with_program("/nonexistent/ssh".into());
        tunnels.start(&server(), &tunnel(port), &egui::Context::default());
        assert_eq!(wait_for(&tunnels, |s| matches!(s, Status::Failed(_))), Some(Status::Failed(format!("Port {port} is in use"))));
    }

    #[test]
    fn stopping_ends_the_ssh_process_and_forgets_the_tunnel() {
        let (dir, program) = fake_ssh("echo $$ > \"$(dirname \"$0\")/pid\"\nexec sleep 30");
        let mut tunnels = Tunnels::with_program(program);
        tunnels.start(&server(), &tunnel(free_port()), &egui::Context::default());
        let pid_file = dir.join("pid");
        for _ in 0..60 {
            if pid_file.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_string();
        assert_eq!(tunnels.status("web", "t"), Some(Status::Connecting));
        tunnels.stop("web", "t");
        assert_eq!(tunnels.status("web", "t"), None);
        let proc = format!("/proc/{pid}");
        for _ in 0..60 {
            if !std::path::Path::new(&proc).exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!std::path::Path::new(&proc).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn editing_or_removing_a_tunnel_stops_it() {
        let mut tunnels = Tunnels::with_program("/nonexistent/ssh".into());
        let mut web = Server { tunnels: vec![tunnel(free_port())], ..server() };
        tunnels.start(&web, &web.tunnels[0].clone(), &egui::Context::default());
        tunnels.reconcile(std::slice::from_ref(&web));
        assert!(tunnels.status("web", "t").is_some());
        web.tunnels[0].remote_port = 1;
        tunnels.reconcile(std::slice::from_ref(&web));
        assert_eq!(tunnels.status("web", "t"), None);
    }
}
