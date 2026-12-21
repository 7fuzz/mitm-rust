//! What copies this tab has made, the user's and the agent's, with the progress of the ones still running.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mitm_core::agent_control::host::{Direction, Transfer, Transferred};

use super::transfer::{self, Error, Progress, Target, Tools};

const KEPT: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Running(Option<Progress>),
    Done(String),
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub id: u64,
    pub who: String,
    pub direction: Direction,
    pub remote: String,
    pub at: chrono::DateTime<chrono::Local>,
    pub state: State,
}

#[derive(Clone, Default)]
pub struct TransferLog(Arc<Mutex<Vec<Entry>>>);

impl TransferLog {
    fn begin(&self, who: &str, transfer: &Transfer) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut entries = self.0.lock().unwrap();
        entries.push(Entry { id, who: who.into(), direction: transfer.direction, remote: transfer.remote.clone(), at: chrono::Local::now(), state: State::Running(None) });
        if entries.len() > KEPT {
            let finished = entries.iter().position(|e| !matches!(e.state, State::Running(_)));
            entries.remove(finished.unwrap_or(0));
        }
        id
    }

    fn set(&self, id: u64, state: State) {
        if let Some(entry) = self.0.lock().unwrap().iter_mut().find(|e| e.id == id) {
            entry.state = state;
        }
    }

    /// Newest first.
    pub fn entries(&self) -> Vec<Entry> {
        self.0.lock().unwrap().iter().rev().cloned().collect()
    }

    pub fn running(&self) -> usize {
        self.0.lock().unwrap().iter().filter(|e| matches!(e.state, State::Running(_))).count()
    }

    pub fn clear_finished(&self) {
        self.0.lock().unwrap().retain(|e| matches!(e.state, State::Running(_)));
    }

    /// Copies and keeps this log up to date as it goes.
    pub fn copy(&self, who: &str, target: &Target, transfer: &Transfer, timeout: Duration, tools: &Tools) -> Result<Transferred, Error> {
        let id = self.begin(who, transfer);
        let result = transfer::copy(target, transfer, timeout, tools, &mut |progress| self.set(id, State::Running(Some(progress))));
        self.set(
            id,
            match &result {
                Ok(done) => State::Done(done.local.clone()),
                Err(error) => State::Failed(error.to_string()),
            },
        );
        result
    }
}

pub fn direction_arrow(direction: Direction) -> &'static str {
    match direction {
        Direction::Upload => "Up",
        Direction::Download => "Down",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upload() -> Transfer {
        Transfer { direction: Direction::Upload, local: "/a".into(), remote: "/b".into(), recursive: false }
    }

    #[test]
    fn an_entry_runs_then_ends_and_the_log_lists_newest_first() {
        let log = TransferLog::default();
        let first = log.begin("You", &upload());
        let second = log.begin("claude", &upload());
        assert_eq!(log.running(), 2);
        log.set(first, State::Done("/a".into()));
        log.set(second, State::Failed("no".into()));
        assert_eq!(log.running(), 0);
        assert_eq!(log.entries().iter().map(|e| e.who.as_str()).collect::<Vec<_>>(), ["claude", "You"]);
        log.clear_finished();
        assert!(log.entries().is_empty());
    }

    #[test]
    fn the_oldest_finished_entry_goes_first_when_the_log_is_full() {
        let log = TransferLog::default();
        let running = log.begin("You", &upload());
        for _ in 0..KEPT {
            let id = log.begin("You", &upload());
            log.set(id, State::Done(String::new()));
        }
        assert_eq!(log.entries().len(), KEPT);
        assert!(log.entries().iter().any(|e| e.id == running));
    }
}
