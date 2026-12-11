use eframe::egui;
use mitm_core::agent_control;
use mitm_core::db::Db;

use super::SshState;
use crate::ui::icons;
use crate::widgets::button::icon_button;

pub fn show(ui: &mut egui::Ui, state: &mut SshState, db: &Db) {
    let Some(grants) = state.agent.as_ref().map(|a| a.grants.clone()) else { return };
    ui.strong("Agent allowlist");
    ui.weak("Commands an agent can run in Ask mode without asking. Matches from the first word on, so \"git pull\" also allows \"git pull --ff-only\".");
    let mut entries = grants.allowlist();
    let mut changed = false;
    let mut remove = None;
    for (index, entry) in entries.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.monospace(entry);
            if icon_button(ui, icons::X, "Remove").clicked() {
                remove = Some(index);
            }
        });
    }
    if let Some(index) = remove {
        entries.remove(index);
        changed = true;
    }
    ui.horizontal(|ui| {
        let input = ui.add(egui::TextEdit::singleline(&mut state.allow_input).hint_text("systemctl restart nginx").desired_width(280.0));
        let submitted = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (ui.button("Add").clicked() || submitted) && !state.allow_input.trim().is_empty() {
            let entry = state.allow_input.split_whitespace().collect::<Vec<_>>().join(" ");
            if !entries.contains(&entry) {
                entries.push(entry);
                changed = true;
            }
            state.allow_input.clear();
        }
    });
    if changed {
        state.allow_error = agent_control::save_allowlist(db, &entries).err();
        grants.set_allowlist(entries);
    }
    if let Some(error) = &state.allow_error {
        ui.colored_label(ui.visuals().error_fg_color, error);
    }
}
