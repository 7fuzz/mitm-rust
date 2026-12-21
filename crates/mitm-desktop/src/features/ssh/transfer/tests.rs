use std::os::unix::fs::PermissionsExt;

use super::*;

fn copy(target: &Target, transfer: &Transfer, timeout: Duration, tools: &Tools) -> Result<Transferred, Error> {
    super::copy(target, transfer, timeout, tools, &mut |_| {})
}

struct Rig {
    dir: PathBuf,
    tools: Tools,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Fake `ssh` and `scp`: the first answers the control check with `check_exit`, the second records its arguments in
/// `scp-args`, writes `copied` into the destination folder when it is one, and exits with `scp_exit`.
fn rig(check_exit: i32, scp_body: &str) -> Rig {
    let dir = std::env::temp_dir().join(format!("mitm-transfer-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    script(&dir.join("ssh"), &format!("exit {check_exit}"));
    script(&dir.join("scp"), scp_body);
    let tools = Tools { ssh: dir.join("ssh").to_string_lossy().into(), scp: dir.join("scp").to_string_lossy().into(), downloads: dir.join("downloads") };
    Rig { dir, tools }
}

fn recording_scp(dir: &Path) -> String {
    format!("printf '%s\\n' \"$@\" > {0}/scp-args\nfor last; do :; done\ncase \"$last\" in */) echo hi > \"${{last}}copied\";; esac", dir.display())
}

fn target() -> Target {
    let server = Server { name: "web".into(), host: "10.0.0.5".into(), user: "deploy".into(), port: Some(2222), ..Server::default() };
    Target::of(&server, Path::new("/run/x"))
}

fn upload(local: &str) -> Transfer {
    Transfer { direction: Direction::Upload, local: local.into(), remote: "/srv/a.txt".into(), recursive: false }
}

fn download(remote: &str) -> Transfer {
    Transfer { direction: Direction::Download, local: String::new(), remote: remote.into(), recursive: false }
}

#[test]
fn nothing_is_copied_when_no_connection_is_open() {
    let rig = rig(255, "touch scp-ran");
    let file = rig.dir.join("a.txt");
    std::fs::write(&file, "x").unwrap();
    let result = copy(&target(), &upload(&file.to_string_lossy()), Duration::from_secs(5), &rig.tools);
    assert!(matches!(result, Err(Error::NotConnected(_))));
    assert!(!rig.dir.join("scp-ran").exists());
}

#[test]
fn a_copy_reuses_the_connection_and_can_never_dial() {
    let rig = rig(0, "");
    script(&rig.dir.join("scp"), &recording_scp(&rig.dir));
    let file = rig.dir.join("a.txt");
    std::fs::write(&file, "x").unwrap();
    let done = copy(&target(), &upload(&file.to_string_lossy()), Duration::from_secs(5), &rig.tools).ok().unwrap();
    assert_eq!(done.remote, "/srv/a.txt");
    let args: Vec<String> = std::fs::read_to_string(rig.dir.join("scp-args")).unwrap().lines().map(String::from).collect();
    for option in ["ControlMaster=no", "ControlPath=/run/x/%C", "ProxyCommand=false", "BatchMode=yes"] {
        assert!(args.contains(&option.to_string()), "{option} missing from {args:?}");
    }
    let dashes = args.iter().position(|a| a == "--").unwrap();
    assert_eq!(args[dashes + 1..], [file.to_string_lossy().to_string(), "deploy@10.0.0.5:/srv/a.txt".to_string()]);
    assert!(args.windows(2).any(|w| w == ["-P", "2222"]));
    assert!(!args.contains(&"-r".to_string()));
}

#[test]
fn a_folder_is_sent_recursively_and_a_missing_file_is_reported_before_scp_runs() {
    let rig = rig(0, "");
    script(&rig.dir.join("scp"), &recording_scp(&rig.dir));
    let folder = rig.dir.join("site");
    std::fs::create_dir(&folder).unwrap();
    copy(&target(), &upload(&folder.to_string_lossy()), Duration::from_secs(5), &rig.tools).ok().unwrap();
    assert!(std::fs::read_to_string(rig.dir.join("scp-args")).unwrap().lines().any(|a| a == "-r"));
    std::fs::remove_file(rig.dir.join("scp-args")).unwrap();
    let missing = copy(&target(), &upload("/nonexistent/file"), Duration::from_secs(5), &rig.tools);
    assert!(matches!(missing, Err(Error::Failed(m)) if m.contains("does not exist")));
    assert!(!rig.dir.join("scp-args").exists());
}

#[test]
fn a_download_lands_in_its_own_new_folder_under_the_downloads_root() {
    let rig = rig(0, "");
    script(&rig.dir.join("scp"), &recording_scp(&rig.dir));
    let first = copy(&target(), &download("/etc/hosts"), Duration::from_secs(5), &rig.tools).ok().unwrap();
    std::thread::sleep(Duration::from_millis(5));
    let second = copy(&target(), &download("/etc/hosts"), Duration::from_secs(5), &rig.tools).ok().unwrap();
    assert!(first.local.starts_with(&*rig.tools.downloads.join("web").to_string_lossy()), "{}", first.local);
    assert_ne!(first.local, second.local);
    assert_eq!(std::fs::read_to_string(&first.local).unwrap().trim(), "hi");
    let args = std::fs::read_to_string(rig.dir.join("scp-args")).unwrap();
    assert!(args.contains("deploy@10.0.0.5:/etc/hosts"));
}

#[test]
fn what_scp_says_comes_back_when_it_fails() {
    let rig = rig(0, "echo 'scp: /nope: No such file or directory' >&2\nexit 1");
    let result = copy(&target(), &download("/nope"), Duration::from_secs(5), &rig.tools);
    assert!(matches!(result, Err(Error::Failed(m)) if m.contains("No such file")));
}

#[test]
fn a_copy_that_hangs_is_killed_at_the_deadline() {
    let rig = rig(0, "sleep 30");
    let started = Instant::now();
    let result = copy(&target(), &download("/big"), Duration::from_millis(300), &rig.tools);
    assert!(matches!(result, Err(Error::TimedOut)));
    assert!(started.elapsed() < Duration::from_secs(5));
}

fn available(program: &str) -> bool {
    Command::new(program).arg("-V").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
}

struct Loopback {
    dir: PathBuf,
    sshd: std::process::Child,
    port: u16,
}

impl Drop for Loopback {
    fn drop(&mut self) {
        let _ = Command::new("ssh").args(["-O", "exit", "-o"]).arg(format!("ControlPath={}/%C", self.dir.join("mux").display())).args(["-p", &self.port.to_string(), "127.0.0.1"]).output();
        let _ = self.sshd.kill();
        let _ = self.sshd.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// An sshd of the test's own on 127.0.0.1 that accepts one throwaway key for the current user; none when this machine
/// cannot run one, so the test skips.
fn loopback() -> Option<Loopback> {
    if !available("sshd") && !std::path::Path::new("/usr/sbin/sshd").exists() || !available("ssh-keygen") {
        return None;
    }
    let dir = std::env::temp_dir().join(format!("mitm-loop-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("mux")).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let keygen = |name: &str| Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-f"]).arg(dir.join(name)).status().unwrap().success();
    if !keygen("host") || !keygen("user") {
        return None;
    }
    std::fs::copy(dir.join("user.pub"), dir.join("authorized_keys")).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let config = format!(
        "Port {port}\nListenAddress 127.0.0.1\nHostKey {0}/host\nPidFile none\nAuthorizedKeysFile {0}/authorized_keys\nStrictModes no\nUsePAM no\nPasswordAuthentication no\nSubsystem sftp internal-sftp\n",
        dir.display()
    );
    std::fs::write(dir.join("sshd_config"), config).unwrap();
    let sshd_program = if available("sshd") { "sshd" } else { "/usr/sbin/sshd" };
    let sshd = Command::new(sshd_program).arg("-D").arg("-f").arg(dir.join("sshd_config")).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()?;
    let loopback = Loopback { dir, sshd, port };
    for _ in 0..50 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return Some(loopback);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

fn open_master(loopback: &Loopback) -> bool {
    Command::new("ssh")
        .args(["-f", "-N", "-i"])
        .arg(loopback.dir.join("user"))
        .args(["-o", "IdentitiesOnly=yes", "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "BatchMode=yes", "-o", "ControlMaster=yes", "-o", "ControlPersist=30"])
        .arg("-o")
        .arg(format!("ControlPath={}/%C", loopback.dir.join("mux").display()))
        .args(["-p", &loopback.port.to_string(), "127.0.0.1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn files_travel_both_ways_over_a_real_connection_and_never_without_one() {
    let Some(loopback) = loopback() else { return };
    let server = Server { name: "loop".into(), host: "127.0.0.1".into(), port: Some(loopback.port), ..Server::default() };
    let target = Target::of(&server, &loopback.dir.join("mux"));
    let work = loopback.dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let tools = Tools { downloads: loopback.dir.join("downloads"), ..Tools::default() };
    let source = work.join("up.txt");
    std::fs::write(&source, "payload").unwrap();
    let remote = work.join("remote.txt");
    let send = upload(&source.to_string_lossy());
    let send = Transfer { remote: remote.to_string_lossy().into(), ..send };

    assert!(matches!(copy(&target, &send, Duration::from_secs(20), &tools), Err(Error::NotConnected(_))), "no connection is open yet");
    assert!(!remote.exists());

    if !open_master(&loopback) {
        return;
    }
    copy(&target, &send, Duration::from_secs(20), &tools).ok().expect("upload over the open connection");
    assert_eq!(std::fs::read_to_string(&remote).unwrap(), "payload");

    let got = copy(&target, &download(&remote.to_string_lossy()), Duration::from_secs(20), &tools).ok().expect("download");
    assert_eq!(std::fs::read_to_string(&got.local).unwrap(), "payload");

    let tree = work.join("tree");
    std::fs::create_dir_all(tree.join("inner")).unwrap();
    std::fs::write(tree.join("inner/f"), "deep").unwrap();
    let sent = Transfer { remote: work.join("tree-copy").to_string_lossy().into(), ..upload(&tree.to_string_lossy()) };
    copy(&target, &sent, Duration::from_secs(20), &tools).ok().expect("folder upload");
    assert_eq!(std::fs::read_to_string(work.join("tree-copy/inner/f")).unwrap(), "deep");

    let missing = copy(&target, &download(&work.join("nope").to_string_lossy()), Duration::from_secs(20), &tools);
    assert!(matches!(missing, Err(Error::Failed(_))));
}

#[test]
fn a_forward_can_be_added_to_and_dropped_from_a_live_connection() {
    use std::io::Read;
    let Some(loopback) = loopback() else { return };
    let server = Server { name: "loop".into(), host: "127.0.0.1".into(), port: Some(loopback.port), ..Server::default() };
    let target = Target::of(&server, &loopback.dir.join("mux"));
    if !open_master(&loopback) {
        return;
    }
    let local = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let spec = format!("127.0.0.1:{local}:127.0.0.1:{}", loopback.port);
    let ssh = |operation: &str| Command::new("ssh").args(target.forward_args(operation, &spec)).stdin(Stdio::null()).output().unwrap();
    let banner = || {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", local)).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        let mut text = [0u8; 4];
        stream.read_exact(&mut text).ok()?;
        Some(text)
    };
    assert!(banner().is_none());
    assert!(ssh("forward").status.success());
    assert_eq!(banner(), Some(*b"SSH-"));
    assert!(ssh("cancel").status.success());
    assert!(banner().is_none());
}

#[test]
fn scps_meter_is_read_into_file_percent_speed_and_eta() {
    let meter = parse_meter("big file.iso      45% 1234KB   1.2MB/s   00:03 ETA").unwrap();
    assert_eq!((meter.file.as_str(), meter.percent, meter.size.as_str(), meter.speed.as_str(), meter.eta.as_str()), ("big file.iso", 45, "1234KB", "1.2MB/s", "00:03"));
    assert_eq!(parse_meter("scp: /nope: No such file or directory"), None);
    assert_eq!(parse_meter("progress 140% x"), None);
}

#[test]
fn progress_reaches_the_caller_while_the_copy_runs() {
    let rig = rig(0, "printf 'a.bin   50%%  5MB 1MB/s 00:05 ETA\\r'; sleep 0.3; printf 'a.bin  100%% 10MB 1MB/s 00:00\\n'");
    let mut seen = Vec::new();
    let file = rig.dir.join("a.txt");
    std::fs::write(&file, "x").unwrap();
    super::copy(&target(), &upload(&file.to_string_lossy()), Duration::from_secs(10), &rig.tools, &mut |p| seen.push(p.percent)).ok().unwrap();
    assert_eq!(seen, [50, 100]);
}
