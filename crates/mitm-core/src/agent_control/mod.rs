//! Lets an agent run commands in an SSH tab only while the user has granted that tab.
//!
//! Grants live in memory only, so every new session starts denied. Enabling a tab requires an
//! agent name and a separate secret passphrase the user then hands to the agent. The agent proves
//! itself with the passphrase on every call; the journal records the name, never the passphrase.
//! The mode is chosen per tab: read-only (the default on first grant), ask before each command,
//! or full. In ask mode, read-only commands and the user's allowlist run at once; the rest wait for approval.

mod api;
pub mod host;
pub mod readonly;

pub use api::{history as agent_history, run as agent_run, tabs as agent_tabs, transfer as agent_transfer};

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    ReadOnly,
    Ask,
    Full,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Run,
    /// The app must show the command and wait for the user; the agent cannot answer it.
    Approve,
    Deny(String),
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

fn fresh_passphrase() -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    raw.as_bytes().chunks(8).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("-")
}

const MIN_PASSPHRASE: usize = 8;
const MAX_NAME: usize = 40;
const MAX_WRONG_PASSPHRASES: u8 = 5;

struct Grant {
    mode: Mode,
    until: Option<Instant>,
    agent: String,
    passphrase: Zeroizing<String>,
    /// The passphrase just replaced by a rotation; refused, but an agent that fired two calls at once is not punished for it.
    previous: Option<Zeroizing<String>>,
    rotating: bool,
    wrong: u8,
    /// File copies skip the user's approval; off for every new grant.
    copies_preapproved: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthError {
    NotGranted,
    WrongPassphrase,
    /// Too many wrong passphrases; the grant was revoked.
    Locked,
}

impl AuthError {
    pub fn message(&self) -> &'static str {
        match self {
            AuthError::NotGranted => "This tab is not allowed to be controlled",
            AuthError::WrongPassphrase => "Wrong passphrase",
            AuthError::Locked => "Too many wrong passphrases; control of this tab was revoked",
        }
    }
}

/// One passphrase a tab has had. Kept apart from the journal so that `ssh_history` can never hand it to an agent.
#[derive(Clone)]
pub struct KeyEvent {
    pub at_ms: i64,
    pub agent: String,
    pub passphrase: String,
    /// The command whose run replaced the previous passphrase; empty for the one the user issued.
    pub after: String,
}

const KEY_HISTORY_LIMIT: usize = 100;

#[derive(Default)]
pub struct Grants {
    tabs: Mutex<HashMap<String, Grant>>,
    keys: Mutex<HashMap<String, Vec<KeyEvent>>>,
    allowlist: Mutex<Vec<String>>,
}

const ALLOWLIST_KEY: &str = "agent_allowlist";

pub fn load_allowlist(db: &crate::db::Db) -> Vec<String> {
    crate::db::get_preference(db, ALLOWLIST_KEY).and_then(|json| serde_json::from_str(&json).ok()).unwrap_or_default()
}

pub fn save_allowlist(db: &crate::db::Db, entries: &[String]) -> Result<(), String> {
    crate::db::set_preference(db, ALLOWLIST_KEY, &serde_json::to_string(entries).map_err(|e| e.to_string())?)
}

impl Grants {
    /// A first grant is read-only; granting an already granted tab keeps its mode but takes the new name and passphrase.
    pub fn allow(&self, tab: &str, agent: &str, passphrase: &str, ttl: Option<Duration>) -> Result<(), String> {
        let agent = agent.trim();
        let passphrase = passphrase.trim();
        if agent.is_empty() || agent.chars().count() > MAX_NAME || agent.chars().any(char::is_control) {
            return Err(format!("The agent name must be 1 to {MAX_NAME} characters without control characters"));
        }
        if passphrase.chars().count() < MIN_PASSPHRASE {
            return Err(format!("The passphrase needs at least {MIN_PASSPHRASE} characters"));
        }
        if passphrase.eq_ignore_ascii_case(agent) {
            return Err("The passphrase must differ from the agent name".into());
        }
        let until = ttl.map(|ttl| Instant::now() + ttl);
        let mut tabs = self.tabs.lock().unwrap();
        let mode = tabs.get(tab).map_or(Mode::ReadOnly, |grant| grant.mode);
        self.log_key(tab, agent, passphrase, "");
        tabs.insert(tab.to_string(), Grant { mode, until, agent: agent.to_string(), passphrase: Zeroizing::new(passphrase.to_string()), previous: None, rotating: true, wrong: 0, copies_preapproved: false });
        Ok(())
    }

    /// Checks the agent's passphrase and returns the agent name the user gave this tab.
    pub fn authenticate(&self, tab: &str, passphrase: &str) -> Result<String, AuthError> {
        let mut tabs = self.tabs.lock().unwrap();
        let Some(grant) = tabs.get_mut(tab) else { return Err(AuthError::NotGranted) };
        if grant.until.is_some_and(|until| Instant::now() >= until) {
            tabs.remove(tab);
            return Err(AuthError::NotGranted);
        }
        if same(grant.passphrase.as_bytes(), passphrase.trim().as_bytes()) {
            grant.wrong = 0;
            return Ok(grant.agent.clone());
        }
        if grant.previous.as_ref().is_some_and(|previous| same(previous.as_bytes(), passphrase.trim().as_bytes())) {
            return Err(AuthError::WrongPassphrase);
        }
        grant.wrong += 1;
        if grant.wrong >= MAX_WRONG_PASSPHRASES {
            tabs.remove(tab);
            return Err(AuthError::Locked);
        }
        Err(AuthError::WrongPassphrase)
    }

    /// Replaces the passphrase `used` so it stops working and returns the new one. When another call already rotated it
    /// (two calls ran at once), the current passphrase is returned instead, so both calls hand the agent the same one.
    pub fn rotate(&self, tab: &str, used: &str, command: &str) -> Option<String> {
        let mut tabs = self.tabs.lock().unwrap();
        let grant = tabs.get_mut(tab).filter(|grant| grant.rotating)?;
        if !same(grant.passphrase.as_bytes(), used.trim().as_bytes()) {
            return Some(grant.passphrase.to_string());
        }
        let next = fresh_passphrase();
        self.log_key(tab, &grant.agent, &next, command);
        grant.previous = Some(std::mem::replace(&mut grant.passphrase, Zeroizing::new(next.clone())));
        grant.wrong = 0;
        Some(next)
    }

    fn log_key(&self, tab: &str, agent: &str, passphrase: &str, after: &str) {
        let mut keys = self.keys.lock().unwrap();
        let log = keys.entry(tab.to_string()).or_default();
        log.push(KeyEvent { at_ms: chrono::Utc::now().timestamp_millis(), agent: agent.to_string(), passphrase: passphrase.to_string(), after: after.to_string() });
        if log.len() > KEY_HISTORY_LIMIT {
            log.remove(0);
        }
    }

    /// What the agent must send now; None once the grant is gone or has expired.
    pub fn current_passphrase(&self, tab: &str) -> Option<String> {
        self.mode(tab)?;
        self.tabs.lock().unwrap().get(tab).map(|grant| grant.passphrase.to_string())
    }

    /// Oldest first. Only the last one can still work, and only while the tab is granted.
    pub fn key_history(&self, tab: &str) -> Vec<KeyEvent> {
        self.keys.lock().unwrap().get(tab).cloned().unwrap_or_default()
    }

    /// A grant rotates by default; a fixed one keeps the passphrase the user chose.
    pub fn set_rotating(&self, tab: &str, rotating: bool) {
        if let Some(grant) = self.tabs.lock().unwrap().get_mut(tab) {
            grant.rotating = rotating;
        }
    }

    pub fn set_mode(&self, tab: &str, mode: Mode) -> Result<(), String> {
        match self.tabs.lock().unwrap().get_mut(tab) {
            Some(grant) => {
                grant.mode = mode;
                Ok(())
            }
            None => Err("This tab is not allowed to be controlled".into()),
        }
    }

    pub fn set_copies_preapproved(&self, tab: &str, preapproved: bool) {
        if let Some(grant) = self.tabs.lock().unwrap().get_mut(tab) {
            grant.copies_preapproved = preapproved;
        }
    }

    pub fn copies_preapproved(&self, tab: &str) -> bool {
        self.tabs.lock().unwrap().get(tab).is_some_and(|grant| grant.copies_preapproved)
    }

    pub fn revoke(&self, tab: &str) {
        self.tabs.lock().unwrap().remove(tab);
    }

    pub fn mode(&self, tab: &str) -> Option<Mode> {
        let mut tabs = self.tabs.lock().unwrap();
        if tabs.get(tab).is_some_and(|grant| grant.until.is_some_and(|until| Instant::now() >= until)) {
            tabs.remove(tab);
        }
        tabs.get(tab).map(|grant| grant.mode)
    }

    pub fn allowlist(&self) -> Vec<String> {
        self.allowlist.lock().unwrap().clone()
    }

    pub fn set_allowlist(&self, entries: Vec<String>) {
        *self.allowlist.lock().unwrap() = entries;
    }

    pub fn evaluate(&self, tab: &str, command: &str) -> Verdict {
        let command = command.trim();
        if command.is_empty() {
            return Verdict::Deny("Empty command".into());
        }
        match self.mode(tab) {
            None => Verdict::Deny("This tab is not allowed to be controlled".into()),
            Some(Mode::ReadOnly) => match readonly::check(command) {
                Ok(()) => Verdict::Run,
                Err(reason) => Verdict::Deny(reason),
            },
            Some(Mode::Ask) => match readonly::check_with(command, &self.allowlist()) {
                Ok(()) => Verdict::Run,
                Err(_) => Verdict::Approve,
            },
            Some(Mode::Full) => Verdict::Run,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ran,
    ApprovedByUser,
    RejectedByUser,
    BlockedByMode,
    NotGranted,
    TimedOut,
    BadPassphrase,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JournalEntry {
    pub at_ms: i64,
    pub tab: String,
    pub agent: String,
    pub mode: Option<Mode>,
    pub command: String,
    pub outcome: Outcome,
    pub detail: String,
    pub output_bytes: usize,
}

const JOURNAL_LIMIT: usize = 2000;

#[derive(Default)]
pub struct Journal {
    entries: Mutex<Vec<JournalEntry>>,
}

impl Journal {
    pub fn record(&self, entry: JournalEntry) {
        let mut entries = self.entries.lock().unwrap();
        entries.push(entry);
        if entries.len() > JOURNAL_LIMIT {
            let excess = entries.len() - JOURNAL_LIMIT;
            entries.drain(..excess);
        }
    }

    pub fn recent(&self, tab: Option<&str>, limit: usize) -> Vec<JournalEntry> {
        let entries = self.entries.lock().unwrap();
        let mut matching: Vec<JournalEntry> = entries.iter().rev().filter(|e| tab.is_none_or(|t| e.tab == t)).take(limit).cloned().collect();
        matching.reverse();
        matching
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHRASE: &str = "orchid-falcon-7";
    const NAME: &str = "claude-code";

    fn granted(tab: &str) -> Grants {
        let grants = Grants::default();
        grants.allow(tab, NAME, PHRASE, None).unwrap();
        grants
    }

    #[test]
    fn a_tab_that_was_never_granted_is_denied() {
        let grants = Grants::default();
        assert!(matches!(grants.evaluate("t1", "ls"), Verdict::Deny(_)));
        assert_eq!(grants.authenticate("t1", PHRASE), Err(AuthError::NotGranted));
    }

    #[test]
    fn enabling_needs_a_passphrase_of_reasonable_length() {
        let grants = Grants::default();
        assert!(grants.allow("t1", NAME, "", None).is_err());
        assert!(grants.allow("t1", NAME, "   short ", None).is_err());
        assert_eq!(grants.mode("t1"), None);
    }

    #[test]
    fn enabling_needs_a_clean_name_that_differs_from_the_passphrase() {
        let grants = Grants::default();
        assert!(grants.allow("t1", "  ", PHRASE, None).is_err());
        assert!(grants.allow("t1", &"x".repeat(41), PHRASE, None).is_err());
        assert!(grants.allow("t1", "bad\nname", PHRASE, None).is_err());
        assert!(grants.allow("t1", PHRASE, PHRASE, None).is_err());
        assert_eq!(grants.mode("t1"), None);
    }

    #[test]
    fn the_right_passphrase_returns_the_agent_name_not_the_passphrase() {
        let grants = granted("t1");
        assert_eq!(grants.authenticate("t1", PHRASE), Ok(NAME.to_string()));
        assert_eq!(grants.authenticate("t1", &format!("  {PHRASE}  ")), Ok(NAME.to_string()));
        assert_eq!(grants.authenticate("t1", NAME), Err(AuthError::WrongPassphrase));
    }

    #[test]
    fn wrong_passphrases_are_refused_then_lock_the_tab() {
        let grants = granted("t1");
        for _ in 0..4 {
            assert_eq!(grants.authenticate("t1", "guess-guess"), Err(AuthError::WrongPassphrase));
        }
        assert_eq!(grants.authenticate("t1", "guess-guess"), Err(AuthError::Locked));
        assert_eq!(grants.mode("t1"), None);
        assert_eq!(grants.authenticate("t1", PHRASE), Err(AuthError::NotGranted));
    }

    #[test]
    fn rotating_invalidates_the_previous_passphrase() {
        let grants = granted("t1");
        let next = grants.rotate("t1", PHRASE, "ls").unwrap();
        assert_ne!(next, PHRASE);
        assert_eq!(grants.authenticate("t1", PHRASE), Err(AuthError::WrongPassphrase));
        assert_eq!(grants.authenticate("t1", &next), Ok(NAME.to_string()));
        assert_eq!(grants.rotate("nope", PHRASE, "ls"), None);
    }

    #[test]
    fn the_key_history_lists_what_was_issued_then_each_rotation_with_its_command() {
        let grants = granted("t1");
        let next = grants.rotate("t1", PHRASE, "uptime").unwrap();
        grants.rotate("t1", PHRASE, "ignored: already rotated");
        let log = grants.key_history("t1");
        let seen: Vec<_> = log.iter().map(|k| (k.passphrase.as_str(), k.after.as_str())).collect();
        assert_eq!(seen, [(PHRASE, ""), (next.as_str(), "uptime")]);
        assert!(grants.key_history("t2").is_empty());
        assert_eq!(grants.current_passphrase("t1"), Some(next));
        assert_eq!(grants.current_passphrase("t2"), None);
    }

    #[test]
    fn a_fixed_grant_never_rotates() {
        let grants = granted("t1");
        grants.set_rotating("t1", false);
        assert_eq!(grants.rotate("t1", PHRASE, "ls"), None);
        assert_eq!(grants.authenticate("t1", PHRASE), Ok(NAME.to_string()));
        assert_eq!(grants.key_history("t1").len(), 1);
    }

    #[test]
    fn granting_again_goes_back_to_rotating() {
        let grants = granted("t1");
        grants.set_rotating("t1", false);
        grants.allow("t1", NAME, PHRASE, None).unwrap();
        assert!(grants.rotate("t1", PHRASE, "ls").is_some());
    }

    #[test]
    fn two_calls_that_ran_at_once_get_the_same_next_passphrase() {
        let grants = granted("t1");
        let first = grants.rotate("t1", PHRASE, "ls").unwrap();
        assert_eq!(grants.rotate("t1", PHRASE, "ls"), Some(first.clone()));
        assert_eq!(grants.authenticate("t1", &first), Ok(NAME.to_string()));
    }

    #[test]
    fn retrying_the_replaced_passphrase_never_locks_the_tab() {
        let grants = granted("t1");
        let next = grants.rotate("t1", PHRASE, "ls").unwrap();
        for _ in 0..10 {
            assert_eq!(grants.authenticate("t1", PHRASE), Err(AuthError::WrongPassphrase));
        }
        assert!(grants.authenticate("t1", &next).is_ok());
    }

    #[test]
    fn a_right_passphrase_resets_the_failure_count() {
        let grants = granted("t1");
        for _ in 0..4 {
            let _ = grants.authenticate("t1", "guess-guess");
        }
        assert!(grants.authenticate("t1", PHRASE).is_ok());
        for _ in 0..4 {
            assert_eq!(grants.authenticate("t1", "guess-guess"), Err(AuthError::WrongPassphrase));
        }
        assert!(grants.authenticate("t1", PHRASE).is_ok());
    }

    #[test]
    fn first_grant_is_read_only_and_blocks_writes() {
        let grants = granted("t1");
        assert_eq!(grants.mode("t1"), Some(Mode::ReadOnly));
        assert_eq!(grants.evaluate("t1", "ls -la"), Verdict::Run);
        assert!(matches!(grants.evaluate("t1", "rm -rf /tmp/x"), Verdict::Deny(_)));
    }

    #[test]
    fn ask_mode_needs_the_user_and_full_runs_everything() {
        let grants = granted("t1");
        grants.set_mode("t1", Mode::Ask).unwrap();
        assert_eq!(grants.evaluate("t1", "systemctl restart ssh"), Verdict::Approve);
        assert_eq!(grants.evaluate("t1", "git status"), Verdict::Run);
        grants.set_allowlist(vec!["systemctl restart ssh".into()]);
        assert_eq!(grants.evaluate("t1", "systemctl restart ssh"), Verdict::Run);
        assert_eq!(grants.evaluate("t1", "systemctl restart ssh; id"), Verdict::Approve);
        grants.set_mode("t1", Mode::Full).unwrap();
        assert_eq!(grants.evaluate("t1", "systemctl restart ssh"), Verdict::Run);
    }

    #[test]
    fn granting_again_keeps_the_mode_but_replaces_name_and_passphrase() {
        let grants = granted("t1");
        grants.set_mode("t1", Mode::Ask).unwrap();
        grants.allow("t1", "second-agent", "new-passphrase-1", None).unwrap();
        assert_eq!(grants.mode("t1"), Some(Mode::Ask));
        assert_eq!(grants.authenticate("t1", PHRASE), Err(AuthError::WrongPassphrase));
        assert_eq!(grants.authenticate("t1", "new-passphrase-1"), Ok("second-agent".to_string()));
    }

    #[test]
    fn revoke_and_expiry_return_the_tab_to_denied() {
        let grants = granted("t1");
        grants.revoke("t1");
        assert_eq!(grants.mode("t1"), None);
        grants.allow("t2", NAME, PHRASE, Some(Duration::from_millis(1))).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(grants.authenticate("t2", PHRASE), Err(AuthError::NotGranted));
        assert!(grants.set_mode("t2", Mode::Full).is_err());
    }

    #[test]
    fn grants_are_per_tab() {
        let grants = granted("t1");
        assert!(matches!(grants.evaluate("t2", "ls"), Verdict::Deny(_)));
        assert_eq!(grants.authenticate("t2", PHRASE), Err(AuthError::NotGranted));
    }

    #[test]
    fn journal_keeps_command_agent_and_outcome_newest_last() {
        let journal = Journal::default();
        for (n, tab) in ["a", "b", "a"].into_iter().enumerate() {
            journal.record(JournalEntry {
                at_ms: n as i64,
                tab: tab.into(),
                agent: "claude-code".into(),
                mode: Some(Mode::Ask),
                command: format!("cmd{n}"),
                outcome: Outcome::ApprovedByUser,
                detail: String::new(),
                output_bytes: 0,
            });
        }
        let a = journal.recent(Some("a"), 10);
        assert_eq!(a.iter().map(|e| e.command.as_str()).collect::<Vec<_>>(), ["cmd0", "cmd2"]);
        assert_eq!(a[0].agent, "claude-code");
        assert_eq!(journal.recent(None, 1)[0].command, "cmd2");
    }
}
