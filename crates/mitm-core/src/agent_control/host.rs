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
    /// False when the user rejected the command or never answered.
    fn confirm(&self, request: ConfirmRequest) -> BoxFuture<bool>;
}
