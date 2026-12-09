//! The question an agent's command raises in ask mode. It is answered only here, by the user: the control socket has no
//! call that answers it, and a request nobody answers counts as a rejection.
use eframe::egui::{self, RichText};
use mitm_core::agent_control::host::ConfirmRequest;
use mitm_core::agent_control::Grants;
use tokio::sync::oneshot;

use crate::widgets::button::primary;

/// Buttons accept clicks only after this long, so a keystroke or click meant for something else cannot approve.
const FOCUS_DELAY_SECS: f64 = 0.4;

struct Pending {
    request: ConfirmRequest,
    reply: oneshot::Sender<bool>,
    since: f64,
}

#[derive(Default)]
pub struct Confirms {
    queue: Vec<Pending>,
    show_escaped: bool,
}

/// The command with control characters and non-ASCII spelled out, when it has any; they can hide what a command does.
pub fn escaped(command: &str) -> Option<String> {
    let plain = command.chars().all(|c| c.is_ascii() && !c.is_ascii_control());
    (!plain).then(|| command.chars().map(|c| if c.is_ascii() && !c.is_ascii_control() { c.to_string() } else { c.escape_unicode().to_string() }).collect())
}

impl Confirms {
    pub fn add(&mut self, request: ConfirmRequest, reply: oneshot::Sender<bool>, now: f64) {
        self.queue.push(Pending { request, reply, since: now });
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Drops what nobody waits for any more (the agent gave up) and what belongs to a tab that is no longer granted.
    pub fn prune(&mut self, grants: &Grants) {
        self.queue.retain(|p| !p.reply.is_closed() && grants.mode(&p.request.tab).is_some());
    }

    fn answer(&mut self, approved: bool) {
        if !self.queue.is_empty() {
            let _ = self.queue.remove(0).reply.send(approved);
            self.show_escaped = false;
        }
    }

    fn ready(&self, now: f64) -> bool {
        self.queue.first().is_some_and(|p| now - p.since >= FOCUS_DELAY_SECS)
    }

    pub fn show(&mut self, ctx: &egui::Context, server_of: impl Fn(&str) -> String) {
        let Some(first) = self.queue.first() else { return };
        let now = ctx.input(|i| i.time);
        let ready = self.ready(now);
        if !ready {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        let (agent, server, command) = (first.request.agent.clone(), server_of(&first.request.tab), first.request.command.clone());
        let waiting = self.queue.len() - 1;
        let alternative = escaped(&command);
        let mut approved = None;
        egui::Window::new(format!("{agent} wants to run on {server}"))
            .id(egui::Id::new("agent_confirm"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.set_max_width(560.0);
                let shown = match (&alternative, self.show_escaped) {
                    (Some(escaped), true) => escaped,
                    _ => &command,
                };
                egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(shown).monospace()).wrap().selectable(true));
                });
                if alternative.is_some() {
                    ui.horizontal(|ui| {
                        ui.colored_label(ui.visuals().warn_fg_color, "Hidden characters");
                        ui.checkbox(&mut self.show_escaped, "Spell out");
                    });
                }
                ui.horizontal(|ui| {
                    if ui.button("Reject").clicked() {
                        approved = Some(false);
                    }
                    if ui.add_enabled(ready, primary(ui, "Run")).clicked() {
                        approved = Some(true);
                    }
                    if waiting > 0 {
                        ui.weak(format!("+{waiting}"));
                    }
                });
            });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            approved = Some(false);
        }
        if let Some(approved) = approved {
            self.answer(approved);
        }
    }
}

struct SudoAsk {
    server: String,
    command: String,
    reply: oneshot::Sender<Option<String>>,
    password: String,
    reveal: bool,
    focused: bool,
}

/// The sudo password an agent's command needs, asked here instead of in the terminal. It goes back to the waiting worker
/// and nowhere else; no answer, or Esc, means none.
#[derive(Default)]
pub struct SudoAsks {
    queue: Vec<SudoAsk>,
}

impl SudoAsks {
    pub fn add(&mut self, server: String, command: String, reply: oneshot::Sender<Option<String>>) {
        self.queue.push(SudoAsk { server, command, reply, password: String::new(), reveal: false, focused: false });
    }

    pub fn prune(&mut self) {
        self.queue.retain(|a| !a.reply.is_closed());
    }

    fn answer(&mut self, password: Option<String>) {
        if !self.queue.is_empty() {
            let _ = self.queue.remove(0).reply.send(password);
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        let Some(ask) = self.queue.first_mut() else { return };
        let (mut submit, mut cancel) = (false, false);
        egui::Window::new(format!("sudo password for {}", ask.server)).id(egui::Id::new("agent_sudo")).order(egui::Order::Foreground).anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO).collapsible(false).resizable(false).show(ctx, |ui| {
            ui.set_max_width(480.0);
            ui.add(egui::Label::new(RichText::new(&ask.command).monospace()).wrap());
            ui.horizontal(|ui| {
                let edit = ui.add(egui::TextEdit::singleline(&mut ask.password).password(!ask.reveal).hint_text("sudo password"));
                if !std::mem::replace(&mut ask.focused, true) {
                    edit.request_focus();
                }
                if ui.small_button(if ask.reveal { "Hide" } else { "Show" }).clicked() {
                    ask.reveal = !ask.reveal;
                }
                submit = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            });
            ui.horizontal(|ui| {
                submit |= ui.add_enabled(!ask.password.is_empty(), egui::Button::new("Continue")).clicked();
                cancel = ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape));
            });
        });
        if cancel {
            self.answer(None);
        } else if submit {
            let password = std::mem::take(&mut ask.password);
            self.answer(Some(password));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(tab: &str, command: &str) -> ConfirmRequest {
        ConfirmRequest { tab: tab.into(), agent: "claude-code".into(), command: command.into() }
    }

    fn granted(tab: &str) -> Grants {
        let grants = Grants::default();
        grants.allow(tab, "claude-code", "orchid-falcon-7", None).unwrap();
        grants
    }

    fn queue(confirms: &mut Confirms, tab: &str, command: &str, now: f64) -> oneshot::Receiver<bool> {
        let (reply, answer) = oneshot::channel();
        confirms.add(request(tab, command), reply, now);
        answer
    }

    #[test]
    fn requests_are_answered_in_order() {
        let mut confirms = Confirms::default();
        let (mut first, mut second) = (queue(&mut confirms, "t1", "ls", 0.0), queue(&mut confirms, "t1", "pwd", 0.0));
        confirms.answer(true);
        confirms.answer(false);
        assert_eq!((first.try_recv(), second.try_recv()), (Ok(true), Ok(false)));
        assert!(confirms.is_empty());
    }

    #[test]
    fn the_buttons_wait_before_they_take_clicks() {
        let mut confirms = Confirms::default();
        let _kept = queue(&mut confirms, "t1", "ls", 10.0);
        assert!(!confirms.ready(10.1));
        assert!(confirms.ready(10.5));
    }

    #[test]
    fn revoking_the_tab_rejects_its_pending_requests() {
        let grants = granted("t1");
        let mut confirms = Confirms::default();
        let mut pending = queue(&mut confirms, "t1", "ls", 0.0);
        confirms.prune(&grants);
        assert_eq!(confirms.queue.len(), 1);
        grants.revoke("t1");
        confirms.prune(&grants);
        assert!(confirms.is_empty());
        assert!(matches!(pending.try_recv(), Err(oneshot::error::TryRecvError::Closed)));
    }

    #[test]
    fn a_request_the_agent_gave_up_on_is_dropped() {
        let grants = granted("t1");
        let mut confirms = Confirms::default();
        drop(queue(&mut confirms, "t1", "ls", 0.0));
        confirms.prune(&grants);
        assert!(confirms.is_empty());
    }

    #[test]
    fn escape_rejects_and_enter_does_not_approve() {
        let ctx = egui::Context::default();
        let mut confirms = Confirms::default();
        let mut answer = queue(&mut confirms, "t1", "ls", 0.0);
        let press = |key| egui::RawInput {
            events: vec![egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }],
            ..Default::default()
        };
        let mut frame = |key| ctx.run_ui(press(key), |ui| confirms.show(ui.ctx(), |t| t.to_string())).textures_delta.clear();
        frame(egui::Key::Enter);
        assert!(answer.try_recv().is_err());
        frame(egui::Key::Escape);
        assert_eq!(answer.try_recv(), Ok(false));
    }

    #[test]
    fn hidden_characters_are_spelled_out() {
        assert_eq!(escaped("ls -la /var"), None);
        assert_eq!(escaped("ls\u{202e}x").as_deref(), Some("ls\\u{202e}x"));
        assert_eq!(escaped("cat \u{43a}").as_deref(), Some("cat \\u{43a}"));
    }
}
