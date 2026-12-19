//! Port forwards saved with a server. The local port is the user's choice and never moved, so a dashboard keeps its
//! address between runs.
use serde::{Deserialize, Serialize};

use super::store::Server;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scheme {
    #[default]
    None,
    Http,
    Https,
}

impl Scheme {
    pub const ALL: [Scheme; 3] = [Scheme::None, Scheme::Http, Scheme::Https];

    pub fn label(self) -> &'static str {
        match self {
            Scheme::None => "none",
            Scheme::Http => "http",
            Scheme::Https => "https",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tunnel {
    pub name: String,
    pub local_port: u16,
    #[serde(default = "loopback")]
    pub remote_host: String,
    pub remote_port: u16,
    #[serde(default)]
    pub scheme: Scheme,
}

fn loopback() -> String {
    "127.0.0.1".into()
}

impl Default for Tunnel {
    fn default() -> Self {
        Self { name: String::new(), local_port: 0, remote_host: loopback(), remote_port: 0, scheme: Scheme::None }
    }
}

impl Tunnel {
    pub fn forward(&self) -> String {
        format!("127.0.0.1:{}:{}:{}", self.local_port, self.remote_host, self.remote_port)
    }

    pub fn url(&self) -> Option<String> {
        match self.scheme {
            Scheme::None => None,
            scheme => Some(format!("{}://localhost:{}", scheme.label(), self.local_port)),
        }
    }
}

pub fn to_json(tunnels: &[Tunnel]) -> String {
    if tunnels.is_empty() {
        return String::new();
    }
    serde_json::to_string(tunnels).unwrap_or_default()
}

pub fn from_json(text: &str) -> Vec<Tunnel> {
    serde_json::from_str(text).unwrap_or_default()
}

/// Why `server`'s tunnels can't be saved next to `others`, if they can't.
pub fn validate(server: &Server, others: &[Server]) -> Result<(), String> {
    for (index, tunnel) in server.tunnels.iter().enumerate() {
        if tunnel.name.trim().is_empty() {
            return Err("A tunnel needs a name".into());
        }
        if tunnel.local_port == 0 || tunnel.remote_port == 0 {
            return Err(format!("Tunnel \"{}\" needs a local and a remote port", tunnel.name));
        }
        if tunnel.remote_host.trim().is_empty() {
            return Err(format!("Tunnel \"{}\" needs a remote host", tunnel.name));
        }
        let own = server.tunnels.iter().enumerate().filter(|(i, _)| *i != index).map(|(_, t)| (server.name.as_str(), t));
        let elsewhere = others.iter().filter(|s| !s.name.eq_ignore_ascii_case(&server.name)).flat_map(|s| s.tunnels.iter().map(move |t| (s.name.as_str(), t)));
        if let Some((owner, _)) = own.chain(elsewhere).find(|(_, t)| t.local_port == tunnel.local_port) {
            return Err(format!("Local port {} is already used by a tunnel on {owner}", tunnel.local_port));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tunnel(name: &str, local: u16) -> Tunnel {
        Tunnel { name: name.into(), local_port: local, remote_port: 9443, scheme: Scheme::Https, ..Tunnel::default() }
    }

    fn server(name: &str, tunnels: Vec<Tunnel>) -> Server {
        Server { name: name.into(), host: "h".into(), tunnels, ..Server::default() }
    }

    #[test]
    fn forward_and_url_use_loopback_and_localhost() {
        let t = tunnel("portainer", 9443);
        assert_eq!(t.forward(), "127.0.0.1:9443:127.0.0.1:9443");
        assert_eq!(t.url().as_deref(), Some("https://localhost:9443"));
        assert_eq!(Tunnel { scheme: Scheme::None, ..t }.url(), None);
    }

    #[test]
    fn json_round_trips_and_garbage_means_none() {
        let list = vec![tunnel("a", 1000), Tunnel { scheme: Scheme::Http, ..tunnel("b", 1001) }];
        assert_eq!(from_json(&to_json(&list)), list);
        assert_eq!(to_json(&[]), "");
        assert!(from_json("not json").is_empty());
    }

    #[test]
    fn saved_tunnels_from_before_auto_start_was_removed_still_load() {
        let parsed = from_json(r#"[{"name":"m","local_port":9001,"remote_port":9001,"auto_start":true}]"#);
        assert_eq!(parsed.len(), 1);
    }

    #[test]
    fn a_missing_remote_host_defaults_to_loopback() {
        let parsed = from_json(r#"[{"name":"m","local_port":9001,"remote_port":9001}]"#);
        assert_eq!(parsed[0].remote_host, "127.0.0.1");
    }

    #[test]
    fn local_ports_must_be_unique_across_servers_but_not_against_the_same_server_being_edited() {
        let other = server("web", vec![tunnel("minio", 9001)]);
        let edited = server("db", vec![tunnel("portainer", 9001)]);
        assert!(validate(&edited, std::slice::from_ref(&other)).unwrap_err().contains("web"));
        assert!(validate(&server("web", vec![tunnel("minio", 9001)]), std::slice::from_ref(&other)).is_ok());
        assert!(validate(&server("db", vec![tunnel("a", 5), tunnel("b", 5)]), &[]).is_err());
    }

    #[test]
    fn incomplete_tunnels_are_refused() {
        assert!(validate(&server("s", vec![Tunnel { name: " ".into(), ..tunnel("x", 1) }]), &[]).is_err());
        assert!(validate(&server("s", vec![Tunnel { local_port: 0, ..tunnel("x", 1) }]), &[]).is_err());
    }
}
