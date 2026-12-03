//! `ssh` only reads keys from files, so stored key material is written to a private temp dir for the life of a
//! session and removed when the guard drops.
use std::io::Write;
use std::path::{Path, PathBuf};

const DIR_PREFIX: &str = "mitm-ssh-";

pub struct KeyFile {
    dir: PathBuf,
    path: PathBuf,
}

impl KeyFile {
    pub fn write(material: &str) -> Result<Self, String> {
        let dir = std::env::temp_dir().join(format!("{DIR_PREFIX}{}-{}", std::process::id(), uuid::Uuid::new_v4()));
        create_private_dir(&dir).map_err(|e| format!("Creating key directory: {e}"))?;
        let guard = Self { path: dir.join("key"), dir };
        guard.write_key(material).map_err(|e| format!("Writing key file: {e}"))?;
        Ok(guard)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn write_key(&self, material: &str) -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&self.path)?;
        file.write_all(normalised(material).as_bytes())
    }
}

impl Drop for KeyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub(super) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// ssh rejects keys with CRLF line ends or no final newline, both common after pasting.
fn normalised(material: &str) -> String {
    let mut text = material.trim().replace("\r\n", "\n");
    text.push('\n');
    text
}

/// Removes key directories left by sessions that never got to drop (crash, kill -9). Directories of live processes
/// are kept, since several app instances can run at once.
pub fn sweep_stale() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = owner_pid(&name.to_string_lossy()) else { continue };
        if !process_alive(pid) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn owner_pid(dir_name: &str) -> Option<u32> {
    dir_name.strip_prefix(DIR_PREFIX)?.split('-').next()?.parse().ok()
}

#[cfg(target_os = "linux")]
fn process_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(not(target_os = "linux"))]
fn process_alive(_pid: u32) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_private_file_and_removes_it_on_drop() {
        let key = KeyFile::write("KEY").unwrap();
        let (path, dir) = (key.path().to_path_buf(), key.dir.clone());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "KEY\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        }
        drop(key);
        assert!(!path.exists() && !dir.exists());
    }

    #[test]
    fn pasted_keys_get_unix_line_ends_and_a_final_newline() {
        assert_eq!(normalised("-----BEGIN-----\r\nabc\r\n-----END-----"), "-----BEGIN-----\nabc\n-----END-----\n");
    }

    #[test]
    fn sweep_removes_dirs_of_dead_processes_and_keeps_live_ones() {
        let live = KeyFile::write("KEY").unwrap();
        let dead = std::env::temp_dir().join(format!("{DIR_PREFIX}4294967294-{}", uuid::Uuid::new_v4()));
        create_private_dir(&dead).unwrap();
        sweep_stale();
        #[cfg(target_os = "linux")]
        assert!(!dead.exists());
        assert!(live.path().exists());
        let _ = std::fs::remove_dir_all(dead);
    }

    #[test]
    fn owner_pid_ignores_unrelated_dirs() {
        assert_eq!(owner_pid("mitm-ssh-123-abc"), Some(123));
        assert_eq!(owner_pid("mitm-other-123"), None);
        assert_eq!(owner_pid("mitm-ssh-x-abc"), None);
    }
}
