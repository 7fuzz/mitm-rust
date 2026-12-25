use std::path::PathBuf;
use std::process::Command;

use super::*;
use crate::features::ssh::run::RunShell;

struct Rig {
    exec: Arc<TabExec>,
    events: mpsc::UnboundedReceiver<UiEvent>,
    dir: Option<PathBuf>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(dir) = &self.dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn rig_with(command: Command, dir: Option<PathBuf>) -> Rig {
    let ctx = egui::Context::default();
    let shell = SharedShell::with(RunShell::spawn(command, (), &ctx).unwrap());
    let (sender, events) = mpsc::unbounded_channel();
    Rig { exec: TabExec::new("ssh:web#0".into(), Server::default(), shell, ctx, sender), events, dir }
}

fn rig() -> Rig {
    rig_with(Command::new("bash"), None)
}

fn fake_sudo_rig() -> Rig {
    let dir = std::env::temp_dir().join(format!("mitm-fake-sudo-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("sudo");
    let body = "#!/bin/sh\nif [ \"$1\" = -A ]; then\n  pw=$(\"$SUDO_ASKPASS\")\n  shift\n  [ \"$pw\" = hunter2 ] || { echo 'Sorry, try again.' >&2; echo 'sudo: 1 incorrect password attempt' >&2; exit 1; }\n  exec \"$@\"\nfi\nif [ \"$1\" = -S ]; then\n  read pw\n  shift 3\n  [ \"$pw\" = hunter2 ] || { echo 'Sorry, try again.' >&2; echo 'sudo: 1 incorrect password attempt' >&2; exit 1; }\n  exec \"$@\"\nfi\necho 'sudo: a password is required' >&2\nexit 1\n";
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut command = Command::new("bash");
    command.env("PATH", format!("{}:{}", dir.display(), std::env::var("PATH").unwrap_or_default()));
    rig_with(command, Some(dir))
}

#[tokio::test]
async fn an_agent_never_opens_the_connection_itself() {
    let ctx = egui::Context::default();
    let shell = SharedShell::default();
    let (sender, _events) = mpsc::unbounded_channel();
    let exec = TabExec::new("ssh:web#0".into(), Server { name: "web".into(), host: "h".into(), ..Server::default() }, shell.clone(), ctx, sender);
    let result = exec.run("claude", "uptime", Duration::from_secs(5)).await;
    assert_eq!(result, Err(ExecError::Disconnected(crate::features::ssh::run::NOT_CONNECTED.into())));
    assert!(!shell.exists());
}

#[tokio::test]
async fn a_connection_the_user_closed_is_not_reopened_by_the_agent() {
    let rig = rig();
    rig.exec.shell().kill();
    let result = rig.exec.run("claude", "uptime", Duration::from_secs(5)).await;
    assert_eq!(result, Err(ExecError::Disconnected(crate::features::ssh::run::NOT_CONNECTED.into())));
    assert!(!rig.exec.shell().exists());
}

#[tokio::test]
async fn an_agent_copy_never_opens_the_connection_either() {
    let ctx = egui::Context::default();
    let shell = SharedShell::default();
    let (sender, _events) = mpsc::unbounded_channel();
    let exec = TabExec::new("ssh:web#0".into(), Server { name: "web".into(), host: "h".into(), ..Server::default() }, shell.clone(), ctx, sender);
    let copy = Transfer { direction: mitm_core::agent_control::host::Direction::Download, local: String::new(), remote: "/etc/hosts".into(), recursive: false };
    let result = exec.transfer("claude", copy, Duration::from_secs(5)).await;
    assert_eq!(result, Err(ExecError::Failed(crate::features::ssh::run::NOT_CONNECTED.into())));
    assert!(!shell.exists());
}

const WAIT: Duration = Duration::from_secs(20);

/// Answers every sudo question with `password`, or declines when it is `None`.
fn answer_sudo(rig: &mut Rig, password: Option<&'static str>) -> tokio::task::JoinHandle<mpsc::UnboundedReceiver<UiEvent>> {
    let (_, mut placeholder) = mpsc::unbounded_channel();
    std::mem::swap(&mut rig.events, &mut placeholder);
    tokio::spawn(async move {
        while let Some(event) = placeholder.recv().await {
            match event {
                UiEvent::NeedSudo { reply, .. } => {
                    let _ = reply.send(password.map(str::to_string));
                    break;
                }
                _ => continue,
            }
        }
        placeholder
    })
}

fn ran_blocks(events: &mut mpsc::UnboundedReceiver<UiEvent>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let UiEvent::Ran { run, .. } = event {
            out.push((run.block.clone(), run.output.clone()));
        }
    }
    out
}

#[tokio::test]
async fn a_command_returns_its_output_and_exit_code_and_is_handed_to_the_history() {
    let mut rig = rig();
    let out = rig.exec.run("claude", "echo hi; echo oops >&2; (exit 4)", WAIT).await.unwrap();
    assert_eq!(out, RunOutput { text: "hi\noops\n".into(), exit: Some(4), truncated: false });
    let Some(UiEvent::Ran { tab, run }) = rig.events.recv().await else { panic!("no history event") };
    assert_eq!(tab, "ssh:web#0");
    assert_eq!(run.agent.as_deref(), Some("claude"));
    assert_eq!(run.block, "echo hi; echo oops >&2; (exit 4)");
}

#[tokio::test]
async fn commands_for_one_tab_wait_their_turn_instead_of_being_refused() {
    let rig = rig();
    let (a, b) = tokio::join!(rig.exec.run("claude", "sleep 0.2; echo first", WAIT), rig.exec.run("claude", "echo second", WAIT));
    assert_eq!(a.unwrap().text, "first\n");
    assert_eq!(b.unwrap().text, "second\n");
}

#[tokio::test]
async fn a_caller_that_gives_up_while_waiting_never_runs() {
    let rig = rig();
    let marker = std::env::temp_dir().join(format!("mitm-never-{}", uuid::Uuid::new_v4()));
    let slow = rig.exec.run("claude", "sleep 0.5", WAIT);
    let impatient = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = tokio::time::timeout(Duration::from_millis(100), rig.exec.run("claude", &format!("touch {}", marker.display()), WAIT)).await;
    };
    let (slow, _) = tokio::join!(slow, impatient);
    slow.unwrap();
    assert_eq!(rig.exec.run("claude", "echo after", WAIT).await.unwrap().text, "after\n");
    assert!(!marker.exists());
}

#[tokio::test]
async fn a_command_past_its_timeout_is_stopped_and_reported() {
    let rig = rig();
    assert_eq!(rig.exec.run("claude", "sleep 30", Duration::from_millis(200)).await, Err(ExecError::TimedOut));
}

#[tokio::test]
async fn a_finished_session_refuses_commands() {
    let rig = rig();
    rig.exec.set_ended(true);
    assert!(matches!(rig.exec.run("claude", "echo hi", WAIT).await, Err(ExecError::Disconnected(_))));
}

#[tokio::test]
async fn the_current_command_is_visible_while_it_runs() {
    let rig = rig();
    assert_eq!(rig.exec.current(), None);
    let (result, seen) = tokio::join!(rig.exec.run("claude", "sleep 0.3", WAIT), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        rig.exec.current()
    });
    result.unwrap();
    assert_eq!(seen.as_deref(), Some("sleep 0.3"));
    assert_eq!(rig.exec.current(), None);
}

#[tokio::test]
async fn a_command_that_needs_sudo_waits_for_the_password_then_runs_and_the_password_stays_out_of_sight() {
    let mut rig = fake_sudo_rig();
    let asking = answer_sudo(&mut rig, Some("hunter2"));
    let out = rig.exec.run("claude", "sudo -n echo rooted", WAIT).await.unwrap();
    rig.events = asking.await.unwrap();
    assert_eq!(out.text, "rooted\n");
    assert!(rig.exec.shell().has_sudo());
    let shown: String = ran_blocks(&mut rig.events).into_iter().map(|(block, output)| format!("{block}{output}")).collect();
    assert!(!shown.contains("hunter2"));
    assert_eq!(rig.exec.run("claude", "sudo echo again", WAIT).await.unwrap().text, "again\n");
}

#[tokio::test]
async fn sudo_failing_behind_a_pipe_still_gets_the_password() {
    let mut rig = fake_sudo_rig();
    let asking = answer_sudo(&mut rig, Some("hunter2"));
    let out = rig.exec.run("claude", "sudo echo rooted | head -3", WAIT).await.unwrap();
    rig.events = asking.await.unwrap();
    assert_eq!(out.text, "rooted\n");
}

#[tokio::test]
async fn declining_the_prompt_or_a_wrong_password_reports_sudo_needs_password() {
    let mut rig = fake_sudo_rig();
    let asking = answer_sudo(&mut rig, None);
    assert_eq!(rig.exec.run("claude", "sudo ls", WAIT).await, Err(ExecError::SudoNeedsPassword));
    rig.events = asking.await.unwrap();
    assert!(!rig.exec.shell().has_sudo());
    let asking = answer_sudo(&mut rig, Some("wrong"));
    assert_eq!(rig.exec.run("claude", "sudo ls", WAIT).await, Err(ExecError::SudoNeedsPassword));
    asking.await.unwrap();
    assert!(!rig.exec.shell().has_sudo());
}

#[tokio::test]
async fn forgetting_the_password_removes_the_function_from_the_shell() {
    let mut rig = fake_sudo_rig();
    let asking = answer_sudo(&mut rig, Some("hunter2"));
    rig.exec.run("claude", "sudo true", WAIT).await.unwrap();
    asking.await.unwrap();
    rig.exec.shell().forget_sudo();
    let out = rig.exec.run("claude", "echo \"[${__mitm_sudo_pw-unset}] $(type -t sudo)\"", WAIT).await.unwrap();
    assert_eq!(out.text, "[unset] file\n");
}

#[tokio::test]
async fn sudo_works_for_children_that_are_not_bash_and_leaves_nothing_after_forgetting() {
    let mut rig = fake_sudo_rig();
    let asking = answer_sudo(&mut rig, Some("hunter2"));
    let out = rig.exec.run("claude", "sh -c 'sudo echo from-sh'; echo x | xargs -I{} sudo echo from-xargs", WAIT).await.unwrap();
    asking.await.unwrap();
    assert_eq!(out.text, "from-sh\nfrom-xargs\n");
    let dir = rig.exec.run("claude", "echo $__mitm_sudo_dir", WAIT).await.unwrap().text.trim().to_string();
    assert!(std::path::Path::new(&dir).exists());
    rig.exec.shell().forget_sudo();
    let after = rig.exec.run("claude", "echo \"[$PATH]\"", WAIT).await.unwrap().text;
    assert!(!std::path::Path::new(&dir).exists());
    assert!(!after.contains(&dir), "{after}");
}

#[tokio::test]
async fn pagers_are_off_in_the_remote_shell() {
    let rig = rig();
    assert_eq!(rig.exec.run("claude", "echo $PAGER $SYSTEMD_PAGER", WAIT).await.unwrap().text, "cat cat\n");
}

#[test]
fn terminal_escapes_are_stripped_from_what_the_agent_sees() {
    assert_eq!(strip_ansi("\x1b[1;31mred\x1b[0m \x1b]0;title\x07plain \x1b]8;;u\x1b\\link"), "red plain link");
}
