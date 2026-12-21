use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use super::host::{AgentHost, ConfirmRequest, Direction, ExecError, Transfer};
use super::{AuthError, JournalEntry, Mode, Outcome, Verdict};
use crate::MitmCore;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_TIMEOUT: Duration = Duration::from_secs(120);
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(120);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_TRANSFER_TIMEOUT: Duration = Duration::from_secs(900);
const OUTPUT_CAP: usize = 256 << 10;
const HISTORY_DEFAULT: usize = 50;
const HISTORY_MAX: usize = 200;

impl MitmCore {
    pub fn set_agent_host(&self, host: Arc<dyn AgentHost>) {
        *self.state.agent_host.write().unwrap() = Some(host);
    }

    fn agent_host(&self) -> Result<Arc<dyn AgentHost>, String> {
        self.state.agent_host.read().unwrap().clone().ok_or_else(|| "disconnected: The app has no SSH tabs to control".to_string())
    }
}

fn text<'a>(params: &'a Value, key: &str) -> Result<&'a str, String> {
    params.get(key).and_then(Value::as_str).ok_or_else(|| format!("bad_request: Missing '{key}'"))
}

fn auth_code(error: &AuthError) -> String {
    let code = match error {
        AuthError::NotGranted => "not_granted",
        AuthError::WrongPassphrase => "wrong_passphrase",
        AuthError::Locked => "locked",
    };
    format!("{code}: {}", error.message())
}

fn exec_code(error: &ExecError) -> String {
    match error {
        ExecError::NoSuchTab => "disconnected: This tab is closed".into(),
        ExecError::Busy => "busy: Another command is running in this tab".into(),
        ExecError::TimedOut => "timeout: The command did not finish in time".into(),
        ExecError::Disconnected(why) => format!("disconnected: {why}"),
        ExecError::Failed(why) => format!("failed: {why}"),
        ExecError::SudoNeedsPassword => "sudo_needs_password: sudo needs a password the app does not hold".into(),
    }
}

pub fn tabs(core: &MitmCore) -> Result<Value, String> {
    let host = core.agent_host()?;
    let listed: Vec<Value> = host
        .tabs()
        .into_iter()
        .map(|t| json!({ "tab": t.tab, "server": t.server, "connected": t.connected, "enabled": core.state.agent_grants.mode(&t.tab).is_some() }))
        .collect();
    Ok(json!(listed))
}

pub fn history(core: &MitmCore, params: &Value) -> Result<Value, String> {
    let tab = text(params, "tab")?;
    authenticate(core, tab, text(params, "passphrase")?, "")?;
    let limit = params.get("limit").and_then(Value::as_u64).map_or(HISTORY_DEFAULT, |n| (n as usize).min(HISTORY_MAX));
    Ok(json!(core.state.agent_journal.recent(Some(tab), limit)))
}

fn authenticate(core: &MitmCore, tab: &str, passphrase: &str, command: &str) -> Result<String, String> {
    core.state.agent_grants.authenticate(tab, passphrase).map_err(|error| {
        let outcome = if error == AuthError::NotGranted { Outcome::NotGranted } else { Outcome::BadPassphrase };
        record(core, tab, "unknown", None, command, outcome, error.message(), 0);
        auth_code(&error)
    })
}

#[allow(clippy::too_many_arguments)]
fn record(core: &MitmCore, tab: &str, agent: &str, mode: Option<Mode>, command: &str, outcome: Outcome, detail: &str, output_bytes: usize) {
    core.state.agent_journal.record(JournalEntry {
        at_ms: chrono::Utc::now().timestamp_millis(),
        tab: tab.to_string(),
        agent: agent.to_string(),
        mode,
        command: command.to_string(),
        outcome,
        detail: detail.to_string(),
        output_bytes,
    });
}

fn capped(mut output: String) -> (String, bool) {
    if output.len() <= OUTPUT_CAP {
        return (output, false);
    }
    let mut end = OUTPUT_CAP;
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    output.truncate(end);
    (output, true)
}

pub async fn run(core: &MitmCore, params: &Value) -> Result<Value, String> {
    let host = core.agent_host()?;
    let tab = text(params, "tab")?;
    let command = text(params, "command")?.trim();
    let agent = authenticate(core, tab, text(params, "passphrase")?, command)?;
    let mode = core.state.agent_grants.mode(tab);
    if command.is_empty() || command.contains(['\n', '\r']) {
        return Err("bad_request: Send one command on a single line".into());
    }
    let timeout = params.get("timeout_ms").and_then(Value::as_u64).map_or(DEFAULT_TIMEOUT, Duration::from_millis).min(MAX_TIMEOUT);

    let mut approved = false;
    match core.state.agent_grants.evaluate(tab, command) {
        Verdict::Deny(reason) => {
            record(core, tab, &agent, mode, command, Outcome::BlockedByMode, &reason, 0);
            return Err(format!("blocked: {reason}"));
        }
        Verdict::Approve => {
            let request = ConfirmRequest { tab: tab.to_string(), agent: agent.clone(), command: command.to_string() };
            let answered = tokio::time::timeout(CONFIRM_TIMEOUT, host.confirm(request)).await;
            if !matches!(answered, Ok(true)) {
                record(core, tab, &agent, mode, command, Outcome::RejectedByUser, "", 0);
                return Err("rejected_by_user: The user did not approve this command".into());
            }
            approved = true;
        }
        Verdict::Run => {}
    }

    match host.run(tab, &agent, command, timeout).await {
        Ok(out) => {
            let outcome = if approved { Outcome::ApprovedByUser } else { Outcome::Ran };
            let (output, cut) = capped(out.text);
            record(core, tab, &agent, mode, command, outcome, "", output.len());
            let next_passphrase = core.state.agent_grants.rotate(tab, text(params, "passphrase")?, command);
            Ok(json!({ "agent": agent, "mode": mode, "output": output, "exit": out.exit, "truncated": out.truncated || cut, "next_passphrase": next_passphrase }))
        }
        Err(error) => {
            let outcome = if error == ExecError::TimedOut { Outcome::TimedOut } else { Outcome::Failed };
            let message = exec_code(&error);
            record(core, tab, &agent, mode, command, outcome, &message, 0);
            if matches!(error, ExecError::Disconnected(_) | ExecError::NoSuchTab) {
                core.state.agent_grants.revoke(tab);
            }
            Err(message)
        }
    }
}

pub async fn transfer(core: &MitmCore, params: &Value) -> Result<Value, String> {
    let host = core.agent_host()?;
    let tab = text(params, "tab")?;
    let direction = match text(params, "direction")? {
        "upload" => Direction::Upload,
        "download" => Direction::Download,
        _ => return Err("bad_request: 'direction' is upload or download".into()),
    };
    let local = if direction == Direction::Upload { text(params, "local")? } else { "" };
    let transfer = Transfer { direction, local: local.into(), remote: text(params, "remote")?.into(), recursive: params.get("recursive").and_then(Value::as_bool).unwrap_or(false) };
    let command = transfer.describe();
    let missing = transfer.remote.is_empty() || (direction == Direction::Upload && local.is_empty());
    if missing || [local, transfer.remote.as_str()].iter().any(|path| path.contains(['\n', '\r', '\0'])) {
        return Err("bad_request: Send each path on a single line".into());
    }
    let agent = authenticate(core, tab, text(params, "passphrase")?, &command)?;
    let mode = core.state.agent_grants.mode(tab);
    let timeout = params.get("timeout_ms").and_then(Value::as_u64).map_or(TRANSFER_TIMEOUT, Duration::from_millis).min(MAX_TRANSFER_TIMEOUT);

    if let Err(error) = host.can_transfer(tab) {
        let message = exec_code(&error);
        record(core, tab, &agent, mode, &command, Outcome::Failed, &message, 0);
        return Err(message);
    }
    if mode == Some(Mode::ReadOnly) {
        let reason = "Transfers need the tab in Ask or Full mode";
        record(core, tab, &agent, mode, &command, Outcome::BlockedByMode, reason, 0);
        return Err(format!("blocked: {reason}"));
    }
    // An upload hands a local file to the server, which a command on the server could never reach, so the user sees
    // it whatever the mode, unless they pre-approved copies for this tab; a download only lands in the app's own folder.
    let approved = (mode == Some(Mode::Ask) || direction == Direction::Upload) && !core.state.agent_grants.copies_preapproved(tab);
    if approved {
        let request = ConfirmRequest { tab: tab.to_string(), agent: agent.clone(), command: command.clone() };
        if !matches!(tokio::time::timeout(CONFIRM_TIMEOUT, host.confirm(request)).await, Ok(true)) {
            record(core, tab, &agent, mode, &command, Outcome::RejectedByUser, "", 0);
            return Err("rejected_by_user: The user did not approve this transfer".into());
        }
    }

    match host.transfer(tab, &agent, transfer, timeout).await {
        Ok(done) => {
            record(core, tab, &agent, mode, &command, if approved { Outcome::ApprovedByUser } else { Outcome::Ran }, &done.local, 0);
            let next_passphrase = core.state.agent_grants.rotate(tab, text(params, "passphrase")?, &command);
            Ok(json!({ "agent": agent, "mode": mode, "local": done.local, "remote": done.remote, "next_passphrase": next_passphrase }))
        }
        Err(error) => {
            let message = exec_code(&error);
            record(core, tab, &agent, mode, &command, if error == ExecError::TimedOut { Outcome::TimedOut } else { Outcome::Failed }, &message, 0);
            if matches!(error, ExecError::Disconnected(_) | ExecError::NoSuchTab) {
                core.state.agent_grants.revoke(tab);
            }
            Err(message)
        }
    }
}
