//! Keys kept apart from servers, so one key (the one that pulls from the repo, say) is edited in one place.
use egui::RichText;

use super::store::Key;

pub struct KeyForm {
    previous: Option<String>,
    key: Key,
    show_passphrase: bool,
}

impl KeyForm {
    pub fn new(previous: Option<String>, key: Key) -> Self {
        Self { previous, key, show_passphrase: false }
    }

    /// `Some(true)` = save, `Some(false)` = cancel.
    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<bool> {
        egui::Grid::new("ssh_key_form").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
            ui.label("Name");
            ui.text_edit_singleline(&mut self.key.name);
            ui.end_row();
            ui.label("Key file");
            ui.add(egui::TextEdit::singleline(&mut self.key.key_path).hint_text("path to an existing key"));
            ui.end_row();
            ui.label("Private key");
            ui.add(egui::TextEdit::multiline(&mut self.key.private_key).hint_text("or paste the key here; stored encrypted").desired_rows(4).font(egui::TextStyle::Monospace));
            ui.end_row();
            ui.label("Passphrase");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.key.passphrase).password(!self.show_passphrase).hint_text("optional"));
                if ui.small_button(if self.show_passphrase { "Hide" } else { "Show" }).clicked() {
                    self.show_passphrase = !self.show_passphrase;
                }
            });
            ui.end_row();
        });
        if !self.key.key_path.is_empty() && !self.key.private_key.is_empty() {
            ui.label(RichText::new("The key file is used; the pasted key is ignored.").weak().small());
        }
        let valid = !self.key.name.trim().is_empty() && !(self.key.key_path.trim().is_empty() && self.key.private_key.trim().is_empty());
        let mut outcome = None;
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            outcome = Some(false);
        }
        ui.horizontal(|ui| {
            if ui.add_enabled(valid, egui::Button::new("Save")).clicked() {
                outcome = Some(true);
            }
            if ui.button("Cancel").clicked() {
                outcome = Some(false);
            }
        });
        outcome
    }

    pub fn finish(mut self) -> (Option<String>, Key) {
        self.key.name = self.key.name.trim().to_string();
        self.key.key_path = self.key.key_path.trim().to_string();
        (self.previous, self.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_trims_the_name_and_the_path() {
        let form = KeyForm::new(Some("old".into()), Key { name: " pull ".into(), key_path: " ~/.ssh/dev ".into(), ..Key::default() });
        let (previous, key) = form.finish();
        assert_eq!((previous.as_deref(), key.name.as_str(), key.key_path.as_str()), (Some("old"), "pull", "~/.ssh/dev"));
    }
}
