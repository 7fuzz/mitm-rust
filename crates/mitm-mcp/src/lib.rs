//! A stdio MCP server that turns tool calls into control-socket calls. It keeps no state and no secrets: the app owns
//! every decision, and the passphrase is passed through untouched.
mod tools;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

const PROTOCOL_VERSION: &str = "2024-11-05";
// An ask-mode command waits up to two minutes for the user, then runs for up to two more.
const REPLY_WAIT: Duration = Duration::from_secs(270);

pub fn default_socket_path() -> PathBuf {
    dirs::runtime_dir().or_else(dirs::data_local_dir).unwrap_or_else(|| PathBuf::from(".")).join("mitm").join("control.sock")
}

pub struct Server {
    socket: PathBuf,
}

impl Server {
    pub fn new(socket: PathBuf) -> Self {
        Self { socket }
    }

    pub fn handle_line(&self, line: &str) -> Option<Value> {
        if line.trim().is_empty() {
            return None;
        }
        let request: Value = match serde_json::from_str(line) {
            Ok(request) => request,
            Err(e) => return Some(failure(Value::Null, -32700, &format!("Invalid JSON: {e}"))),
        };
        let id = request.get("id").cloned()?;
        let params = request.get("params").cloned().unwrap_or(Value::Null);
        let reply = match request.get("method").and_then(Value::as_str).unwrap_or("") {
            "initialize" => Ok(json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "mitm-ssh", "version": env!("CARGO_PKG_VERSION") },
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools::definitions() })),
            "tools/call" => Ok(self.call_tool(&params)),
            other => Err(format!("Unknown method '{other}'")),
        };
        Some(match reply {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(message) => failure(id, -32601, &message),
        })
    }

    fn call_tool(&self, params: &Value) -> Value {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
        let outcome = tools::request(name, &arguments).and_then(|(method, args)| self.ask(method, args).map(|result| (name, result)));
        match outcome {
            Ok((name, result)) => tool_text(&tools::render(name, &result), false),
            Err(message) => tool_text(&message, true),
        }
    }

    fn ask(&self, method: &str, params: Value) -> Result<Value, String> {
        let mut stream = UnixStream::connect(&self.socket).map_err(|_| "mitm is not running. Ask the user to start the app.".to_string())?;
        stream.set_read_timeout(Some(REPLY_WAIT)).map_err(|e| e.to_string())?;
        let request = json!({ "id": 1, "method": method, "params": params });
        writeln!(stream, "{request}").map_err(|e| e.to_string())?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).map_err(|e| format!("No answer from mitm: {e}"))?;
        let reply: Value = serde_json::from_str(&line).map_err(|_| "mitm closed the connection without an answer".to_string())?;
        match reply.get("error").and_then(Value::as_str) {
            Some(error) => Err(tools::explain(error)),
            None => Ok(reply.get("result").cloned().unwrap_or(Value::Null)),
        }
    }
}

fn failure(id: Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tool_text(text: &str, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

#[cfg(test)]
mod tests;
