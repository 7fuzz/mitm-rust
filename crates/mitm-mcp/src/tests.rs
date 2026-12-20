use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;

use serde_json::{json, Value};

use super::*;

const PHRASE: &str = "orchid-falcon-7";

fn ask(server: &Server, method: &str, params: Value) -> Value {
    server.handle_line(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string()).unwrap()
}

fn call(server: &Server, tool: &str, arguments: Value) -> Value {
    ask(server, "tools/call", json!({ "name": tool, "arguments": arguments }))["result"].clone()
}

fn text_of(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

/// A socket that records what it was asked and answers with `reply`.
fn fake_app(reply: Value) -> (Server, std::thread::JoinHandle<Value>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("mitm-mcp-{}", std::process::id())).join(format!("{:x}", rand_suffix()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("control.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let handle = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        let mut stream = stream;
        writeln!(stream, "{}", json!({ "id": request["id"], "result": reply.get("result"), "error": reply.get("error") })).unwrap();
        request
    });
    (Server::new(path.clone()), handle, dir)
}

fn rand_suffix() -> usize {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn error_reply(text: &str) -> Value {
    json!({ "error": text })
}

#[test]
fn initialize_and_tools_list_have_the_expected_shape() {
    let server = Server::new("/nonexistent".into());
    let init = ask(&server, "initialize", json!({ "protocolVersion": "2024-11-05", "clientInfo": { "name": "t" } }));
    assert_eq!(init["result"]["capabilities"], json!({ "tools": {} }));
    assert_eq!(init["result"]["serverInfo"]["name"], "mitm-ssh");
    let tools = ask(&server, "tools/list", Value::Null);
    let names: Vec<_> = tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["ssh_tabs", "ssh_run", "ssh_upload", "ssh_download", "ssh_history"]);
    assert_eq!(ask(&server, "ping", Value::Null)["result"], json!({}));
}

#[test]
fn notifications_get_no_reply() {
    let server = Server::new("/nonexistent".into());
    assert!(server.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
    assert!(server.handle_line("").is_none());
    assert_eq!(server.handle_line("nope").unwrap()["error"]["code"], -32700);
}

#[test]
fn ssh_run_maps_to_agent_run_and_renders_output_and_exit() {
    let (server, handle, dir) = fake_app(json!({ "result": { "agent": "a", "mode": "read_only", "output": "up 3 days", "exit": 0, "truncated": false } }));
    let result = call(&server, "ssh_run", json!({ "tab": "t1", "passphrase": PHRASE, "command": "uptime", "timeout_seconds": 5 }));
    assert_eq!(result["isError"], false);
    assert_eq!(text_of(&result), "up 3 days\n[exit 0]");
    let sent = handle.join().unwrap();
    assert_eq!(sent["method"], "agent_run");
    assert_eq!(sent["params"], json!({ "tab": "t1", "passphrase": PHRASE, "command": "uptime", "timeout_ms": 5000 }));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn ssh_tabs_and_history_map_to_their_methods() {
    let (server, handle, dir) = fake_app(json!({ "result": [] }));
    call(&server, "ssh_tabs", Value::Null);
    assert_eq!(handle.join().unwrap()["method"], "agent_tabs");
    let (server, handle, dir2) = fake_app(json!({ "result": [] }));
    call(&server, "ssh_history", json!({ "tab": "t1", "passphrase": PHRASE, "limit": 10 }));
    let sent = handle.join().unwrap();
    assert_eq!((sent["method"].as_str().unwrap(), sent["params"]["limit"].as_u64().unwrap()), ("agent_history", 10));
    let _ = (std::fs::remove_dir_all(dir), std::fs::remove_dir_all(dir2));
}

#[test]
fn every_error_code_becomes_advice_the_agent_can_act_on() {
    let cases = [
        ("not_granted: x", "enable it"),
        ("wrong_passphrase: x", "passphrase"),
        ("locked: x", "Do not retry"),
        ("blocked: only reads are allowed", "Ask or Full"),
        ("rejected_by_user: x", "rejected"),
        ("busy: x", "Another command"),
        ("timeout: x", "did not finish"),
        ("sudo_needs_password: x", "sudo"),
    ];
    for (error, expected) in cases {
        let (server, handle, dir) = fake_app(error_reply(error));
        let result = call(&server, "ssh_run", json!({ "tab": "t1", "passphrase": PHRASE, "command": "ls" }));
        handle.join().unwrap();
        assert_eq!(result["isError"], true, "{error}");
        assert!(text_of(&result).contains(expected), "{error}: {}", text_of(&result));
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn a_stopped_app_gives_a_clear_error() {
    let server = Server::new("/nonexistent/control.sock".into());
    let result = call(&server, "ssh_tabs", Value::Null);
    assert_eq!(result["isError"], true);
    assert!(text_of(&result).contains("not running"));
}

#[test]
fn missing_arguments_are_reported_without_touching_the_socket() {
    let server = Server::new("/nonexistent/control.sock".into());
    let result = call(&server, "ssh_run", json!({ "tab": "t1", "command": "ls" }));
    assert_eq!(text_of(&result), "Missing 'passphrase'");
}

#[test]
fn the_passphrase_never_shows_up_in_any_output() {
    let (server, handle, dir) = fake_app(error_reply("wrong_passphrase: Wrong passphrase"));
    let reply = server.handle_line(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "ssh_run", "arguments": { "tab": "t1", "passphrase": PHRASE, "command": "ls" } } }).to_string()).unwrap();
    handle.join().unwrap();
    assert!(!reply.to_string().contains(PHRASE));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn ssh_run_hands_the_next_passphrase_to_the_agent() {
    let (server, _handle, dir) = fake_app(json!({ "result": { "agent": "a", "mode": "full", "output": "ok", "exit": 0, "truncated": false, "next_passphrase": "aaaa-bbbb" } }));
    let result = call(&server, "ssh_run", json!({ "tab": "t1", "passphrase": PHRASE, "command": "ls" }));
    assert!(text_of(&result).contains("next passphrase for this tab: aaaa-bbbb"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_download_asks_the_app_to_transfer_and_reports_where_it_landed() {
    let (server, _handle, dir) = fake_app(json!({ "result": { "agent": "a", "mode": "full", "local": "/dl/web/hosts", "remote": "/etc/hosts", "next_passphrase": "aaaa-bbbb" } }));
    let reply = call(&server, "ssh_download", json!({ "tab": "t1", "passphrase": PHRASE, "remote": "/etc/hosts" }));
    let text = reply["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("Copied /etc/hosts to /dl/web/hosts"), "{text}");
    assert!(text.contains("aaaa-bbbb"));
    let _ = std::fs::remove_dir_all(&dir);
}
