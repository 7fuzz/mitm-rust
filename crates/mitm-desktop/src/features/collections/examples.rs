use std::hash::{Hash, Hasher};
use eframe::egui::{self, RichText};
use mitm_core::collections::examples::RequestExample;
use crate::app::command::{AppCommand, Commands};
use crate::ui::icons;
use crate::util::copy::Exchange;
use crate::widgets::button::{icon_button, primary};
use crate::widgets::confirm::confirm_button;
use crate::widgets::pills::status_text;
use super::{CollectionsCmd, CollectionsState, ExampleDraft, ExampleTarget};

pub fn suggested_name(status_code: u16) -> &'static str {
    match status_code {
        200..=299 => "Success response",
        400..=499 => "Client error response",
        500..=599 => "Server error response",
        _ => "Response",
    }
}

pub fn cache_key(example: &RequestExample) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    example.id.hash(&mut hasher);
    hasher.finish() | (1 << 63)
}

pub fn exchange(example: &RequestExample) -> Exchange {
    let pairs = |headers: &[mitm_core::repeater::HeaderItem]| headers.iter().map(|h| (h.key.clone(), h.value.clone())).collect::<Vec<_>>();
    let content_type = example
        .response_headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("content-type"))
        .map_or(String::new(), |h| h.value.clone());
    Exchange {
        method: example.method.clone(),
        url: example.url.clone(),
        request_headers: pairs(&example.request_headers),
        request_body: example.request_body.clone().unwrap_or_default(),
        status_code: example.status_code,
        response_headers: pairs(&example.response_headers),
        response_body: example.response_body.clone().unwrap_or_default(),
        content_type,
    }
}

pub fn list(ui: &mut egui::Ui, state: &mut CollectionsState, request_id: &str, cmds: &mut Commands) {
    let examples = state.examples.get(request_id).map(Vec::as_slice).unwrap_or_default();
    if examples.is_empty() {
        ui.weak("No examples yet");
        return;
    }
    let selected = state.selected_example.get(request_id).cloned();
    let mut draft = None;
    let mut select = None;

    egui::ScrollArea::vertical().id_salt("collections_examples").auto_shrink([false, false]).show(ui, |ui| {
        for example in examples {
            ui.horizontal(|ui| {
                let style = ui.style().clone();
                let mut text = egui::text::LayoutJob::default();
                status_text(ui.visuals(), example.status_code).append_to(&mut text, &style, egui::FontSelection::Default, egui::Align::Center);
                RichText::new(format!("  {}", example.name)).append_to(&mut text, &style, egui::FontSelection::Default, egui::Align::Center);

                let button = egui::Button::selectable(selected.as_deref() == Some(example.id.as_str()), text)
                    .truncate()
                    .min_size(egui::vec2((ui.available_width() - 56.0).max(40.0), 22.0));
                let mut response = ui.add(button);
                if let Some(description) = &example.description {
                    response = response.on_hover_text(description);
                }
                if response.clicked() {
                    select = Some(example.id.clone());
                }
                if icon_button(ui, icons::PENCIL_SIMPLE, "Edit name and description").clicked() {
                    draft = Some(ExampleDraft {
                        request_id: request_id.to_string(),
                        target: ExampleTarget::Existing { id: example.id.clone() },
                        name: example.name.clone(),
                        description: example.description.clone().unwrap_or_default(),
                        focus: true,
                    });
                }
                let confirm_id = ui.id().with(("delete_example", &example.id));
                if confirm_button(ui, confirm_id, RichText::new(icons::TRASH), "Delete?", "Delete this example") {
                    cmds.push(AppCommand::Collections(CollectionsCmd::DeleteExample {
                        request_id: request_id.to_string(),
                        id: example.id.clone(),
                    }));
                }
            });
            if let Some(description) = &example.description {
                ui.label(RichText::new(description).weak().small());
            }
            ui.add_space(2.0);
        }
    });

    if let Some(id) = select {
        state.selected_example.insert(request_id.to_string(), id);
    }
    if draft.is_some() {
        state.example_draft = draft;
    }
}

pub fn show_modal(ctx: &egui::Context, state: &mut CollectionsState, cmds: &mut Commands) {
    let Some(draft) = state.example_draft.as_mut() else { return };
    let mut close = false;
    let editing = matches!(draft.target, ExampleTarget::Existing { .. });

    let response = egui::Modal::new(egui::Id::new("collections_example_modal")).show(ctx, |ui| {
        ui.set_width(420.0);
        ui.heading(if editing { "Edit example" } else { "Save as example" });
        ui.add_space(8.0);

        ui.label(RichText::new("Name").weak());
        let name = ui.add(egui::TextEdit::singleline(&mut draft.name).desired_width(f32::INFINITY));
        if draft.focus {
            name.request_focus();
            draft.focus = false;
        }
        ui.add_space(6.0);
        ui.label(RichText::new("Description").weak());
        ui.add(egui::TextEdit::multiline(&mut draft.description).desired_rows(3).desired_width(f32::INFINITY));
        ui.add_space(8.0);

        let valid = !draft.name.trim().is_empty();
        let submitted = name.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let save = ui.add_enabled(valid, primary(ui, "Save")).clicked() || (valid && submitted);
            if save {
                let name = draft.name.trim().to_string();
                let description = draft.description.clone();
                cmds.push(AppCommand::Collections(match &draft.target {
                    ExampleTarget::FromRun { history_id } => CollectionsCmd::SaveExample { history_id: *history_id, name, description },
                    ExampleTarget::Existing { id } => CollectionsCmd::UpdateExample { request_id: draft.request_id.clone(), id: id.clone(), name, description },
                }));
                close = true;
            }
            if ui.button("Cancel").clicked() {
                close = true;
            }
        });
    });

    if close || response.should_close() {
        state.example_draft = None;
    }
}
