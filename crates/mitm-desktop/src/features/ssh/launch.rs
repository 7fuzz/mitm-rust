//! Turns a stored server into an `ssh` command line. Guards live as long as the `Launch`, so the owner keeps it
//! next to the session.
use super::keyfile::KeyFile;
use super::store::{Forward, Server};
use dbviewer_core::{Askpass, SECRET_ENV};

pub struct Launch {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    _key: Option<KeyFile>,
    _askpass: Option<Askpass>,
}

/// Probes get their own tags, since helper files are named by tag and probes can overlap (tests run in parallel).
static PROBE_TAG: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(40_000);

/// Whether the server's key opens with `passphrase`, checked with `ssh-keygen` so the answer can be asked for in the
/// UI instead of the terminal. Servers without a key, or a machine without `ssh-keygen`, count as fine: ssh then
/// prompts for itself.
pub fn key_opens_with(server: &Server, passphrase: &str) -> bool {
    let server = &server.login();
    let mut _guard = None;
    let path = if !server.key_path.is_empty() {
        expand_home(&server.key_path, std::env::var_os("HOME"))
    } else if !server.private_key.is_empty() {
        let Ok(file) = KeyFile::write(&server.private_key) else { return true };
        let path = file.path().to_path_buf();
        _guard = Some(file);
        path
    } else {
        return true;
    };
    let mut command = std::process::Command::new("ssh-keygen");
    command.args(["-y", "-f"]).arg(&path).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let _askpass = if passphrase.is_empty() {
        command.args(["-P", ""]);
        None
    } else {
        let Ok(askpass) = Askpass::create(PROBE_TAG.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) else { return true };
        command
            .env("SSH_ASKPASS", &askpass.path)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(SECRET_ENV, passphrase);
        Some(askpass)
    };
    match command.status() {
        Ok(status) => status.success(),
        Err(_) => true,
    }
}

fn expand_home(path: &str, home: Option<std::ffi::OsString>) -> std::path::PathBuf {
    match (path.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => std::path::PathBuf::from(home).join(rest),
        _ => std::path::PathBuf::from(path),
    }
}

pub fn prepare(server: &Server, askpass_tag: u16) -> Result<Launch, String> {
    prepare_with(server, askpass_tag, false)
}

/// Like `prepare`, and the server's key forwarding applies when it is switched on.
pub fn prepare_forwarding(server: &Server, askpass_tag: u16) -> Result<Launch, String> {
    prepare_with(server, askpass_tag, true)
}

/// `ForwardAgent` takes a socket path, so the app's agent is forwarded while the login still uses whatever agent and
/// key it did before.
fn forward_option(server: &Server) -> Result<Option<String>, String> {
    match server.forward {
        Forward::Off => Ok(None),
        Forward::System => Ok(Some("ForwardAgent=yes".into())),
        Forward::App => {
            let key = server.forward_material.as_ref().ok_or_else(|| format!("Forward key \"{}\" does not exist", server.forward_key))?;
            Ok(Some(format!("ForwardAgent={}", super::keyagent::socket_for(key)?.display())))
        }
    }
}

fn prepare_with(server: &Server, askpass_tag: u16, forward: bool) -> Result<Launch, String> {
    let server = &server.login();
    let key = if server.key_path.is_empty() && !server.private_key.is_empty() {
        Some(KeyFile::write(&server.private_key)?)
    } else {
        None
    };
    let identity = match &key {
        Some(key) => Some(key.path().to_string_lossy().into_owned()),
        None => Some(server.key_path.clone()).filter(|p| !p.is_empty()),
    };

    let mut args: Vec<String> = ["-o", "StrictHostKeyChecking=accept-new", "-o", "ServerAliveInterval=30"]
        .map(String::from)
        .into();
    if let Some(port) = server.port {
        args.extend(["-p".into(), port.to_string()]);
    }
    if let Some(identity) = identity {
        args.extend(["-i".into(), identity, "-o".into(), "IdentitiesOnly=yes".into()]);
    }
    if let Some(option) = forward.then(|| forward_option(server)).transpose()?.flatten() {
        args.extend(["-o".into(), option]);
    }
    args.push(if server.user.is_empty() { server.host.clone() } else { format!("{}@{}", server.user, server.host) });

    let mut env = Vec::new();
    let askpass = if server.passphrase.is_empty() {
        None
    } else {
        let askpass = Askpass::create(askpass_tag).map_err(|e| e.to_string())?;
        env.push(("SSH_ASKPASS".into(), askpass.path.to_string_lossy().into_owned()));
        env.push(("SSH_ASKPASS_REQUIRE".into(), "force".into()));
        env.push((SECRET_ENV.into(), server.passphrase.clone()));
        Some(askpass)
    };
    Ok(Launch { args, env, _key: key, _askpass: askpass })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        Server { name: "web".into(), host: "10.0.0.5".into(), ..Server::default() }
    }

    fn has_pair(args: &[String], a: &str, b: &str) -> bool {
        args.windows(2).any(|w| w[0] == a && w[1] == b)
    }

    #[test]
    fn plain_server_connects_with_user_host_and_port() {
        let server = Server { user: "deploy".into(), port: Some(2222), ..server() };
        let launch = prepare(&server, 1).unwrap();
        assert_eq!(launch.args.last().unwrap(), "deploy@10.0.0.5");
        assert!(has_pair(&launch.args, "-p", "2222"));
        assert!(!launch.args.contains(&"-i".to_string()));
        assert!(launch.env.is_empty());
    }

    #[test]
    fn key_path_is_used_directly_and_wins_over_stored_material() {
        let server = Server { key_path: "/k/id".into(), private_key: "KEY".into(), ..server() };
        let launch = prepare(&server, 1).unwrap();
        assert!(has_pair(&launch.args, "-i", "/k/id"));
        assert!(launch.args.contains(&"IdentitiesOnly=yes".to_string()));
        assert!(launch._key.is_none());
    }

    #[test]
    fn stored_key_goes_through_a_temp_file_that_dies_with_the_launch() {
        let server = Server { private_key: "KEY".into(), ..server() };
        let launch = prepare(&server, 1).unwrap();
        let index = launch.args.iter().position(|a| a == "-i").unwrap();
        let path = std::path::PathBuf::from(&launch.args[index + 1]);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "KEY\n");
        drop(launch);
        assert!(!path.exists());
    }

    #[test]
    fn forwarding_is_added_only_where_asked_for_and_only_when_switched_on() {
        let system = Server { forward: Forward::System, ..server() };
        assert!(has_pair(&prepare_forwarding(&system, 1).unwrap().args, "-o", "ForwardAgent=yes"));
        assert!(!prepare(&system, 1).unwrap().args.iter().any(|a| a.starts_with("ForwardAgent")));
        assert!(!prepare_forwarding(&server(), 1).unwrap().args.iter().any(|a| a.starts_with("ForwardAgent")));
        assert_eq!(prepare_forwarding(&system, 1).unwrap().args.last().unwrap(), "10.0.0.5");
    }

    #[test]
    fn an_app_key_that_does_not_exist_stops_the_launch_with_its_name() {
        let app = Server { forward: Forward::App, forward_key: "dev-pull".into(), ..server() };
        let error = prepare_forwarding(&app, 1).err().unwrap();
        assert!(error.contains("dev-pull"), "{error}");
        assert!(prepare(&app, 1).is_ok());
    }

    #[test]
    fn passphrase_travels_by_environment_never_by_argument() {
        let server = Server { passphrase: "hunter2".into(), ..server() };
        let launch = prepare(&server, 2).unwrap();
        assert!(launch.args.iter().all(|a| !a.contains("hunter2")));
        assert!(launch.env.contains(&(SECRET_ENV.to_string(), "hunter2".to_string())));
        assert!(launch.env.contains(&("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string())));
        let helper = launch.env.iter().find(|(k, _)| k == "SSH_ASKPASS").unwrap().1.clone();
        assert!(std::path::Path::new(&helper).exists());
        drop(launch);
        assert!(!std::path::Path::new(&helper).exists());
    }

    fn ssh_keygen_available() -> bool {
        std::process::Command::new("ssh-keygen").arg("-?").output().is_ok()
    }

    fn generate_key(passphrase: &str) -> (std::path::PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("mitm-ssh-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("id");
        let status = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", passphrase, "-f"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let text = std::fs::read_to_string(&path).unwrap();
        (dir, text)
    }

    #[test]
    fn encrypted_keys_open_only_with_the_right_passphrase() {
        if !ssh_keygen_available() {
            return;
        }
        let (dir, text) = generate_key("hunter2");
        for server in [
            Server { key_path: dir.join("id").to_string_lossy().into_owned(), ..server() },
            Server { private_key: text, ..server() },
        ] {
            assert!(!key_opens_with(&server, ""));
            assert!(!key_opens_with(&server, "wrong"));
            assert!(key_opens_with(&server, "hunter2"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unencrypted_keys_and_keyless_servers_need_no_passphrase() {
        assert!(key_opens_with(&server(), ""));
        if !ssh_keygen_available() {
            return;
        }
        let (dir, _) = generate_key("");
        let server = Server { key_path: dir.join("id").to_string_lossy().into_owned(), ..server() };
        assert!(key_opens_with(&server, ""));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn leading_tilde_expands_to_home() {
        let home = || Some(std::ffi::OsString::from("/home/x"));
        assert_eq!(expand_home("~/.ssh/id", home()), std::path::PathBuf::from("/home/x/.ssh/id"));
        assert_eq!(expand_home("/abs/id", home()), std::path::PathBuf::from("/abs/id"));
    }
}
