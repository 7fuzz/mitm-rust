//! Servers are credential entries in the `ssh` vault, so their keys and passphrases are encrypted with the rest of
//! the credentials.
use mitm_core::credentials::{self, Credential, Field, FieldKind};
use super::tunnel::{self, Tunnel};
use mitm_core::db::Db;

pub const VAULT: &str = "ssh";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Forward {
    #[default]
    Off,
    System,
    App,
}

impl Forward {
    pub const ALL: [Forward; 3] = [Forward::Off, Forward::System, Forward::App];

    pub fn label(self) -> &'static str {
        match self {
            Forward::Off => "Off",
            Forward::System => "System agent",
            Forward::App => "App key",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Forward::Off => "",
            Forward::System => "system",
            Forward::App => "app",
        }
    }

    fn parse(text: &str) -> Self {
        Self::ALL.into_iter().find(|f| !f.name().is_empty() && f.name() == text).unwrap_or_default()
    }
}

/// A key kept on its own, so one key (say the one that pulls from the repo) serves many servers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Key {
    pub name: String,
    pub key_path: String,
    pub private_key: String,
    pub passphrase: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Server {
    pub name: String,
    pub host: String,
    /// Other addresses of the same server, offered from the right-click menu when the default one is unreachable.
    pub alt_hosts: Vec<String>,
    pub user: String,
    pub port: Option<u16>,
    pub private_key: String,
    pub passphrase: String,
    pub sudo_password: String,
    pub key_path: String,
    pub tags: Vec<String>,
    pub tunnels: Vec<Tunnel>,
    pub forward: Forward,
    /// Name of the key the app agent holds for this server when `forward` is `App`.
    pub forward_key: String,
    /// Whether the run shell, which the AI agent shares, may use the forwarded key too.
    pub forward_runs: bool,
    /// Looked up from `forward_key` when servers are loaded; never saved with the server.
    pub forward_material: Option<Key>,
    /// Name of the saved key that logs in to this server, instead of the key fields on the server itself.
    pub login_key: String,
    /// Looked up from `login_key` when servers are loaded; never saved with the server.
    pub login_material: Option<Key>,
}

impl Server {
    /// The server as ssh logs in to it: the chosen saved key replaces the server's own key fields. A key without a
    /// passphrase keeps the one typed for this connection.
    pub fn login(&self) -> Server {
        let Some(key) = &self.login_material else { return self.clone() };
        let mut server = self.clone();
        server.key_path = key.key_path.clone();
        server.private_key = key.private_key.clone();
        if !key.passphrase.is_empty() {
            server.passphrase = key.passphrase.clone();
        }
        server
    }
}

fn text(key: &str, value: impl ToString) -> Field {
    Field { key: key.into(), kind: FieldKind::Text, extracted: false, value: value.to_string() }
}

fn secret(key: &str, value: &str) -> Field {
    Field { key: key.into(), kind: FieldKind::Secret, extracted: false, value: value.into() }
}

fn fields_for(server: &Server) -> Vec<Field> {
    vec![
        text("host", &server.host),
        text("alt_hosts", server.alt_hosts.join(", ")),
        text("user", &server.user),
        text("port", server.port.map(|p| p.to_string()).unwrap_or_default()),
        secret("private_key", &server.private_key),
        secret("passphrase", &server.passphrase),
        secret("sudo_password", &server.sudo_password),
        text("key_path", &server.key_path),
        text("tunnels", tunnel::to_json(&server.tunnels)),
        text("forward", server.forward.name()),
        text("forward_key", &server.forward_key),
        text("forward_runs", if server.forward_runs { "true" } else { "" }),
        text("login_key", &server.login_key),
    ]
}

fn server_from(credential: &Credential) -> Option<Server> {
    let get = |key: &str| credential.field(key).map(|f| f.value.as_str()).unwrap_or_default().to_string();
    let host = get("host");
    if host.is_empty() {
        return None;
    }
    Some(Server {
        name: credential.name.clone(),
        host,
        alt_hosts: get("alt_hosts").split(',').map(|h| h.trim().to_string()).filter(|h| !h.is_empty()).collect(),
        user: get("user"),
        port: get("port").parse().ok(),
        private_key: get("private_key"),
        passphrase: get("passphrase"),
        sudo_password: get("sudo_password"),
        key_path: get("key_path"),
        tags: credential.tags.clone(),
        tunnels: tunnel::from_json(&get("tunnels")),
        forward: Forward::parse(&get("forward")),
        forward_key: get("forward_key"),
        forward_runs: get("forward_runs") == "true",
        forward_material: None,
        login_key: get("login_key"),
        login_material: None,
    })
}

fn vault_id(db: &Db) -> Result<String, String> {
    let vaults = credentials::list_vaults(db).map_err(|e| e.to_string())?;
    match vaults.into_iter().find(|v| v.name.eq_ignore_ascii_case(VAULT)) {
        Some(vault) => Ok(vault.id),
        None => credentials::create_vault(db, VAULT).map(|v| v.id).map_err(|e| e.to_string()),
    }
}

fn existing(db: &Db, vault_id: &str, name: &str) -> Result<Option<Credential>, String> {
    credentials::find_in_vault(db, vault_id, name).map_err(|e| e.to_string())
}

const KIND_KEY: &str = "key";

fn key_fields(key: &Key) -> Vec<Field> {
    vec![
        text("kind", KIND_KEY),
        text("key_path", &key.key_path),
        secret("private_key", &key.private_key),
        secret("passphrase", &key.passphrase),
    ]
}

fn key_from(credential: &Credential) -> Option<Key> {
    let get = |key: &str| credential.field(key).map(|f| f.value.as_str()).unwrap_or_default().to_string();
    (get("kind") == KIND_KEY).then(|| Key { name: credential.name.clone(), key_path: get("key_path"), private_key: get("private_key"), passphrase: get("passphrase") })
}

fn vault_credentials(db: &Db) -> Result<Vec<Credential>, String> {
    let vaults = credentials::list_vaults(db).map_err(|e| e.to_string())?;
    let Some(vault) = vaults.into_iter().find(|v| v.name.eq_ignore_ascii_case(VAULT)) else { return Ok(Vec::new()) };
    let summaries = credentials::list_credentials(db).map_err(|e| e.to_string())?;
    summaries.iter().filter(|s| s.vault_id == vault.id).map(|s| credentials::load_credential(db, &s.id).map_err(|e| e.to_string())).collect()
}

/// Needs the credentials unlocked; callers check `credentials::is_locked` to tell that apart from other failures.
pub fn load_servers(db: &Db) -> Result<Vec<Server>, String> {
    let entries = vault_credentials(db)?;
    let keys: Vec<Key> = entries.iter().filter_map(key_from).collect();
    let mut servers: Vec<Server> = entries.iter().filter(|c| key_from(c).is_none()).filter_map(server_from).collect();
    for server in servers.iter_mut().filter(|s| s.forward == Forward::App) {
        server.forward_material = keys.iter().find(|k| k.name.eq_ignore_ascii_case(&server.forward_key)).cloned();
    }
    for server in servers.iter_mut().filter(|s| !s.login_key.is_empty()) {
        server.login_material = keys.iter().find(|k| k.name.eq_ignore_ascii_case(&server.login_key)).cloned();
    }
    Ok(servers)
}

pub fn load_keys(db: &Db) -> Result<Vec<Key>, String> {
    Ok(vault_credentials(db)?.iter().filter_map(key_from).collect())
}

/// Saves under `name`; `previous` is the name it had when opened for editing, so a rename keeps the entry.
fn save_entry(db: &Db, previous: Option<&str>, name: &str, fields: Vec<Field>, tags: Vec<String>, noun: &str) -> Result<(), String> {
    let vault = vault_id(db)?;
    let mut credential = match previous.map(|p| existing(db, &vault, p)).transpose()?.flatten() {
        Some(credential) if credential.name != name => {
            credentials::rename_credential(db, &credential.id, name).map_err(|e| e.to_string())?;
            credentials::load_credential(db, &credential.id).map_err(|e| e.to_string())?
        }
        Some(credential) => credential,
        None => match existing(db, &vault, name)? {
            Some(_) => return Err(format!("A {noun} named \"{name}\" already exists")),
            None => credentials::create_credential(db, &vault, name).map_err(|e| e.to_string())?,
        },
    };
    credential.fields.retain(|f| !fields.iter().any(|o| o.key.eq_ignore_ascii_case(&f.key)));
    credential.fields.splice(0..0, fields);
    credential.tags = tags;
    credentials::save_credential(db, &credential).map_err(|e| e.to_string())
}

pub fn save_key(db: &Db, previous: Option<&str>, key: &Key) -> Result<(), String> {
    save_entry(db, previous, &key.name, key_fields(key), Vec::new(), "key")
}

pub fn delete_key(db: &Db, name: &str) -> Result<(), String> {
    delete_server(db, name)
}

/// Writes the server as an entry named after it. `previous` is the name it had when opened for editing, so a rename
/// keeps the entry (and any refs to it) instead of leaving a copy behind.
pub fn save_server(db: &Db, previous: Option<&str>, server: &Server) -> Result<(), String> {
    save_entry(db, previous, &server.name, fields_for(server), server.tags.clone(), "server")
}

/// Puts the named servers in this order; keys and any others keep their place after them.
pub fn reorder_servers(db: &Db, names: &[String]) -> Result<(), String> {
    let vault = vault_id(db)?;
    let mut ids = Vec::new();
    for name in names {
        ids.extend(existing(db, &vault, name)?.map(|c| c.id));
    }
    credentials::reorder_credentials(db, &vault, &ids).map_err(|e| e.to_string())
}

pub fn delete_server(db: &Db, name: &str) -> Result<(), String> {
    let vault = vault_id(db)?;
    match existing(db, &vault, name)? {
        Some(credential) => credentials::delete_credential(db, &credential.id).map_err(|e| e.to_string()),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
use super::*;

    fn temp_db() -> (Db, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("mitm-ssh-store-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::new(dir.join("test.db"));
        mitm_core::db::init_database(&db, None).unwrap();
        (db, dir)
    }

    fn server(name: &str) -> Server {
        Server {
            name: name.into(),
            host: "10.0.0.5".into(),
            alt_hosts: vec!["10.0.1.5".into(), "vpn.example".into()],
            user: "deploy".into(),
            port: Some(2222),
            private_key: "-----BEGIN KEY-----\nabc\n-----END KEY-----\n".into(),
            passphrase: "hunter2".into(),
            sudo_password: "s3cret".into(),
            key_path: "/home/me/.ssh/id_ed25519".into(),
            tags: vec!["prod".into(), "web".into()],
            tunnels: vec![Tunnel { name: "minio".into(), local_port: 9001, remote_port: 9001, ..Tunnel::default() }],
            forward: Forward::System,
            forward_key: String::new(),
            forward_runs: true,
            forward_material: None,
            login_key: String::new(),
            login_material: None,
        }
    }

    fn pull_key() -> Key {
        Key { name: "dev-pull".into(), key_path: String::new(), private_key: "KEY".into(), passphrase: "pp".into() }
    }

    #[test]
    fn keys_live_beside_servers_without_showing_up_as_servers() {
        let (db, dir) = temp_db();
        save_key(&db, None, &pull_key()).unwrap();
        save_server(&db, None, &server("web1")).unwrap();
        assert_eq!(load_keys(&db).unwrap(), vec![pull_key()]);
        assert_eq!(load_servers(&db).unwrap(), vec![server("web1")]);
        assert!(save_key(&db, None, &pull_key()).is_err());
        delete_key(&db, "dev-pull").unwrap();
        assert!(load_keys(&db).unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_server_logs_in_with_a_saved_key_without_copying_it_into_itself() {
        let (db, dir) = temp_db();
        let key = Key { name: "prod-login".into(), key_path: String::new(), private_key: "PROD".into(), passphrase: "pw".into() };
        save_key(&db, None, &key).unwrap();
        save_server(&db, None, &Server { login_key: "PROD-LOGIN".into(), private_key: "OWN".into(), ..server("web1") }).unwrap();
        let loaded = load_servers(&db).unwrap();
        assert_eq!(loaded[0].private_key, "OWN");
        let login = loaded[0].login();
        assert_eq!((login.private_key.as_str(), login.passphrase.as_str()), ("PROD", "pw"));
        save_server(&db, Some("web1"), &loaded[0]).unwrap();
        assert_eq!(load_servers(&db).unwrap()[0].private_key, "OWN");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_login_key_falls_back_to_the_servers_own_fields() {
        let server = Server { login_key: "gone".into(), private_key: "OWN".into(), ..Server::default() };
        assert_eq!(server.login().private_key, "OWN");
    }

    #[test]
    fn a_server_picks_up_its_forward_key_by_name_when_loaded() {
        let (db, dir) = temp_db();
        save_key(&db, None, &pull_key()).unwrap();
        let app = Server { forward: Forward::App, forward_key: "DEV-PULL".into(), ..server("web1") };
        save_server(&db, None, &app).unwrap();
        let loaded = load_servers(&db).unwrap();
        assert_eq!(loaded[0].forward_material, Some(pull_key()));
        assert_eq!(loaded[0].forward_key, "DEV-PULL");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn servers_round_trip_through_credentials_and_rename_in_place() {
        let (db, dir) = temp_db();
        save_server(&db, None, &server("web1")).unwrap();
        assert_eq!(load_servers(&db).unwrap(), vec![server("web1")]);
        assert!(save_server(&db, None, &server("WEB1")).is_err());

        let mut renamed = server("web-2");
        renamed.port = None;
        renamed.private_key.clear();
        renamed.tags.clear();
        save_server(&db, Some("web1"), &renamed).unwrap();
        assert_eq!(load_servers(&db).unwrap(), vec![renamed]);

        delete_server(&db, "web-2").unwrap();
        assert!(load_servers(&db).unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn servers_load_in_the_order_they_were_arranged() {
        let (db, dir) = temp_db();
        for name in ["a", "b", "c"] {
            save_server(&db, None, &server(name)).unwrap();
        }
        reorder_servers(&db, &["c".into(), "a".into(), "b".into()]).unwrap();
        let order: Vec<String> = load_servers(&db).unwrap().into_iter().map(|s| s.name).collect();
        assert_eq!(order, ["c", "a", "b"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn key_material_is_stored_as_secret_fields() {
        let (db, dir) = temp_db();
        save_server(&db, None, &server("web1")).unwrap();
        let vault = vault_id(&db).unwrap();
        let credential = existing(&db, &vault, "web1").unwrap().unwrap();
        for key in ["private_key", "passphrase", "sudo_password"] {
            assert_eq!(credential.field(key).unwrap().kind, FieldKind::Secret);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn locked_credentials_refuse_to_load() {
        let (db, dir) = temp_db();
        save_server(&db, None, &server("web1")).unwrap();
        credentials::set_master_password(&db, None, "pw").unwrap();
        credentials::lock(&db);
        assert!(credentials::is_locked(&db));
        assert!(load_servers(&db).unwrap_err().contains("locked"));
        credentials::unlock(&db, "pw").unwrap();
        assert_eq!(load_servers(&db).unwrap().len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_names_credentials_cannot_hold() {
        let (db, dir) = temp_db();
        assert!(save_server(&db, None, &server("my server")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn entries_without_a_host_are_skipped() {
        let (db, dir) = temp_db();
        let vault = vault_id(&db).unwrap();
        credentials::create_credential(&db, &vault, "empty").unwrap();
        assert!(load_servers(&db).unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
