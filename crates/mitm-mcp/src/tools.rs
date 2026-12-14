use serde_json::{json, Value};

const ACCESS_NOTE: &str = "A tab only works after the user enabled it in the mitm app and gave you its passphrase. \
If a call is refused, tell the user instead of trying another way in. \
When a result ends with a 'next passphrase', the old one no longer works: use the new one for the next call. Otherwise keep using the same passphrase.";

pub fn definitions() -> Value {
    json!([
        {
            "name": "ssh_tabs",
            "description": format!("List the SSH tabs open in the mitm app and whether each is enabled for agents. {ACCESS_NOTE}"),
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "ssh_run",
            "description": format!("Run one single-line shell command in an enabled SSH tab and return its output and exit status. {ACCESS_NOTE} The tab's mode decides what is allowed: read-only, ask (the user approves each command in the app) or full."),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tab": { "type": "string", "description": "Tab id from ssh_tabs" },
                    "passphrase": { "type": "string", "description": "The passphrase the user gave you for this tab" },
                    "command": { "type": "string", "description": "One command on a single line" },
                    "timeout_seconds": { "type": "integer", "description": "Default 30, at most 120" },
                },
                "required": ["tab", "passphrase", "command"],
            },
        },
        {
            "name": "ssh_history",
            "description": format!("List what ran on an enabled SSH tab, by whom, and how each call ended. {ACCESS_NOTE}"),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tab": { "type": "string" },
                    "passphrase": { "type": "string" },
                    "limit": { "type": "integer", "description": "Default 50, at most 200" },
                },
                "required": ["tab", "passphrase"],
            },
        },
    ])
}

fn required(arguments: &Value, key: &str) -> Result<Value, String> {
    arguments.get(key).filter(|v| v.as_str().is_some_and(|s| !s.is_empty())).cloned().ok_or_else(|| format!("Missing '{key}'"))
}

/// The control-socket method and params for a tool call.
pub fn request(tool: &str, arguments: &Value) -> Result<(&'static str, Value), String> {
    match tool {
        "ssh_tabs" => Ok(("agent_tabs", Value::Null)),
        "ssh_run" => {
            let mut params = json!({ "tab": required(arguments, "tab")?, "passphrase": required(arguments, "passphrase")?, "command": required(arguments, "command")? });
            if let Some(seconds) = arguments.get("timeout_seconds").and_then(Value::as_u64) {
                params["timeout_ms"] = json!(seconds.saturating_mul(1000));
            }
            Ok(("agent_run", params))
        }
        "ssh_history" => {
            let mut params = json!({ "tab": required(arguments, "tab")?, "passphrase": required(arguments, "passphrase")? });
            if let Some(limit) = arguments.get("limit").and_then(Value::as_u64) {
                params["limit"] = json!(limit);
            }
            Ok(("agent_history", params))
        }
        other => Err(format!("Unknown tool '{other}'")),
    }
}

/// Turns a socket error such as `blocked: <reason>` into something the agent can act on.
pub fn explain(error: &str) -> String {
    let (code, text) = error.split_once(": ").unwrap_or(("", error));
    match code {
        "not_granted" => "This tab is not enabled for agents. Ask the user to enable it in the mitm app.".into(),
        "wrong_passphrase" => "Wrong passphrase. Ask the user for the passphrase of this tab.".into(),
        "locked" => "Control of this tab was revoked after too many wrong passphrases. The user must enable it again. Do not retry.".into(),
        "blocked" => format!("Blocked: {text}. If the command is needed, ask the user to switch the tab to Ask or Full."),
        "rejected_by_user" => "The user rejected this command.".into(),
        "busy" => "Another command is running in this tab. Try again shortly.".into(),
        "timeout" => "The command did not finish in time.".into(),
        "sudo_needs_password" => "sudo wants a password and the app holds none. Use a command that needs no sudo password, or ask the user.".into(),
        "disconnected" => format!("The tab is not reachable: {text}"),
        _ => error.to_string(),
    }
}

pub fn render(tool: &str, result: &Value) -> String {
    match tool {
        "ssh_run" => {
            let mut text = result["output"].as_str().unwrap_or_default().to_string();
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            let exit = result["exit"].as_i64().map_or("unknown".to_string(), |code| code.to_string());
            text.push_str(&format!("[exit {exit}"));
            if result["truncated"].as_bool() == Some(true) {
                text.push_str(", output truncated");
            }
            text.push(']');
            if let Some(next) = result["next_passphrase"].as_str() {
                text.push_str(&format!("\n[next passphrase for this tab: {next} - the previous one no longer works]"));
            }
            text
        }
        _ => serde_json::to_string_pretty(result).unwrap_or_default(),
    }
}
