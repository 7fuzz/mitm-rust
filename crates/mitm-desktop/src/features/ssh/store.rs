//! Servers are credential entries in the `ssh` vault, so their keys and passphrases are encrypted with the rest of
//! the credentials.
use mitm_core::credentials::{self, Credential, Field, FieldKind};
use super::tunnel::{self, Tunnel};
use mitm_core::db::Db;

pub const VAULT: &str = "ssh";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Server {
    pub name: String,
    pub host: String,
    pub user: String,
    pub port: Option<u16>,
    pub private_key: String,
    pub passphrase: String,
    pub sudo_password: String,
    pub key_path: String,
    pub tags: Vec<String>,
    pub tunnels: Vec<Tunnel>,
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
        text("user", &server.user),
        text("port", server.port.map(|p| p.to_string()).unwrap_or_default()),
        secret("private_key", &server.private_key),
        secret("passphrase", &server.passphrase),
        secret("sudo_password", &server.sudo_password),
        text("key_path", &server.key_path),
        text("tunnels", tunnel::to_json(&server.tunnels)),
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
        user: get("user"),
        port: get("port").parse().ok(),
        private_key: get("private_key"),
        passphrase: get("passphrase"),
        sudo_password: get("sudo_password"),
        key_path: get("key_path"),
        tags: credential.tags.clone(),
        tunnels: tunnel::from_json(&get("tunnels")),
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

/// Needs the credentials unlocked; callers check `credentials::is_locked` to tell that apart from other failures.
pub fn load_servers(db: &Db) -> Result<Vec<Server>, String> {
    let vaults = credentials::list_vaults(db).map_err(|e| e.to_string())?;
    let Some(vault) = vaults.into_iter().find(|v| v.name.eq_ignore_ascii_case(VAULT)) else { return Ok(Vec::new()) };
    let summaries = credentials::list_credentials(db).map_err(|e| e.to_string())?;
    let mut servers = Vec::new();
    for summary in summaries.iter().filter(|s| s.vault_id == vault.id) {
        let credential = credentials::load_credential(db, &summary.id).map_err(|e| e.to_string())?;
        servers.extend(server_from(&credential));
    }
    Ok(servers)
}

/// Writes the server as an entry named after it. `previous` is the name it had when opened for editing, so a rename
/// keeps the entry (and any refs to it) instead of leaving a copy behind.
pub fn save_server(db: &Db, previous: Option<&str>, server: &Server) -> Result<(), String> {
    let vault = vault_id(db)?;
    let mut credential = match previous.map(|p| existing(db, &vault, p)).transpose()?.flatten() {
        Some(credential) if credential.name != server.name => {
            credentials::rename_credential(db, &credential.id, &server.name).map_err(|e| e.to_string())?;
            credentials::load_credential(db, &credential.id).map_err(|e| e.to_string())?
        }
        Some(credential) => credential,
        None => match existing(db, &vault, &server.name)? {
            Some(_) => return Err(format!("A server named \"{}\" already exists", server.name)),
            None => credentials::create_credential(db, &vault, &server.name).map_err(|e| e.to_string())?,
        },
    };
    let ours = fields_for(server);
    credential.fields.retain(|f| !ours.iter().any(|o| o.key.eq_ignore_ascii_case(&f.key)));
    credential.fields.splice(0..0, ours);
    credential.tags = server.tags.clone();
    credentials::save_credential(db, &credential).map_err(|e| e.to_string())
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
            user: "deploy".into(),
            port: Some(2222),
            private_key: "-----BEGIN KEY-----\nabc\n-----END KEY-----\n".into(),
            passphrase: "hunter2".into(),
            sudo_password: "s3cret".into(),
            key_path: "/home/me/.ssh/id_ed25519".into(),
            tags: vec!["prod".into(), "web".into()],
            tunnels: vec![Tunnel { name: "minio".into(), local_port: 9001, remote_port: 9001, ..Tunnel::default() }],
        }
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
