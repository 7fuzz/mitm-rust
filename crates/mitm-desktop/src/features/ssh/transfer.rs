//! Copies files with `scp` over the connection the run shell already holds. Nothing here can open a connection: the
//! copy is refused unless the control socket answers, and `ProxyCommand=false` makes a copy that would have to dial
//! the server fail instead.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use mitm_core::agent_control::host::{Direction, Transfer, Transferred};

use super::run::NOT_CONNECTED;
use super::store::Server;

const POLL_EVERY: Duration = Duration::from_millis(50);
const ERROR_TAIL: usize = 400;

/// Where a run shell connected, kept with the shell so a later edit of the server cannot point a copy elsewhere.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    destination: String,
    port: Option<u16>,
    control_dir: PathBuf,
    server: String,
}

impl Target {
    pub fn of(server: &Server, control_dir: &Path) -> Self {
        let destination = if server.user.is_empty() { server.host.clone() } else { format!("{}@{}", server.user, server.host) };
        Self { destination, port: server.port, control_dir: control_dir.to_path_buf(), server: server.name.clone() }
    }

    pub(super) fn reuse_options(&self) -> Vec<String> {
        let path = format!("ControlPath={}/%C", self.control_dir.display());
        ["-o", "ControlMaster=no", "-o", &path, "-o", "ProxyCommand=false", "-o", "BatchMode=yes"].map(String::from).into()
    }

    pub(super) fn check_args(&self) -> Vec<String> {
        let path = format!("ControlPath={}/%C", self.control_dir.display());
        let mut args = vec!["-O".to_string(), "check".into(), "-o".into(), path, "-o".into(), "BatchMode=yes".into()];
        args.extend(self.port.iter().flat_map(|p| ["-p".to_string(), p.to_string()]));
        args.push(self.destination.clone());
        args
    }

    /// `ssh -O <operation>` on the open connection: `forward` and `cancel` add and drop a `-L` while it runs.
    pub(super) fn forward_args(&self, operation: &str, spec: &str) -> Vec<String> {
        let mut args = vec!["-O".to_string(), operation.into()];
        args.extend(self.reuse_options());
        args.extend(self.port.iter().flat_map(|p| ["-p".to_string(), p.to_string()]));
        args.extend(["-L".into(), spec.into(), self.destination.clone()]);
        args
    }

    fn scp_args(&self, recursive: bool, from: &str, to: &str) -> Vec<String> {
        let mut args = vec!["-q".to_string()];
        args.extend(self.reuse_options());
        args.extend(self.port.iter().flat_map(|p| ["-P".to_string(), p.to_string()]));
        if recursive {
            args.push("-r".into());
        }
        args.extend(["--".into(), from.into(), to.into()]);
        args
    }

    fn remote(&self, path: &str) -> String {
        format!("{}:{path}", self.destination)
    }
}

#[derive(Clone)]
pub struct Tools {
    pub ssh: String,
    pub scp: String,
    pub downloads: PathBuf,
}

impl Default for Tools {
    fn default() -> Self {
        let downloads = std::env::var_os("HOME").map_or_else(std::env::temp_dir, |home| PathBuf::from(home).join("Downloads")).join("mitm");
        Self { ssh: "ssh".into(), scp: "scp".into(), downloads }
    }
}

/// Where downloads land: a new folder per copy, so a file never replaces another and an agent cannot pick the place.
fn download_folder(target: &Target, root: &Path) -> Result<PathBuf, String> {
    let server: String = target.server.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let folder = root.join(server).join(chrono::Local::now().format("%Y%m%d-%H%M%S-%3f").to_string());
    std::fs::create_dir_all(&folder).map_err(|e| format!("Creating {}: {e}", folder.display()))?;
    Ok(folder)
}

pub fn copy(target: &Target, transfer: &Transfer, timeout: Duration, tools: &Tools) -> Result<Transferred, Error> {
    let alive = Command::new(&tools.ssh).args(target.check_args()).stdin(Stdio::null()).stdout(Stdio::null()).output();
    match alive {
        Ok(out) if out.status.success() => {}
        Ok(out) => return Err(Error::NotConnected(tail(String::from_utf8_lossy(&out.stderr).trim()))),
        Err(e) => return Err(Error::NotConnected(e.to_string())),
    }
    match transfer.direction {
        Direction::Upload => {
            let local = std::path::absolute(&transfer.local).map_err(|e| Error::Failed(e.to_string()))?;
            if !local.exists() {
                return Err(Error::Failed(format!("{} does not exist", local.display())));
            }
            let recursive = transfer.recursive || local.is_dir();
            run_scp(tools, target.scp_args(recursive, &local.to_string_lossy(), &target.remote(&transfer.remote)), timeout)?;
            Ok(Transferred { local: local.to_string_lossy().into_owned(), remote: transfer.remote.clone() })
        }
        Direction::Download => {
            let folder = download_folder(target, &tools.downloads).map_err(Error::Failed)?;
            let to = format!("{}/", folder.display());
            run_scp(tools, target.scp_args(transfer.recursive, &target.remote(&transfer.remote), &to), timeout)?;
            let landed = std::fs::read_dir(&folder).ok().and_then(|mut entries| entries.next()).and_then(Result::ok).map(|e| e.path());
            Ok(Transferred { local: landed.unwrap_or(folder).to_string_lossy().into_owned(), remote: transfer.remote.clone() })
        }
    }
}

pub enum Error {
    NotConnected(String),
    TimedOut,
    Failed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConnected(why) => write!(f, "{NOT_CONNECTED} ({why})"),
            Self::TimedOut => f.write_str("The copy did not finish in time"),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

fn run_scp(tools: &Tools, args: Vec<String>, timeout: Duration) -> Result<(), Error> {
    let mut child = Command::new(&tools.scp).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| Error::Failed(format!("scp: {e}")))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().map_err(|e| Error::Failed(e.to_string()))? {
            Some(status) if status.success() => return Ok(()),
            Some(_) => {
                let mut message = String::new();
                if let Some(mut pipe) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut pipe, &mut message);
                }
                return Err(Error::Failed(tail(message.trim())));
            }
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::TimedOut);
            }
            None => std::thread::sleep(POLL_EVERY),
        }
    }
}

fn tail(message: &str) -> String {
    if message.is_empty() {
        return "scp failed".into();
    }
    let start = message.char_indices().rev().nth(ERROR_TAIL).map_or(0, |(i, _)| i);
    message[start..].to_string()
}

#[cfg(test)]
mod tests;
