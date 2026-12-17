use egui::RichText;

use super::store::Server;

pub struct ServerForm {
    previous: Option<String>,
    server: Server,
    port: String,
    tags: String,
    show_passphrase: bool,
    show_sudo: bool,
}

impl ServerForm {
    pub fn new(previous: Option<String>, server: Server) -> Self {
        Self {
            previous,
            port: server.port.map(|p| p.to_string()).unwrap_or_default(),
            tags: server.tags.join(", "),
            server,
            show_passphrase: false,
            show_sudo: false,
        }
    }

    /// `Some(true)` = save, `Some(false)` = cancel.
    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<bool> {
        egui::Grid::new("ssh_server_form").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
            ui.label("Name");
            ui.text_edit_singleline(&mut self.server.name);
            ui.end_row();
            ui.label("Host");
            ui.text_edit_singleline(&mut self.server.host);
            ui.end_row();
            ui.label("User");
            ui.text_edit_singleline(&mut self.server.user);
            ui.end_row();
            ui.label("Port");
            ui.add(egui::TextEdit::singleline(&mut self.port).hint_text("22"));
            ui.end_row();
            ui.label("Key file");
            ui.add(egui::TextEdit::singleline(&mut self.server.key_path).hint_text("path to an existing key"));
            ui.end_row();
            ui.label("Private key");
            ui.add(
                egui::TextEdit::multiline(&mut self.server.private_key)
                    .hint_text("or paste the key here; stored encrypted")
                    .desired_rows(4)
                    .font(egui::TextStyle::Monospace),
            );
            ui.end_row();
            ui.label("Passphrase");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.server.passphrase).password(!self.show_passphrase).hint_text("optional"));
                if ui.small_button(if self.show_passphrase { "Hide" } else { "Show" }).clicked() {
                    self.show_passphrase = !self.show_passphrase;
                }
            });
            ui.end_row();
            ui.label("Sudo password");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.server.sudo_password).password(!self.show_sudo).hint_text("optional"));
                if ui.small_button(if self.show_sudo { "Hide" } else { "Show" }).clicked() {
                    self.show_sudo = !self.show_sudo;
                }
            });
            ui.end_row();
            ui.label("Tags");
            ui.add(egui::TextEdit::singleline(&mut self.tags).hint_text("comma separated"));
            ui.end_row();
        });
        if !self.server.key_path.is_empty() && !self.server.private_key.is_empty() {
            ui.label(RichText::new("The key file is used; the pasted key is ignored.").weak().small());
        }
        let valid = !self.server.name.trim().is_empty() && !self.server.host.trim().is_empty();
        let mut outcome = None;
        if valid && ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.command) {
            outcome = Some(true);
        }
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

    pub fn finish(mut self) -> (Option<String>, Server) {
        self.server.port = self.port.trim().parse().ok();
        self.server.tags = self.tags.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
        self.server.name = self.server.name.trim().to_string();
        self.server.host = self.server.host.trim().to_string();
        (self.previous, self.server)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_parses_port_and_tags_and_trims() {
        let mut form = ServerForm::new(Some("old".into()), Server { name: " web ".into(), host: " h ".into(), ..Server::default() });
        form.port = "2222".into();
        form.tags = "prod, ,web".into();
        let (previous, server) = form.finish();
        assert_eq!(previous.as_deref(), Some("old"));
        assert_eq!((server.name.as_str(), server.host.as_str(), server.port), ("web", "h", Some(2222)));
        assert_eq!(server.tags, vec!["prod", "web"]);
    }

    #[test]
    fn invalid_port_means_default() {
        let mut form = ServerForm::new(None, Server::default());
        form.port = "abc".into();
        assert_eq!(form.finish().1.port, None);
    }
}
