//! What agents ran on one tab, newest first, including the commands that were refused.
use eframe::egui;
use mitm_core::agent_control::{Journal, JournalEntry, Outcome};

use super::agent::mode_label;
use crate::ui::icons;
use crate::ui::theme::Tone;
use crate::widgets::button::icon_button;
use crate::widgets::pills::badge;

const LIMIT: usize = 200;
const COMMAND_CHARS: usize = 70;
const OUTCOMES: [Outcome; 8] = [
    Outcome::Ran,
    Outcome::ApprovedByUser,
    Outcome::RejectedByUser,
    Outcome::BlockedByMode,
    Outcome::NotGranted,
    Outcome::TimedOut,
    Outcome::BadPassphrase,
    Outcome::Failed,
];

#[derive(Default)]
pub struct HistoryView {
    pub open: bool,
    filter: String,
    outcome: Option<Outcome>,
}

fn outcome_label(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Ran => "ran",
        Outcome::ApprovedByUser => "approved",
        Outcome::RejectedByUser => "rejected",
        Outcome::BlockedByMode => "blocked",
        Outcome::NotGranted => "not granted",
        Outcome::TimedOut => "timed out",
        Outcome::BadPassphrase => "bad passphrase",
        Outcome::Failed => "failed",
    }
}

fn outcome_tone(outcome: Outcome) -> Tone {
    match outcome {
        Outcome::Ran => Tone::Success,
        Outcome::ApprovedByUser => Tone::Info,
        Outcome::RejectedByUser | Outcome::TimedOut | Outcome::Failed => Tone::Caution,
        Outcome::BlockedByMode | Outcome::NotGranted | Outcome::BadPassphrase => Tone::Danger,
    }
}

/// Newest first, keeping what matches the text in the agent name or the command and, when set, the outcome.
fn visible<'a>(entries: &'a [JournalEntry], filter: &str, outcome: Option<Outcome>) -> Vec<&'a JournalEntry> {
    let needle = filter.trim().to_lowercase();
    entries
        .iter()
        .rev()
        .filter(|e| outcome.is_none_or(|o| e.outcome == o))
        .filter(|e| needle.is_empty() || e.agent.to_lowercase().contains(&needle) || e.command.to_lowercase().contains(&needle))
        .collect()
}

fn time_of(at_ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(at_ms).map(|t| t.with_timezone(&chrono::Local).format("%H:%M:%S").to_string()).unwrap_or_default()
}

impl HistoryView {
    pub fn show(&mut self, ctx: &egui::Context, id: u64, title: &str, journal: &Journal, tab: &str) {
        let mut open = self.open;
        egui::Window::new(format!("Agent history · {title}")).id(egui::Id::new(("agent_history", id))).open(&mut open).default_width(720.0).show(ctx, |ui| {
            let entries = journal.recent(Some(tab), LIMIT);
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("Filter").desired_width(160.0));
                let selected = self.outcome.map_or("All", outcome_label);
                egui::ComboBox::from_id_salt(("agent_history_outcome", id)).selected_text(selected).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.outcome, None, "All");
                    for outcome in OUTCOMES {
                        ui.selectable_value(&mut self.outcome, Some(outcome), outcome_label(outcome));
                    }
                });
            });
            let rows = visible(&entries, &self.filter, self.outcome);
            egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                egui::Grid::new(("agent_history_grid", id)).striped(true).num_columns(7).show(ui, |ui| {
                    for entry in rows {
                        ui.label(time_of(entry.at_ms));
                        ui.label(&entry.agent);
                        ui.label(entry.mode.map_or("", mode_label));
                        let shown: String = entry.command.chars().take(COMMAND_CHARS).collect();
                        ui.label(egui::RichText::new(shown).monospace()).on_hover_text(&entry.command);
                        badge(ui, outcome_label(entry.outcome), outcome_tone(entry.outcome)).on_hover_text(&entry.detail);
                        ui.label(if entry.output_bytes > 0 { format!("{} B", entry.output_bytes) } else { String::new() });
                        if icon_button(ui, icons::COPY, "Copy command").clicked() {
                            ui.ctx().copy_text(entry.command.clone());
                        }
                        ui.end_row();
                    }
                });
            });
        });
        self.open = open;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(agent: &str, command: &str, outcome: Outcome) -> JournalEntry {
        JournalEntry { at_ms: 0, tab: "t1".into(), agent: agent.into(), mode: None, command: command.into(), outcome, detail: String::new(), output_bytes: 0 }
    }

    fn sample() -> Vec<JournalEntry> {
        vec![entry("claude", "uptime", Outcome::Ran), entry("claude", "rm x", Outcome::BlockedByMode), entry("other", "ls /var", Outcome::Ran)]
    }

    #[test]
    fn newest_comes_first() {
        let entries = sample();
        let commands: Vec<_> = visible(&entries, "", None).iter().map(|e| e.command.as_str()).collect();
        assert_eq!(commands, ["ls /var", "rm x", "uptime"]);
    }

    #[test]
    fn the_filter_matches_agent_or_command_and_the_outcome_narrows_further() {
        let entries = sample();
        assert_eq!(visible(&entries, "OTHER", None).len(), 1);
        assert_eq!(visible(&entries, "ls", None).len(), 1);
        assert_eq!(visible(&entries, "claude", Some(Outcome::BlockedByMode)).len(), 1);
        assert!(visible(&entries, "claude", Some(Outcome::TimedOut)).is_empty());
    }

    #[test]
    fn every_outcome_has_a_label_and_the_filter_lists_them_all() {
        let labels: std::collections::HashSet<_> = OUTCOMES.iter().map(|o| outcome_label(*o)).collect();
        assert_eq!(labels.len(), OUTCOMES.len());
    }
}
