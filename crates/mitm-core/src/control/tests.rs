use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use crate::db::Db;
use crate::state::AppState;
use crate::{EventBus, MitmCore};

struct Client {
    lines: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    write: tokio::net::unix::OwnedWriteHalf,
    next_id: i64,
}

impl Client {
    async fn connect(path: &std::path::Path) -> Self {
        let (read, write) = UnixStream::connect(path).await.unwrap().into_split();
        Self { lines: BufReader::new(read).lines(), write, next_id: 0 }
    }

    async fn raw(&mut self, line: &str) -> Value {
        self.write.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(5), self.lines.next_line()).await.unwrap().unwrap().unwrap();
        serde_json::from_str(&reply).unwrap()
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let reply = self.raw(&json!({ "id": self.next_id, "method": method, "params": params }).to_string()).await;
        assert_eq!(reply["id"], self.next_id);
        reply
    }
}

async fn core_with_server() -> (MitmCore, Client, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("mitm-control-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = Db::new(dir.join("test.db"));
    crate::db::init_database(&db, None).unwrap();
    let (history_tx, _) = mpsc::channel(1);
    let (rewrite_tx, _) = mpsc::channel(1);
    let state = Arc::new(AppState::new(db.clone(), history_tx, rewrite_tx));
    let core = MitmCore { state, event_bus: EventBus::default(), db };
    let socket = dir.join("run").join("control.sock");
    core.start_control_server_at(socket.clone()).await.unwrap();
    let client = Client::connect(&socket).await;
    (core, client, dir)
}

fn insert_flow(core: &MitmCore, id: i64, label: &str, run_id: i64) {
    core.db
        .conn()
        .unwrap()
        .execute(
            "INSERT INTO history (id, method, url, host, status_code, request_headers, response_headers, request_body, response_body, phase, container_label, run_id)
             VALUES (?1, 'GET', 'http://a.test/', 'a.test', 200, '[]', '[]', '', '', 'response', ?2, ?3)",
            rusqlite::params![id, label, run_id],
        )
        .unwrap();
}

#[tokio::test]
async fn socket_is_private_and_status_reports_the_token() {
    let (core, mut client, dir) = core_with_server().await;
    let socket = dir.join("run").join("control.sock");
    assert_eq!(std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::metadata(socket.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);

    let status = client.call("status", Value::Null).await;
    assert_eq!(status["result"]["token"], core.container_proxy_token());
    assert_eq!(status["result"]["listeners"][0]["label"], "default");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn containers_register_rename_run_and_delete_flows() {
    let (core, mut client, dir) = core_with_server().await;
    let mut events = core.event_bus.subscribe();

    assert_eq!(client.call("register_container", json!({ "id": "7", "name": "App A" })).await["result"], json!({}));
    assert_eq!(client.call("start_run", json!({ "id": "7" })).await["result"]["run_id"], 1);
    insert_flow(&core, 1, "App A", 1);
    assert_eq!(client.call("start_run", json!({ "id": "7" })).await["result"]["run_id"], 2);
    insert_flow(&core, 2, "App A", 2);
    insert_flow(&core, 3, "Other", 0);

    client.call("register_container", json!({ "id": "7", "name": "App A · admin" })).await;
    let listed = client.call("list_containers", Value::Null).await;
    assert_eq!(listed["result"], json!([{ "id": "7", "name": "App A · admin", "run_id": 2, "flows": 2 }]));

    let overview: Vec<_> = core.container_overview().into_iter().map(|r| (r.id, r.registered, r.flows)).collect();
    assert_eq!(overview, [("7".to_string(), true, 2), ("Other".to_string(), false, 1)]);

    assert_eq!(client.call("delete_flows", json!({ "id": "7", "run_id": 1 })).await["result"]["deleted"], 1);
    assert_eq!(client.call("delete_flows", json!({ "id": "7" })).await["result"]["deleted"], 1);
    assert_eq!(crate::db::get_history_count(&core.db, None, false).unwrap(), 1);
    loop {
        match events.recv().await.unwrap() {
            crate::CoreEvent::ContainerFlowsDeleted => break,
            crate::CoreEvent::ContainersChanged => {}
            other => panic!("unexpected event {other:?}"),
        }
    }

    client.call("remove_container", json!({ "id": "7" })).await;
    assert_eq!(client.call("list_containers", Value::Null).await["result"], json!([]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn bad_requests_get_errors_and_the_connection_stays_usable() {
    let (_core, mut client, dir) = core_with_server().await;
    assert!(client.raw("not json").await["error"].as_str().unwrap().contains("Invalid JSON"));
    assert!(client.call("nope", Value::Null).await["error"].as_str().unwrap().contains("Unknown method"));
    assert!(client.call("start_run", json!({})).await["error"].as_str().unwrap().contains("Missing 'id'"));
    assert!(client.call("register_container", json!({ "id": "7", "name": " " })).await["error"].is_string());
    assert!(client.call("status", Value::Null).await["result"].is_object());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn restarting_the_server_replaces_a_stale_socket() {
    let (core, _client, dir) = core_with_server().await;
    let socket = dir.join("run").join("control.sock");
    core.start_control_server_at(socket.clone()).await.unwrap();
    let mut again = Client::connect(&socket).await;
    assert!(again.call("status", Value::Null).await["result"].is_object());
    core.stop_control_server().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ca_info_and_pem_come_from_the_current_ca() {
    let _env = crate::ca::DEFAULT_CA_DIR_LOCK.lock().await;
    let data_home = std::env::temp_dir().join(format!("mitm-control-ca-{}", uuid::Uuid::new_v4()));
    std::env::set_var("XDG_DATA_HOME", &data_home);
    let (core, mut client, dir) = core_with_server().await;

    let info = client.call("ca_info", Value::Null).await["result"].clone();
    let pem = client.call("ca_pem", Value::Null).await["result"]["pem"].clone();
    assert!(pem.as_str().unwrap().contains("BEGIN CERTIFICATE"));
    assert_eq!(info["pem"], pem);
    assert_eq!(info["fingerprint"], core.ca_info().unwrap().fingerprint);
    assert_eq!(info["scope"], "global");
    assert_eq!(info["domains"], json!([]));

    core.set_ca_scope(crate::ca::CaScope::domains(&["*.test.example.com"]).unwrap()).await.unwrap();
    let locked = client.call("ca_info", Value::Null).await["result"].clone();
    assert_eq!(locked["scope"], "domains");
    assert_eq!(locked["domains"], json!(["test.example.com"]));
    assert_ne!(locked["fingerprint"], info["fingerprint"]);

    let mut subscriber = Client::connect(&dir.join("run").join("control.sock")).await;
    assert_eq!(subscriber.call("subscribe", Value::Null).await["result"], json!({}));
    core.regenerate_ca().await.unwrap();
    let line = tokio::time::timeout(Duration::from_secs(5), subscriber.lines.next_line()).await.unwrap().unwrap().unwrap();
    let event: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(event["event"], "ca_rotated");
    assert_eq!(event["data"]["old_fingerprint"], locked["fingerprint"]);
    assert_eq!(event["data"]["fingerprint"], core.ca_info().unwrap().fingerprint);
    assert_eq!(event["data"]["domains"], json!(["test.example.com"]));
    assert!(event["data"]["pem"].as_str().unwrap().contains("BEGIN CERTIFICATE"));
    assert!(subscriber.call("status", Value::Null).await["result"].is_object());
    assert!(data_home.join("mitm").join("ca").join("ca.crt").exists());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&data_home);
}

mod agent {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::agent_control::host::{AgentHost, BoxFuture, ConfirmRequest, ExecError, RunOutput, TabInfo, Transfer, Transferred};
    use crate::agent_control::{Mode, Outcome};

    const PHRASE: &str = "orchid-falcon-7";

    #[derive(Default)]
    struct FakeHost {
        approve: AtomicBool,
        closed: AtomicBool,
    }

    impl AgentHost for FakeHost {
        fn tabs(&self) -> Vec<TabInfo> {
            vec![
                TabInfo { tab: "t1".into(), server: "web".into(), connected: true },
                TabInfo { tab: "t2".into(), server: "db".into(), connected: true },
            ]
        }

        fn run(&self, _tab: &str, _agent: &str, command: &str, _timeout: Duration) -> BoxFuture<Result<RunOutput, ExecError>> {
            let result = match command {
                "uptime" => Ok(RunOutput { text: "up 3 days\n".into(), exit: Some(0), truncated: false }),
                "sleep" => Err(ExecError::TimedOut),
                _ => Ok(RunOutput { text: "x".repeat(300 << 10), exit: Some(1), truncated: false }),
            };
            Box::pin(async move { result })
        }

        fn can_transfer(&self, _tab: &str) -> Result<(), ExecError> {
            match self.closed.load(Ordering::Relaxed) {
                true => Err(ExecError::Failed("The run connection is not open".into())),
                false => Ok(()),
            }
        }

        fn transfer(&self, _tab: &str, _agent: &str, transfer: Transfer, _timeout: Duration) -> BoxFuture<Result<Transferred, ExecError>> {
            let result = match transfer.remote.as_str() {
                "/missing" => Err(ExecError::Failed("No such file".into())),
                _ => Ok(Transferred { local: "/dl/file".into(), remote: transfer.remote.clone() }),
            };
            Box::pin(async move { result })
        }

        fn confirm(&self, _request: ConfirmRequest) -> BoxFuture<bool> {
            let answer = self.approve.load(Ordering::Relaxed);
            Box::pin(async move { answer })
        }
    }

    async fn setup() -> (MitmCore, Client, std::path::PathBuf, Arc<FakeHost>) {
        let (core, client, dir) = core_with_server().await;
        let host = Arc::new(FakeHost::default());
        core.set_agent_host(host.clone());
        core.state.agent_grants.allow("t1", "claude-code", PHRASE, None).unwrap();
        (core, client, dir, host)
    }

    fn run_params(command: &str) -> Value {
        json!({ "tab": "t1", "passphrase": PHRASE, "command": command })
    }

    fn run_with(passphrase: &str, command: &str) -> Value {
        json!({ "tab": "t1", "passphrase": passphrase, "command": command })
    }

    fn next_of(reply: &Value) -> String {
        reply["result"]["next_passphrase"].as_str().unwrap_or_else(|| panic!("no next passphrase in {reply}")).to_string()
    }

    fn error_of(reply: &Value) -> &str {
        reply["error"].as_str().unwrap_or_else(|| panic!("expected an error, got {reply}"))
    }

    #[tokio::test]
    async fn tabs_report_enabled_only_for_granted_ones() {
        let (_core, mut client, dir, _host) = setup().await;
        let reply = client.call("agent_tabs", Value::Null).await;
        assert_eq!(
            reply["result"],
            json!([
                { "tab": "t1", "server": "web", "connected": true, "enabled": true },
                { "tab": "t2", "server": "db", "connected": true, "enabled": false },
            ])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_ungranted_tab_and_a_wrong_passphrase_are_refused_and_journaled() {
        let (core, mut client, dir, _host) = setup().await;
        let reply = client.call("agent_run", json!({ "tab": "t2", "passphrase": PHRASE, "command": "uptime" })).await;
        assert!(error_of(&reply).starts_with("not_granted"));
        let reply = client.call("agent_run", json!({ "tab": "t1", "passphrase": "guess-guess", "command": "uptime" })).await;
        assert!(error_of(&reply).starts_with("wrong_passphrase"));
        let outcomes: Vec<_> = core.state.agent_journal.recent(None, 10).into_iter().map(|e| e.outcome).collect();
        assert_eq!(outcomes, [Outcome::NotGranted, Outcome::BadPassphrase]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn five_wrong_passphrases_lock_the_tab() {
        let (core, mut client, dir, _host) = setup().await;
        for _ in 0..4 {
            let reply = client.call("agent_run", json!({ "tab": "t1", "passphrase": "guess-guess", "command": "uptime" })).await;
            assert!(error_of(&reply).starts_with("wrong_passphrase"));
        }
        let reply = client.call("agent_run", json!({ "tab": "t1", "passphrase": "guess-guess", "command": "uptime" })).await;
        assert!(error_of(&reply).starts_with("locked"));
        assert_eq!(core.state.agent_grants.mode("t1"), None);
        assert!(error_of(&client.call("agent_run", run_params("uptime")).await).starts_with("not_granted"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_only_runs_a_listing_and_blocks_a_write() {
        let (core, mut client, dir, _host) = setup().await;
        let ok = client.call("agent_run", run_params("uptime")).await;
        let next = next_of(&ok);
        assert_eq!(ok["result"], json!({ "agent": "claude-code", "mode": "read_only", "output": "up 3 days\n", "exit": 0, "truncated": false, "next_passphrase": next }));
        let blocked = client.call("agent_run", run_with(&next, "rm -rf /tmp/x")).await;
        assert!(error_of(&blocked).starts_with("blocked"));
        let outcomes: Vec<_> = core.state.agent_journal.recent(Some("t1"), 10).into_iter().map(|e| e.outcome).collect();
        assert_eq!(outcomes, [Outcome::Ran, Outcome::BlockedByMode]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ask_mode_runs_read_only_at_once_and_asks_for_the_rest() {
        let (core, mut client, dir, host) = setup().await;
        core.state.agent_grants.set_mode("t1", Mode::Ask).unwrap();
        let read = client.call("agent_run", run_params("uptime")).await;
        assert_eq!(read["result"]["output"], "up 3 days\n");
        let next = next_of(&read);
        let rejected = client.call("agent_run", run_with(&next, "make")).await;
        assert!(error_of(&rejected).starts_with("rejected_by_user"));
        host.approve.store(true, Ordering::Relaxed);
        let approved = client.call("agent_run", run_with(&next, "make")).await;
        assert_eq!(approved["result"]["exit"], 1);
        let outcomes: Vec<_> = core.state.agent_journal.recent(Some("t1"), 10).into_iter().map(|e| e.outcome).collect();
        assert_eq!(outcomes, [Outcome::Ran, Outcome::RejectedByUser, Outcome::ApprovedByUser]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn transfer_params(passphrase: &str, direction: &str, remote: &str) -> Value {
        json!({ "tab": "t1", "passphrase": passphrase, "direction": direction, "local": "/home/me/a.txt", "remote": remote })
    }

    #[tokio::test]
    async fn read_only_blocks_transfers() {
        let (core, mut client, dir, host) = setup().await;
        host.approve.store(true, Ordering::Relaxed);
        let reply = client.call("agent_transfer", transfer_params(PHRASE, "download", "/etc/hosts")).await;
        assert!(error_of(&reply).starts_with("blocked"));
        assert_eq!(core.state.agent_journal.recent(Some("t1"), 10)[0].outcome, Outcome::BlockedByMode);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn full_mode_downloads_freely_but_the_user_approves_every_upload() {
        let (core, mut client, dir, host) = setup().await;
        core.state.agent_grants.set_mode("t1", Mode::Full).unwrap();
        let down = client.call("agent_transfer", transfer_params(PHRASE, "download", "/etc/hosts")).await;
        assert_eq!(down["result"]["local"], "/dl/file");
        let next = next_of(&down);
        let refused = client.call("agent_transfer", transfer_params(&next, "upload", "/srv/a.txt")).await;
        assert!(error_of(&refused).starts_with("rejected_by_user"));
        host.approve.store(true, Ordering::Relaxed);
        let up = client.call("agent_transfer", transfer_params(&next, "upload", "/srv/a.txt")).await;
        assert_eq!(up["result"]["remote"], "/srv/a.txt");
        let outcomes: Vec<_> = core.state.agent_journal.recent(Some("t1"), 10).into_iter().map(|e| e.outcome).collect();
        assert_eq!(outcomes, [Outcome::Ran, Outcome::RejectedByUser, Outcome::ApprovedByUser]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pre_approved_copies_skip_the_dialog_but_read_only_still_refuses_them() {
        let (core, mut client, dir, _host) = setup().await;
        core.state.agent_grants.set_copies_preapproved("t1", true);
        let blocked = client.call("agent_transfer", transfer_params(PHRASE, "upload", "/srv/a.txt")).await;
        assert!(error_of(&blocked).starts_with("blocked"));
        core.state.agent_grants.set_mode("t1", Mode::Ask).unwrap();
        let up = client.call("agent_transfer", transfer_params(PHRASE, "upload", "/srv/a.txt")).await;
        assert_eq!(up["result"]["remote"], "/srv/a.txt");
        assert_eq!(core.state.agent_journal.recent(Some("t1"), 10).last().unwrap().outcome, Outcome::Ran);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_new_grant_starts_without_pre_approval() {
        let (core, _client, dir, _host) = setup().await;
        core.state.agent_grants.set_copies_preapproved("t1", true);
        core.state.agent_grants.allow("t1", "claude-code", PHRASE, None).unwrap();
        assert!(!core.state.agent_grants.copies_preapproved("t1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_copy_with_no_open_connection_is_refused_before_the_user_is_asked() {
        let (core, mut client, dir, host) = setup().await;
        core.state.agent_grants.set_mode("t1", Mode::Full).unwrap();
        host.closed.store(true, Ordering::Relaxed);
        host.approve.store(true, Ordering::Relaxed);
        let reply = client.call("agent_transfer", transfer_params(PHRASE, "upload", "/srv/a.txt")).await;
        assert!(error_of(&reply).starts_with("failed"));
        assert_eq!(core.state.agent_grants.mode("t1"), Some(Mode::Full));
        let outcomes: Vec<_> = core.state.agent_journal.recent(Some("t1"), 10).into_iter().map(|e| e.outcome).collect();
        assert_eq!(outcomes, [Outcome::Failed]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_failed_transfer_does_not_revoke_the_tab() {
        let (core, mut client, dir, _host) = setup().await;
        core.state.agent_grants.set_mode("t1", Mode::Full).unwrap();
        let reply = client.call("agent_transfer", transfer_params(PHRASE, "download", "/missing")).await;
        assert!(error_of(&reply).starts_with("failed"));
        assert_eq!(core.state.agent_grants.mode("t1"), Some(Mode::Full));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_used_passphrase_stops_working() {
        let (_core, mut client, dir, _host) = setup().await;
        let first = client.call("agent_run", run_params("uptime")).await;
        assert!(error_of(&client.call("agent_run", run_params("uptime")).await).starts_with("wrong_passphrase"));
        assert!(client.call("agent_run", run_with(&next_of(&first), "uptime")).await["result"].is_object());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn full_mode_runs_anything_and_output_past_the_cap_is_cut() {
        let (core, mut client, dir, _host) = setup().await;
        core.state.agent_grants.set_mode("t1", Mode::Full).unwrap();
        let reply = client.call("agent_run", run_params("make")).await;
        assert_eq!(reply["result"]["output"].as_str().unwrap().len(), 256 << 10);
        assert_eq!(reply["result"]["truncated"], true);
        assert_eq!(reply["result"]["exit"], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn multi_line_commands_and_timeouts_are_reported() {
        let (core, mut client, dir, _host) = setup().await;
        core.state.agent_grants.set_mode("t1", Mode::Full).unwrap();
        assert!(error_of(&client.call("agent_run", run_params("ls\nrm x")).await).starts_with("bad_request"));
        assert!(error_of(&client.call("agent_run", run_params("sleep")).await).starts_with("timeout"));
        assert_eq!(core.state.agent_journal.recent(Some("t1"), 10)[0].outcome, Outcome::TimedOut);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn history_needs_the_passphrase_and_lists_that_tab_only() {
        let (core, mut client, dir, _host) = setup().await;
        let next = next_of(&client.call("agent_run", run_params("uptime")).await);
        client.call("agent_run", run_with(&next, "rm x")).await;
        core.state.agent_grants.allow("t2", "other", "another-phrase", None).unwrap();
        client.call("agent_run", json!({ "tab": "t2", "passphrase": "another-phrase", "command": "uptime" })).await;

        let reply = client.call("agent_history", json!({ "tab": "t1", "passphrase": next })).await;
        let commands: Vec<_> = reply["result"].as_array().unwrap().iter().map(|e| e["command"].as_str().unwrap()).collect();
        assert_eq!(commands, ["uptime", "rm x"]);
        assert!(!reply.to_string().contains(PHRASE));
        assert!(error_of(&client.call("agent_history", json!({ "tab": "t1", "passphrase": PHRASE })).await).starts_with("wrong_passphrase"));
        assert!(error_of(&client.call("agent_history", json!({ "tab": "t1", "passphrase": "guess-guess" })).await).starts_with("wrong_passphrase"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
