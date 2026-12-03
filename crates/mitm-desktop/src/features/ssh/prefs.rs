use mitm_terminal::Theme;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TerminalTheme {
    #[default]
    FollowApp,
    Dark,
    Light,
}

impl TerminalTheme {
    const ALL: [TerminalTheme; 3] = [TerminalTheme::FollowApp, TerminalTheme::Dark, TerminalTheme::Light];

    fn label(self) -> &'static str {
        match self {
            TerminalTheme::FollowApp => "Follow app theme",
            TerminalTheme::Dark => "Dark",
            TerminalTheme::Light => "Light",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SshPrefs {
    pub font_size: f32,
    pub scrollback: usize,
    pub copy_on_select: bool,
    pub copy_run_output: bool,
    pub theme: TerminalTheme,
}

impl Default for SshPrefs {
    fn default() -> Self {
        Self { font_size: 14.0, scrollback: 10_000, copy_on_select: true, copy_run_output: true, theme: TerminalTheme::default() }
    }
}

impl SshPrefs {
    pub fn theme(&self, app_is_dark: bool) -> Theme {
        let dark = match self.theme {
            TerminalTheme::FollowApp => app_is_dark,
            TerminalTheme::Dark => true,
            TerminalTheme::Light => false,
        };
        Theme { copy_on_select: self.copy_on_select, ..if dark { Theme::default() } else { Theme::light() } }
    }
}

pub fn settings_section(ui: &mut egui::Ui, prefs: &mut SshPrefs) {
    egui::Grid::new("ssh_prefs").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("Font size");
        ui.add(egui::DragValue::new(&mut prefs.font_size).range(8.0..=32.0).speed(0.1).suffix(" px"));
        ui.end_row();
        ui.label("Scrollback");
        ui.add(egui::DragValue::new(&mut prefs.scrollback).range(0..=200_000).speed(100.0).suffix(" lines"));
        ui.end_row();
        ui.label("Theme");
        egui::ComboBox::from_id_salt("ssh_terminal_theme").selected_text(prefs.theme.label()).show_ui(ui, |ui| {
            for theme in TerminalTheme::ALL {
                ui.selectable_value(&mut prefs.theme, theme, theme.label());
            }
        });
        ui.end_row();
        ui.label("");
        ui.checkbox(&mut prefs.copy_on_select, "Copy on select");
        ui.end_row();
        ui.label("");
        ui.checkbox(&mut prefs.copy_run_output, "Copy run block output when finished");
        ui.end_row();
    });
    ui.weak("Scrollback applies to sessions opened afterwards.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_app_picks_the_matching_theme_and_carries_copy_on_select() {
        let mut prefs = SshPrefs::default();
        assert_eq!(prefs.theme(true).bg, Theme::default().bg);
        assert_eq!(prefs.theme(false).bg, Theme::light().bg);
        prefs.theme = TerminalTheme::Dark;
        prefs.copy_on_select = false;
        let theme = prefs.theme(false);
        assert_eq!(theme.bg, Theme::default().bg);
        assert!(!theme.copy_on_select);
    }

    #[test]
    fn older_or_partial_prefs_fall_back_to_defaults() {
        let prefs: SshPrefs = serde_json::from_str(r#"{"font_size": 18.0}"#).unwrap();
        assert_eq!((prefs.font_size, prefs.scrollback, prefs.copy_on_select, prefs.copy_run_output), (18.0, 10_000, true, true));
    }
}
