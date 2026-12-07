//! Carries agent requests from the control socket's threads to the UI thread, which owns the sessions. Replies come
//! back over one-shot channels; a dropped reply sender means nobody answered.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mitm_core::agent_control::host::{AgentHost, BoxFuture, ConfirmRequest, ExecError, RunOutput, TabInfo};
use tokio::sync::{mpsc, oneshot};

pub enum Request {
    Run { tab: String, command: String, timeout: Duration, reply: oneshot::Sender<Result<RunOutput, ExecError>> },
    Confirm { request: ConfirmRequest, reply: oneshot::Sender<bool> },
}

struct Bridge {
    requests: mpsc::UnboundedSender<Request>,
    tabs: Arc<Mutex<Vec<TabInfo>>>,
    ctx: egui::Context,
}

impl AgentHost for Bridge {
    fn tabs(&self) -> Vec<TabInfo> {
        self.tabs.lock().unwrap().clone()
    }

    fn run(&self, tab: &str, command: &str, timeout: Duration) -> BoxFuture<Result<RunOutput, ExecError>> {
        let (reply, answer) = oneshot::channel();
        let request = Request::Run { tab: tab.to_string(), command: command.to_string(), timeout, reply };
        let sent = self.requests.send(request).is_ok();
        self.ctx.request_repaint();
        Box::pin(async move {
            if !sent {
                return Err(ExecError::Disconnected("The app is closing".into()));
            }
            answer.await.unwrap_or_else(|_| Err(ExecError::Disconnected("The tab went away".into())))
        })
    }

    fn confirm(&self, request: ConfirmRequest) -> BoxFuture<bool> {
        let (reply, answer) = oneshot::channel();
        let sent = self.requests.send(Request::Confirm { request, reply }).is_ok();
        self.ctx.request_repaint();
        Box::pin(async move { sent && answer.await.unwrap_or(false) })
    }
}

pub struct Inbox {
    requests: mpsc::UnboundedReceiver<Request>,
    tabs: Arc<Mutex<Vec<TabInfo>>>,
}

impl Inbox {
    pub fn publish(&self, tabs: Vec<TabInfo>) {
        *self.tabs.lock().unwrap() = tabs;
    }

    pub fn next(&mut self) -> Option<Request> {
        self.requests.try_recv().ok()
    }
}

pub fn link(ctx: &egui::Context) -> (Arc<dyn AgentHost>, Inbox) {
    let (requests, receiver) = mpsc::unbounded_channel();
    let tabs = Arc::new(Mutex::new(Vec::new()));
    let bridge = Bridge { requests, tabs: tabs.clone(), ctx: ctx.clone() };
    (Arc::new(bridge), Inbox { requests: receiver, tabs })
}
