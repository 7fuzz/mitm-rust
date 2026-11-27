use egui::{Align, Layout, RichText};
use mitm_core::credentials;
use mitm_core::db::Db;

use super::form::ServerForm;
use super::store::{self, Server};
use super::SshState;
use crate::ui::icons;
use crate::widgets::button::icon_button;
use crate::widgets::search::search_field;

const ROW_HEIGHT: f32 = 24.0;
const ACTIONS_WIDTH: f32 = 48.0;

enum Action {
    Open(Server),
    Edit(Server),
    Delete(String),
}

impl SshState {
    pub(super) fn sidebar(&mut self, ui: &mut egui::Ui, db: &Db) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.heading("Servers");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, icons::PLUS, "New server").clicked() {
                    self.form = Some(ServerForm::new(None, Server::default()));
                }
            });
        });
        if Self::locked(db) {
            ui.label(RichText::new("Servers are stored in credentials, which are locked.").weak());
            self.unlock_form(ui, db);
            return;
        }
        search_field(ui, &mut self.filter, "Filter servers");
        ui.add_space(2.0);
        if self.servers.is_empty() {
            ui.label(RichText::new("No servers yet").weak().small());
            return;
        }
        let filter = self.filter.trim().to_lowercase();
        let mut action = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for server in self.servers.iter().filter(|s| matches(s, &filter)) {
                if let Some(picked) = server_row(ui, server) {
                    action = Some(picked);
                }
            }
        });
        match action {
            Some(Action::Open(server)) => self.open(ui.ctx(), &server),
            Some(Action::Edit(server)) => self.form = Some(ServerForm::new(Some(server.name.clone()), server)),
            Some(Action::Delete(name)) => {
                if let Err(e) = store::delete_server(db, &name) {
                    self.error = Some(e);
                }
                self.reload(db);
            }
            None => {}
        }
    }

    fn unlock_form(&mut self, ui: &mut egui::Ui, db: &Db) {
        let mut submit = false;
        ui.horizontal(|ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.unlock_password)
                    .password(true)
                    .hint_text("master password")
                    .desired_width(ui.available_width() - 70.0),
            );
            submit = ui.button("Unlock").clicked() || (edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
        });
        if submit {
            match credentials::unlock(db, &self.unlock_password) {
                Ok(()) => {
                    self.unlock_password.clear();
                    self.unlock_error = None;
                    self.unlocked = true;
                    self.reload(db);
                }
                Err(e) => self.unlock_error = Some(e.to_string()),
            }
        }
        if let Some(error) = &self.unlock_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }
}

fn matches(server: &Server, filter: &str) -> bool {
    filter.is_empty()
        || server.name.to_lowercase().contains(filter)
        || server.host.to_lowercase().contains(filter)
        || server.tags.iter().any(|t| t.to_lowercase().contains(filter))
}

/// The actions sit in a fixed-width strip, so the row never depends on its content's width.
fn server_row(ui: &mut egui::Ui, server: &Server) -> Option<Action> {
    let (rect, row) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_HEIGHT), egui::Sense::click());
    if row.hovered() {
        ui.painter().rect_filled(rect, 4, ui.visuals().widgets.hovered.weak_bg_fill);
    }
    let text_rect = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 8.0, rect.top()),
        egui::pos2((rect.right() - ACTIONS_WIDTH).max(rect.left() + 8.0), rect.bottom()),
    );
    let painter = ui.painter().with_clip_rect(text_rect);
    let font = egui::TextStyle::Body.resolve(ui.style());
    let name_width = painter.layout_no_wrap(server.name.clone(), font.clone(), ui.visuals().text_color()).size().x;
    painter.text(egui::pos2(text_rect.left(), rect.center().y), egui::Align2::LEFT_CENTER, &server.name, font, ui.visuals().text_color());
    painter.text(
        egui::pos2(text_rect.left() + name_width + 8.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        &server.host,
        egui::TextStyle::Small.resolve(ui.style()),
        ui.visuals().weak_text_color(),
    );

    let actions = egui::Rect::from_min_max(egui::pos2(rect.right() - ACTIONS_WIDTH, rect.top()), rect.right_bottom());
    let mut buttons = ui.new_child(egui::UiBuilder::new().max_rect(actions).layout(Layout::right_to_left(Align::Center)));
    let mut action = None;
    if icon_button(&mut buttons, icons::TRASH, "Delete").clicked() {
        action = Some(Action::Delete(server.name.clone()));
    }
    if icon_button(&mut buttons, icons::PENCIL_SIMPLE, "Edit").clicked() {
        action = Some(Action::Edit(server.clone()));
    }
    if action.is_none() && row.clicked() {
        action = Some(Action::Open(server.clone()));
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        Server { name: "Web1".into(), host: "10.0.0.5".into(), tags: vec!["Prod".into()], ..Server::default() }
    }

    #[test]
    fn filter_matches_name_host_and_tags_case_insensitively() {
        for filter in ["", "web", "10.0", "prod"] {
            assert!(matches(&server(), filter), "{filter}");
        }
        assert!(!matches(&server(), "db"));
    }
}
