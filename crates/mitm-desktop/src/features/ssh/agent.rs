//! Per-session control of what an agent may do in that tab. This tab is the only place a grant changes; nothing that
//! arrives on the control socket can open it, enable a tab or change a mode.
use std::time::Duration;

use eframe::egui::{self, RichText};
use mitm_core::agent_control::{Grants, Mode};

use crate::ui::icons;
use crate::widgets::button::{danger_filled, icon_button};
use crate::widgets::segmented::segmented;

#[derive(Clone, Copy, Default, PartialEq)]
enum Expiry {
    #[default]
    HalfHour,
    TwoHours,
    WhileOpen,
}

impl Expiry {
    fn label(self) -> &'static str {
        match self {
            Expiry::HalfHour => "30 minutes",
            Expiry::TwoHours => "2 hours",
            Expiry::WhileOpen => "Until the tab closes",
        }
    }

    fn ttl(self) -> Option<Duration> {
        match self {
            Expiry::HalfHour => Some(Duration::from_secs(30 * 60)),
            Expiry::TwoHours => Some(Duration::from_secs(2 * 3600)),
            Expiry::WhileOpen => None,
        }
    }
}

#[derive(Default)]
pub struct AgentUi {
    name: String,
    passphrase: String,
    reveal: bool,
    expiry: Expiry,
    /// The passphrase shown is always the grant's current one, since it changes after every command the agent runs.
    shows_key: bool,
    fixed_key: bool,
    agent: Option<String>,
    confirm_full: bool,
    error: Option<String>,
}

pub fn mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::ReadOnly => "Read-only",
        Mode::Ask => "Ask",
        Mode::Full => "Full",
    }
}

fn random_passphrase() -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    raw[..20].as_bytes().chunks(5).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("-")
}

/// Per-tab switches for what the agent may do without asking; they exist only while the tab is granted.
pub fn show_settings(ui: &mut egui::Ui, grants: &Grants, tab: &str) {
    let Some(mode) = grants.mode(tab) else {
        ui.weak("Enable agent access first");
        return;
    };
    let mut preapproved = grants.copies_preapproved(tab);
    let toggle = ui.add_enabled(mode != Mode::ReadOnly, egui::Checkbox::new(&mut preapproved, "Copy files without asking"));
    if toggle.on_disabled_hover_text("Copies need Ask or Full").on_hover_text("The agent uploads and downloads with scp without waiting for your approval").changed() {
        grants.set_copies_preapproved(tab, preapproved);
    }
}

impl AgentUi {
    pub fn named(name: &str) -> Self {
        Self { name: name.chars().take(40).collect(), ..Self::default() }
    }

    /// The agent's name and mode while the tab is granted; forgets what it held once the grant is gone.
    pub fn granted(&mut self, grants: &Grants, tab: &str) -> Option<(String, Mode)> {
        match (grants.mode(tab), &self.agent) {
            (Some(mode), Some(agent)) => Some((agent.clone(), mode)),
            _ => {
                self.agent = None;
                self.shows_key = false;
                self.confirm_full = false;
                None
            }
        }
    }

    fn enable(&mut self, grants: &Grants, tab: &str) {
        match grants.allow(tab, &self.name, &self.passphrase, self.expiry.ttl()) {
            Ok(()) => {
                grants.set_rotating(tab, !self.fixed_key);
                self.agent = Some(self.name.trim().to_string());
                self.shows_key = true;
                self.passphrase.clear();
                self.reveal = false;
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Called only by an explicit group launch, whose saved settings name the requested access.
    pub(super) fn enable_group(&mut self, grants: &Grants, tab: &str, name: &str, mode: Mode, ttl: Option<Duration>, rotating: bool) -> Result<(), String> {
        let passphrase = zeroize::Zeroizing::new(random_passphrase());
        grants.allow(tab, name, &passphrase, ttl)?;
        grants.set_rotating(tab, rotating);
        if let Err(error) = grants.set_mode(tab, mode) { grants.revoke(tab); return Err(error.to_string()); }
        self.agent = Some(name.trim().to_string());
        self.shows_key = true;
        Ok(())
    }

    fn choose_mode(&mut self, grants: &Grants, tab: &str, mode: Mode) {
        if mode == Mode::Full {
            self.confirm_full = true;
        } else {
            self.confirm_full = false;
            let _ = grants.set_mode(tab, mode);
        }
    }

    fn confirm_full_mode(&mut self, grants: &Grants, tab: &str) {
        self.confirm_full = false;
        let _ = grants.set_mode(tab, Mode::Full);
    }

    pub fn revoke(&mut self, grants: &Grants, tab: &str) {
        grants.revoke(tab);
        self.granted(grants, tab);
    }

    pub fn show(&mut self, ui: &mut egui::Ui, grants: &Grants, tab: &str, connected: bool) {
        match self.granted(grants, tab) {
            Some((agent, mode)) => self.granted_view(ui, grants, tab, &agent, mode),
            None => self.enable_view(ui, grants, tab, connected),
        }
    }

    fn enable_view(&mut self, ui: &mut egui::Ui, grants: &Grants, tab: &str, connected: bool) {
        ui.add(egui::TextEdit::singleline(&mut self.name).hint_text("Agent name").char_limit(40));
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.passphrase).password(!self.reveal).hint_text("Passphrase"));
            let (icon, hover) = if self.reveal { (icons::EYE_SLASH, "Hide") } else { (icons::EYE, "Show") };
            if icon_button(ui, icon, hover).clicked() {
                self.reveal = !self.reveal;
            }
            if icon_button(ui, icons::ARROW_CLOCKWISE, "Generate").clicked() {
                self.passphrase = random_passphrase();
                self.reveal = true;
            }
        });
        let mut rotate = !self.fixed_key;
        if ui.checkbox(&mut rotate, "New passphrase after every command").changed() {
            self.fixed_key = !rotate;
        }
        egui::ComboBox::from_id_salt("agent_expiry").selected_text(self.expiry.label()).show_ui(ui, |ui| {
            for expiry in [Expiry::HalfHour, Expiry::TwoHours, Expiry::WhileOpen] {
                ui.selectable_value(&mut self.expiry, expiry, expiry.label());
            }
        });
        let ready = !self.name.trim().is_empty() && !self.passphrase.trim().is_empty() && connected;
        let why = if connected { "Name and passphrase are required" } else { "Press Connect first; an agent can only use an open connection" };
        if ui.add_enabled(ready, egui::Button::new("Enable")).on_disabled_hover_text(why).clicked() {
            self.enable(grants, tab);
        }
        if !connected {
            ui.weak("Connect first");
        }
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }

    fn granted_view(&mut self, ui: &mut egui::Ui, grants: &Grants, tab: &str, agent: &str, mode: Mode) {
        ui.label(RichText::new(agent).strong());
        if let Some(passphrase) = grants.current_passphrase(tab).filter(|_| self.shows_key) {
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(RichText::new(&passphrase).monospace()).selectable(true));
                if icon_button(ui, icons::COPY, "Copy").clicked() {
                    ui.ctx().copy_text(passphrase);
                }
                if icon_button(ui, icons::EYE_SLASH, "Hide").clicked() {
                    self.shows_key = false;
                }
            });
        }
        let mut chosen = if self.confirm_full { Mode::Full } else { mode };
        let options = [(Mode::ReadOnly, mode_label(Mode::ReadOnly)), (Mode::Ask, mode_label(Mode::Ask)), (Mode::Full, mode_label(Mode::Full))];
        if segmented(ui, &mut chosen, &options) {
            self.choose_mode(grants, tab, chosen);
        }
        if self.confirm_full {
            ui.horizontal(|ui| {
                if ui.add(danger_filled(ui, "Run anything")).clicked() {
                    self.confirm_full_mode(grants, tab);
                }
                if ui.button("Cancel").clicked() {
                    self.confirm_full = false;
                }
            });
        }
        if ui.button("Revoke").clicked() {
            self.revoke(grants, tab);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAB: &str = "ssh:web#1";

    fn filled(name: &str, passphrase: &str) -> AgentUi {
        AgentUi { name: name.into(), passphrase: passphrase.into(), ..AgentUi::default() }
    }

    #[test]
    fn group_grants_use_independent_passphrases_and_requested_settings() {
        let grants = Grants::default();
        let mut one = AgentUi::default();
        let mut two = AgentUi::default();
        one.enable_group(&grants, "ssh:one", "agent", Mode::Full, None, true).unwrap();
        two.enable_group(&grants, "ssh:two", "agent", Mode::Full, None, true).unwrap();
        let first = grants.current_passphrase("ssh:one").unwrap();
        let second = grants.current_passphrase("ssh:two").unwrap();
        assert_ne!(first, second);
        assert_eq!(grants.mode("ssh:one"), Some(Mode::Full));
        grants.revoke("ssh:one");
        assert_eq!(grants.authenticate("ssh:two", &second), Ok("agent".into()));
    }

    #[test]
    fn enabling_grants_read_only_and_reveals_the_passphrase() {
        let grants = Grants::default();
        let mut ui = filled(" claude-code ", " orchid-falcon-7 ");
        ui.enable(&grants, TAB);
        assert_eq!(ui.granted(&grants, TAB), Some(("claude-code".to_string(), Mode::ReadOnly)));
        assert!(ui.shows_key);
        assert_eq!(grants.current_passphrase(TAB).as_deref(), Some("orchid-falcon-7"));
        assert!(ui.passphrase.is_empty());
        assert_eq!(grants.authenticate(TAB, "orchid-falcon-7"), Ok("claude-code".to_string()));
    }

    #[test]
    fn the_name_starts_as_the_server_name() {
        assert_eq!(AgentUi::named("web").name, "web");
    }

    #[test]
    fn the_passphrase_shown_follows_each_rotation() {
        let grants = Grants::default();
        let mut ui = filled("claude-code", "orchid-falcon-7");
        ui.enable(&grants, TAB);
        let next = grants.rotate(TAB, "orchid-falcon-7", "ls").unwrap();
        assert_eq!(grants.current_passphrase(TAB), Some(next));
    }

    #[test]
    fn a_fixed_key_keeps_the_passphrase_the_user_chose() {
        let grants = Grants::default();
        let mut ui = AgentUi { fixed_key: true, ..filled("claude-code", "orchid-falcon-7") };
        ui.enable(&grants, TAB);
        assert_eq!(grants.rotate(TAB, "orchid-falcon-7", "ls"), None);
        assert_eq!(grants.current_passphrase(TAB).as_deref(), Some("orchid-falcon-7"));
    }

    #[test]
    fn weak_input_is_refused_and_nothing_is_granted() {
        let grants = Grants::default();
        let mut ui = filled("claude-code", "short");
        ui.enable(&grants, TAB);
        assert!(ui.error.is_some());
        assert_eq!(grants.mode(TAB), None);
        assert_eq!(ui.granted(&grants, TAB), None);
    }

    #[test]
    fn full_needs_a_second_step_and_other_modes_apply_at_once() {
        let grants = Grants::default();
        let mut ui = filled("claude-code", "orchid-falcon-7");
        ui.enable(&grants, TAB);
        ui.choose_mode(&grants, TAB, Mode::Full);
        assert_eq!(grants.mode(TAB), Some(Mode::ReadOnly));
        ui.confirm_full_mode(&grants, TAB);
        assert_eq!(grants.mode(TAB), Some(Mode::Full));
        ui.choose_mode(&grants, TAB, Mode::Ask);
        assert_eq!(grants.mode(TAB), Some(Mode::Ask));
        assert!(!ui.confirm_full);
    }

    #[test]
    fn revoking_or_losing_the_grant_forgets_the_agent_and_the_passphrase() {
        let grants = Grants::default();
        let mut ui = filled("claude-code", "orchid-falcon-7");
        ui.enable(&grants, TAB);
        grants.revoke(TAB);
        assert_eq!(ui.granted(&grants, TAB), None);
        assert!(!ui.shows_key && ui.agent.is_none());
    }

    #[test]
    fn generated_passphrases_are_long_enough_and_differ() {
        let (a, b) = (random_passphrase(), random_passphrase());
        assert!(a.len() >= 8 && a != b);
        assert!(Grants::default().allow(TAB, "x", &a, None).is_ok());
    }
}
