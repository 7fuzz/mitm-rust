//! Turns a stored server into an `ssh` command line. Guards live as long as the `Launch`, so the owner keeps it
//! next to the session.
use super::keyfile::KeyFile;
use super::store::Server;
use dbviewer_core::{Askpass, SECRET_ENV};

pub struct Launch {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    _key: Option<KeyFile>,
    _askpass: Option<Askpass>,
}

pub fn prepare(server: &Server, askpass_tag: u16) -> Result<Launch, String> {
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
}
