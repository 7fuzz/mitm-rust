//! A private `ssh-agent` that holds only the keys picked for forwarding, so a server that pulls from a repo can use that
//! key without it ever being stored there, and without the login key or the user's own agent being exposed.
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use dbviewer_core::SECRET_ENV;

use super::keyfile::KeyFile;
use super::store::Key;

static AGENT: Mutex<Option<KeyAgent>> = Mutex::new(None);
const START_WAIT: Duration = Duration::from_secs(3);
const ADD_WAIT: Duration = Duration::from_secs(20);

struct KeyAgent {
    child: Child,
    socket: PathBuf,
    loaded: HashMap<String, u64>,
}

/// The socket of the app's agent, with `key` loaded in it. Started on first use.
pub fn socket_for(key: &Key) -> Result<PathBuf, String> {
    let mut slot = AGENT.lock().unwrap();
    if slot.as_mut().is_some_and(|a| !a.alive()) {
        *slot = None;
    }
    if slot.is_none() {
        *slot = Some(KeyAgent::start()?);
    }
    slot.as_mut().expect("agent started").ensure(key)
}

/// Stops the agent and forgets every key in it.
pub fn shutdown() {
    AGENT.lock().unwrap().take();
}

fn fingerprint(key: &Key) -> u64 {
    let mut hasher = DefaultHasher::new();
    (&key.key_path, &key.private_key, &key.passphrase).hash(&mut hasher);
    hasher.finish()
}

impl KeyAgent {
    fn start() -> Result<Self, String> {
        let dir = super::run::runtime_dir();
        if let Some(parent) = dir.parent().filter(|_| std::env::var_os("XDG_RUNTIME_DIR").is_none()) {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        super::run::private_dir(&dir)?;
        let socket = dir.join(format!("agent-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let child = Command::new("ssh-agent")
            .arg("-D")
            .arg("-a")
            .arg(&socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Starting ssh-agent: {e}"))?;
        let agent = Self { child, socket, loaded: HashMap::new() };
        let started = Instant::now();
        while !agent.socket.exists() {
            if started.elapsed() > START_WAIT {
                return Err("ssh-agent did not come up".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(agent)
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command.env("SSH_AUTH_SOCK", &self.socket).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        command
    }

    fn ensure(&mut self, key: &Key) -> Result<PathBuf, String> {
        let print = fingerprint(key);
        if self.loaded.get(&key.name) != Some(&print) {
            if self.loaded.contains_key(&key.name) {
                let _ = self.command("ssh-add").arg("-D").status();
                self.loaded.clear();
            }
            self.add(key).map_err(|e| format!("Forward key \"{}\": {e}", key.name))?;
            self.loaded.insert(key.name.clone(), print);
        }
        Ok(self.socket.clone())
    }

    fn add(&self, key: &Key) -> Result<(), String> {
        let file = if key.key_path.is_empty() { Some(KeyFile::write(&key.private_key)?) } else { None };
        let path = match &file {
            Some(file) => file.path().to_path_buf(),
            None => expand_home(&key.key_path),
        };
        if key.key_path.is_empty() && key.private_key.is_empty() {
            return Err("it has no key file or key".into());
        }
        let askpass = OneShotAskpass::create()?;
        let mut child = self
            .command("ssh-add")
            .arg(&path)
            .env("SSH_ASKPASS", askpass.script())
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(SECRET_ENV, &key.passphrase)
            .spawn()
            .map_err(|e| format!("starting ssh-add: {e}"))?;
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                break status;
            }
            if started.elapsed() > ADD_WAIT {
                let _ = child.kill();
                let _ = child.wait();
                return Err("ssh-add did not finish".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if status.success() {
            return Ok(());
        }
        let mut message = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut stderr, &mut message);
        }
        Err(message.lines().last().unwrap_or("ssh-add failed").trim().to_string())
    }
}

/// Answers the passphrase once and refuses after that: with a wrong passphrase `ssh-add` asks again and again, and
/// would spin forever on the same answer.
struct OneShotAskpass {
    dir: PathBuf,
}

impl OneShotAskpass {
    fn create() -> Result<Self, String> {
        let dir = std::env::temp_dir().join(format!("mitm-askpass-{}-{}", std::process::id(), uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).map_err(|e| format!("Creating askpass directory: {e}"))?;
        std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)).map_err(|e| e.to_string())?;
        let script = format!("#!/bin/sh\nif [ -e \"$0.used\" ]; then exit 1; fi\n: > \"$0.used\"\nprintf '%s\\n' \"${SECRET_ENV}\"\n");
        let path = dir.join("askpass");
        std::fs::write(&path, script).map_err(|e| e.to_string())?;
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o700)).map_err(|e| e.to_string())?;
        Ok(Self { dir })
    }

    fn script(&self) -> PathBuf {
        self.dir.join("askpass")
    }
}

impl Drop for OneShotAskpass {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

impl Drop for KeyAgent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.socket);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generate(dir: &std::path::Path, name: &str, passphrase: &str) -> PathBuf {
        let path = dir.join(name);
        let status = Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", passphrase, "-C", name, "-f"]).arg(&path).status().unwrap();
        assert!(status.success());
        path
    }

    fn listed(agent: &KeyAgent) -> String {
        let output = agent.command("ssh-add").arg("-l").stdout(Stdio::piped()).output().unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mitm-keyagent-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn key(name: &str, path: &std::path::Path, passphrase: &str) -> Key {
        Key { name: name.into(), key_path: path.to_string_lossy().into_owned(), private_key: String::new(), passphrase: passphrase.into() }
    }

    fn agent_in(dir: &std::path::Path) -> KeyAgent {
        let socket = dir.join("a.sock");
        let child = Command::new("ssh-agent").args(["-D", "-a"]).arg(&socket).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        KeyAgent { child, socket, loaded: HashMap::new() }
    }

    #[test]
    fn a_passphrase_protected_key_is_loaded_with_the_saved_passphrase() {
        let dir = temp_dir();
        let path = generate(&dir, "pull", "s3cret");
        let mut agent = agent_in(&dir);
        agent.ensure(&key("pull", &path, "s3cret")).unwrap();
        assert!(listed(&agent).contains("pull"));
        drop(agent);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_wrong_passphrase_is_reported_with_the_key_name_and_loads_nothing() {
        let dir = temp_dir();
        let path = generate(&dir, "pull", "s3cret");
        let mut agent = agent_in(&dir);
        let error = agent.ensure(&key("pull", &path, "nope")).unwrap_err();
        assert!(error.starts_with("Forward key \"pull\":"), "{error}");
        assert!(!listed(&agent).contains("pull"));
        drop(agent);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_unchanged_key_is_loaded_once_and_a_changed_one_replaces_the_old() {
        let dir = temp_dir();
        let (first, second) = (generate(&dir, "one", ""), generate(&dir, "two", ""));
        let mut agent = agent_in(&dir);
        agent.ensure(&key("pull", &first, "")).unwrap();
        agent.ensure(&key("pull", &first, "")).unwrap();
        assert_eq!(listed(&agent).lines().count(), 1);
        agent.ensure(&key("pull", &second, "")).unwrap();
        let after = listed(&agent);
        assert!(after.contains("two") && !after.contains("one"), "{after}");
        drop(agent);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_pasted_key_is_loaded_through_a_temporary_file() {
        let dir = temp_dir();
        let path = generate(&dir, "pasted", "");
        let pasted = Key { name: "pasted".into(), private_key: std::fs::read_to_string(&path).unwrap(), ..Key::default() };
        let mut agent = agent_in(&dir);
        agent.ensure(&pasted).unwrap();
        assert!(listed(&agent).contains("pasted"));
        drop(agent);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dropping_the_agent_kills_it_and_removes_the_socket() {
        let dir = temp_dir();
        let agent = agent_in(&dir);
        let socket = agent.socket.clone();
        drop(agent);
        assert!(!socket.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
