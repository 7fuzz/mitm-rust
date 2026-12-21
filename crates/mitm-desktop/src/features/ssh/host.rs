//! Joins the control socket's threads to the UI. Commands go straight to each tab's worker; what needs the user or the
//! sessions (a confirmation, a sudo password, a finished run for the history) comes to the UI as an event, and a reply
//! sender dropped without an answer means nobody answered.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mitm_core::agent_control::host::{AgentHost, BoxFuture, ConfirmRequest, ExecError, RunOutput, TabInfo, Transfer, Transferred};
use tokio::sync::{mpsc, oneshot};

use super::agent_exec::TabExec;
use super::run::Run;

pub enum UiEvent {
    Confirm { request: ConfirmRequest, reply: oneshot::Sender<bool> },
    NeedSudo { tab: String, command: String, reply: oneshot::Sender<Option<String>> },
    Ran { tab: String, run: Run },
}

#[derive(Default)]
struct Registry {
    tabs: Vec<TabInfo>,
    execs: HashMap<String, Arc<TabExec>>,
}

struct Bridge {
    events: mpsc::UnboundedSender<UiEvent>,
    registry: Arc<Mutex<Registry>>,
    ctx: egui::Context,
}

impl AgentHost for Bridge {
    fn tabs(&self) -> Vec<TabInfo> {
        self.registry.lock().unwrap().tabs.clone()
    }

    fn run(&self, tab: &str, agent: &str, command: &str, timeout: Duration) -> BoxFuture<Result<RunOutput, ExecError>> {
        let exec = self.registry.lock().unwrap().execs.get(tab).cloned();
        let (agent, command) = (agent.to_string(), command.to_string());
        Box::pin(async move {
            match exec {
                Some(exec) => exec.run(&agent, &command, timeout).await,
                None => Err(ExecError::NoSuchTab),
            }
        })
    }

    fn can_transfer(&self, tab: &str) -> Result<(), ExecError> {
        match self.registry.lock().unwrap().execs.get(tab) {
            Some(exec) => exec.can_transfer(),
            None => Err(ExecError::NoSuchTab),
        }
    }

    fn transfer(&self, tab: &str, agent: &str, transfer: Transfer, timeout: Duration) -> BoxFuture<Result<Transferred, ExecError>> {
        let exec = self.registry.lock().unwrap().execs.get(tab).cloned();
        let agent = agent.to_string();
        Box::pin(async move {
            match exec {
                Some(exec) => exec.transfer(&agent, transfer, timeout).await,
                None => Err(ExecError::NoSuchTab),
            }
        })
    }

    fn confirm(&self, request: ConfirmRequest) -> BoxFuture<bool> {
        let (reply, answer) = oneshot::channel();
        let sent = self.events.send(UiEvent::Confirm { request, reply }).is_ok();
        self.ctx.request_repaint();
        Box::pin(async move { sent && answer.await.unwrap_or(false) })
    }
}

pub struct Inbox {
    events: mpsc::UnboundedReceiver<UiEvent>,
    sender: mpsc::UnboundedSender<UiEvent>,
    registry: Arc<Mutex<Registry>>,
}

impl Inbox {
    /// What the control socket sees of the open tabs; refreshed by the UI.
    pub fn publish(&self, tabs: Vec<TabInfo>, execs: HashMap<String, Arc<TabExec>>) {
        *self.registry.lock().unwrap() = Registry { tabs, execs };
    }

    pub fn sender(&self) -> mpsc::UnboundedSender<UiEvent> {
        self.sender.clone()
    }

    pub fn next(&mut self) -> Option<UiEvent> {
        self.events.try_recv().ok()
    }
}

pub fn link(ctx: &egui::Context) -> (Arc<dyn AgentHost>, Inbox) {
    let (sender, events) = mpsc::unbounded_channel();
    let registry = Arc::new(Mutex::new(Registry::default()));
    let bridge = Bridge { events: sender.clone(), registry: registry.clone(), ctx: ctx.clone() };
    (Arc::new(bridge), Inbox { events, sender, registry })
}
