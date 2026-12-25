use egui::RichText;

use super::store::{Forward, Server};
use super::tunnel::{Scheme, Tunnel};

pub struct ServerForm {
    previous: Option<String>,
    server: Server,
    port: String,
    tags: String,
    alt_hosts: String,
    show_passphrase: bool,
    show_sudo: bool,
    keys: Vec<String>,
}

impl ServerForm {
    pub fn new(previous: Option<String>, server: Server) -> Self {
        Self {
            previous,
            port: server.port.map(|p| p.to_string()).unwrap_or_default(),
            tags: server.tags.join(", "),
            alt_hosts: server.alt_hosts.join(", "),
            server,
            show_passphrase: false,
            show_sudo: false,
            keys: Vec::new(),
        }
    }

    pub fn with_keys(mut self, keys: Vec<String>) -> Self {
        self.keys = keys;
        self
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
            ui.label("Other hosts");
            ui.add(egui::TextEdit::singleline(&mut self.alt_hosts).hint_text("comma separated; right-click the server to use one"));
            ui.end_row();
            ui.label("User");
            ui.text_edit_singleline(&mut self.server.user);
            ui.end_row();
            ui.label("Port");
            ui.add(egui::TextEdit::singleline(&mut self.port).hint_text("22"));
            ui.end_row();
            ui.label("Login key");
            egui::ComboBox::from_id_salt("ssh_login_key").selected_text(if self.server.login_key.is_empty() { "none" } else { self.server.login_key.as_str() }).show_ui(ui, |ui| {
                ui.selectable_value(&mut self.server.login_key, String::new(), "none");
                for name in &self.keys {
                    ui.selectable_value(&mut self.server.login_key, name.clone(), name);
                }
            });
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
            ui.label("Forward key");
            ui.vertical(|ui| {
                egui::ComboBox::from_id_salt("ssh_forward").selected_text(self.server.forward.label()).show_ui(ui, |ui| {
                    for forward in Forward::ALL {
                        ui.selectable_value(&mut self.server.forward, forward, forward.label());
                    }
                });
                if self.server.forward == Forward::App {
                    let shown = if self.server.forward_key.is_empty() { "choose a key" } else { self.server.forward_key.as_str() };
                    egui::ComboBox::from_id_salt("ssh_forward_key").selected_text(shown).show_ui(ui, |ui| {
                        for name in &self.keys {
                            ui.selectable_value(&mut self.server.forward_key, name.clone(), name);
                        }
                    });
                }
                if self.server.forward != Forward::Off {
                    ui.checkbox(&mut self.server.forward_runs, "Also in run blocks").on_hover_text("The run shell is shared with the AI agent, so its commands could use the key too");
                }
            });
            ui.end_row();
            ui.label("Tags");
            ui.add(egui::TextEdit::singleline(&mut self.tags).hint_text("comma separated"));
            ui.end_row();
        });
        self.tunnels(ui);
        if !self.server.login_key.is_empty() {
            ui.label(RichText::new("The login key is used; the key file and pasted key are ignored.").weak().small());
        } else if !self.server.key_path.is_empty() && !self.server.private_key.is_empty() {
            ui.label(RichText::new("The key file is used; the pasted key is ignored.").weak().small());
        }
        let valid = !self.server.name.trim().is_empty() && !self.server.host.trim().is_empty() && (self.server.forward != Forward::App || !self.server.forward_key.is_empty());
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

    fn tunnels(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Tunnels").strong());
            if ui.small_button("Add").clicked() {
                self.server.tunnels.push(Tunnel::default());
            }
        });
        let mut remove = None;
        for (index, tunnel) in self.server.tunnels.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut tunnel.name).hint_text("name").desired_width(90.0));
                ui.add(egui::DragValue::new(&mut tunnel.local_port).range(0..=65535).speed(0.0).prefix("local "));
                ui.add(egui::TextEdit::singleline(&mut tunnel.remote_host).hint_text("remote host").desired_width(90.0));
                ui.add(egui::DragValue::new(&mut tunnel.remote_port).range(0..=65535).speed(0.0).prefix("remote "));
                egui::ComboBox::from_id_salt(("ssh_tunnel_scheme", index)).width(60.0).selected_text(tunnel.scheme.label()).show_ui(ui, |ui| {
                    for scheme in Scheme::ALL {
                        ui.selectable_value(&mut tunnel.scheme, scheme, scheme.label());
                    }
                });
                if ui.small_button("Remove").clicked() {
                    remove = Some(index);
                }
            });
        }
        if let Some(index) = remove {
            self.server.tunnels.remove(index);
        }
    }

    pub fn finish(mut self) -> (Option<String>, Server) {
        self.server.port = self.port.trim().parse().ok();
        self.server.tags = self.tags.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
        self.server.name = self.server.name.trim().to_string();
        self.server.host = self.server.host.trim().to_string();
        self.server.alt_hosts = self.alt_hosts.split(',').map(|h| h.trim().to_string()).filter(|h| !h.is_empty() && *h != self.server.host).collect();
        for tunnel in &mut self.server.tunnels {
            tunnel.name = tunnel.name.trim().to_string();
            tunnel.remote_host = tunnel.remote_host.trim().to_string();
        }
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
    fn other_hosts_are_trimmed_and_never_repeat_the_default() {
        let mut form = ServerForm::new(None, Server { name: "web".into(), host: "h".into(), ..Server::default() });
        form.alt_hosts = " 10.0.0.2, h ,,vpn ".into();
        assert_eq!(form.finish().1.alt_hosts, vec!["10.0.0.2", "vpn"]);
    }

    #[test]
    fn invalid_port_means_default() {
        let mut form = ServerForm::new(None, Server::default());
        form.port = "abc".into();
        assert_eq!(form.finish().1.port, None);
    }
}
