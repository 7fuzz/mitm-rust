//! What the desktop provides to the control socket: the open SSH tabs, a way to run a command in one, and the dialog
//! that asks the user. Core stays free of UI and terminal code.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use serde::Serialize;

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabInfo {
    pub tab: String,
    pub server: String,
    pub connected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RunOutput {
    pub text: String,
    pub exit: Option<i32>,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecError {
    NoSuchTab,
    Busy,
    TimedOut,
    Disconnected(String),
    SudoNeedsPassword,
    /// The command ran and failed, which says nothing about whether the tab is still reachable.
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Upload,
    Download,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub direction: Direction,
    pub local: String,
    pub remote: String,
    pub recursive: bool,
}

impl Transfer {
    pub fn describe(&self) -> String {
        match self.direction {
            Direction::Upload => format!("scp upload {} -> {}", self.local, self.remote),
            Direction::Download => format!("scp download {}", self.remote),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Transferred {
    pub local: String,
    pub remote: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmRequest {
    pub tab: String,
    pub agent: String,
    pub command: String,
}

pub trait AgentHost: Send + Sync {
    fn tabs(&self) -> Vec<TabInfo>;
    fn run(&self, tab: &str, agent: &str, command: &str, timeout: Duration) -> BoxFuture<Result<RunOutput, ExecError>>;
    /// Whether a copy could run now, so the user is not asked to approve one that cannot.
    fn can_transfer(&self, tab: &str) -> Result<(), ExecError>;
    /// Moves a file over the tab's open connection; it never opens one.
    fn transfer(&self, tab: &str, agent: &str, transfer: Transfer, timeout: Duration) -> BoxFuture<Result<Transferred, ExecError>>;
    /// False when the user rejected the command or never answered.
    fn confirm(&self, request: ConfirmRequest) -> BoxFuture<bool>;
}
