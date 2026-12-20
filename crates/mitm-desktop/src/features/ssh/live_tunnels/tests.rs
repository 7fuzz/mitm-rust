use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use super::*;
use crate::features::ssh::store::Server;

struct Rig {
    dir: PathBuf,
    env: Env,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A fake `ssh` that logs every call; `check` answers only from the `ready_after`-th call on.
fn rig(ready_after: u32, alive: bool) -> Rig {
    let dir = std::env::temp_dir().join(format!("mitm-live-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("ssh");
    let body = format!(
        "#!/bin/sh\necho \"$@\" >> {0}/calls\ncase \"$2\" in check) n=$(wc -l < {0}/checks 2>/dev/null || echo 0); echo x >> {0}/checks; [ \"$n\" -ge {ready_after} ] || exit 255;; esac\n",
        dir.display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let tools = Tools { ssh: script.to_string_lossy().into(), ..Tools::default() };
    Rig { dir, env: Env { tools, alive: Arc::new(move || alive) } }
}

fn target() -> Target {
    Target::of(&Server { name: "web".into(), host: "10.0.0.5".into(), user: "deploy".into(), port: Some(2222), ..Server::default() }, std::path::Path::new("/run/x"))
}

fn tunnel(local_port: u16) -> Tunnel {
    Tunnel { name: "minio".into(), local_port, remote_port: 9001, ..Tunnel::default() }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn calls(rig: &Rig) -> Vec<String> {
    std::fs::read_to_string(rig.dir.join("calls")).unwrap_or_default().lines().map(String::from).collect()
}

#[test]
fn a_forward_is_added_to_the_open_connection_once_it_answers() {
    let rig = rig(2, true);
    let port = free_port();
    forward(&target(), &tunnel(port), &rig.env).unwrap();
    let calls = calls(&rig);
    let last = calls.last().unwrap();
    assert!(last.starts_with("-O forward"), "{last}");
    assert!(last.contains(&format!("-L 127.0.0.1:{port}:127.0.0.1:9001")));
    assert!(last.contains("ControlMaster=no") && last.contains("ProxyCommand=false") && last.ends_with("deploy@10.0.0.5"));
    assert_eq!(calls.iter().filter(|c| c.starts_with("-O check")).count(), 3);
}

#[test]
fn a_closed_connection_ends_the_wait_without_forwarding() {
    let rig = rig(1000, false);
    assert_eq!(forward(&target(), &tunnel(free_port()), &rig.env), Err("The connection closed".into()));
    assert!(calls(&rig).iter().all(|c| c.starts_with("-O check")));
}

#[test]
fn a_taken_local_port_is_reported_and_never_forwarded() {
    let rig = rig(0, true);
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port();
    assert_eq!(forward(&target(), &tunnel(port), &rig.env), Err(format!("Port {port} is in use")));
    assert!(calls(&rig).iter().all(|c| !c.starts_with("-O forward")));
}

#[test]
fn disconnecting_cancels_that_forward_and_nothing_is_listed_afterwards() {
    let rig = rig(0, true);
    let ctx = egui::Context::default();
    let mut live = LiveTunnels::default();
    let port = free_port();
    live.target = Some(target());
    live.open(&target(), tunnel(port), false, rig.env.clone(), &ctx);
    for _ in 0..100 {
        if *live.items[0].state.lock().unwrap() == State::Up {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(*live.items[0].state.lock().unwrap(), State::Up);
    live.open(&target(), tunnel(port), false, rig.env.clone(), &ctx);
    assert_eq!(live.len(), 1);
    live.close(0);
    assert_eq!(live.len(), 0);
}

#[test]
fn a_draft_needs_two_valid_ports_and_names_itself_by_its_local_port() {
    let mut draft = Draft { local: "9000".into(), remote: "9001".into(), ..Draft::default() };
    let tunnel = draft.tunnel().unwrap();
    assert_eq!((tunnel.name.as_str(), tunnel.remote_host.as_str()), (":9000", "127.0.0.1"));
    draft.remote = "0".into();
    assert!(draft.tunnel().is_err());
}

#[test]
fn nothing_is_forwarded_while_the_connection_is_closed() {
    let ctx = egui::Context::default();
    let mut live = LiveTunnels::default();
    live.sync(&SharedShell::default(), &[tunnel(free_port())], &ctx);
    assert_eq!(live.len(), 0);
    assert!(!live.defaults_done);
}
