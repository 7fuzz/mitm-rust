use eframe::egui::{self, RichText};
use mitm_core::collections::{CollectionTreeItem, RequestItem};
use crate::app::command::{AppCommand, Commands};
use crate::features::request_editor::body::{convert, is_multipart, is_urlencoded, COLLECTION_BODY_TYPES};
use crate::features::request_editor::kv_table::{self, KvLabels};
use crate::features::request_editor::steps::{self, StepOption};
use crate::features::request_editor::{body_editor, extract_rules};
use crate::ui::theme::{self, Tone};
use crate::features::request_editor::request_bar;
use crate::features::request_editor::captured::pasted_curl;
use super::{docs, CollectionsCmd, CollectionsState, DocsMode, EditorTab, PreviewMode};
use crate::ui::icons;
use crate::widgets::button::icon_button;
use crate::widgets::segmented::segmented;
use crate::widgets::subtabs::subtabs;


pub fn show(ui: &mut egui::Ui, state: &mut CollectionsState, cmds: &mut Commands, now: f64) {
    let Some(index) = state.active_id.as_ref().and_then(|id| state.open.iter().position(|r| &r.id == id)) else {
        return;
    };
    let id = state.open[index].id.clone();
    let step_options = step_options(&state.trees, &id, "");
    let executing = state.executing.contains(&id);
    let request = &mut state.open[index];
    let mut changed = false;
    let mut send = false;

    let hint = "https://api.example.com/v1/resource or {{BASE_URL}}/endpoint";
    let bar = request_bar::show(ui, "collection_method", &mut request.method, &mut request.url, hint, executing);
    changed |= bar.method_changed | bar.url.changed();
    if bar.url.changed() {
        match pasted_curl(ui) {
            Some(Ok(curl)) => super::apply_captured(request, curl.into()),
            Some(Err(e)) => crate::ui::top_bar::flash(ui, Err(format!("cURL: {e}"))),
            None => {}
        }
    }
    send |= bar.send || (bar.url.has_focus() && ui.input(|i| i.modifiers.is_none() && i.key_pressed(egui::Key::Enter)));
    let hotkey = ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
    send |= hotkey && ui.ui_contains_pointer();
    ui.add_space(4.0);

    ui.horizontal_wrapped(|ui| {
        let tabs = [
            (EditorTab::Docs, "Docs", None),
            (EditorTab::Params, "Params", Some(request.params.len())),
            (EditorTab::Headers, "Headers", Some(request.headers.len())),
            (EditorTab::Body, "Body", None),
            (EditorTab::Extract, "Extract", Some(request.extract_rules.len())),
            (EditorTab::Steps, "Pre/Post", Some(request.pre_requests.len() + request.post_requests.len())),
            (EditorTab::Interpolation, "Interpolation", None),
        ];
        if subtabs(ui, &mut state.editor_tab, &tabs) && state.editor_tab == EditorTab::Interpolation {
            cmds.push(AppCommand::Collections(CollectionsCmd::RefreshPreview(id.clone())));
        }
    });
    ui.add_space(4.0);

    match state.editor_tab {
        EditorTab::Docs => changed |= docs_tab(ui, request, &mut state.docs_mode),
        EditorTab::Body => changed |= body_tab(ui, request),
        EditorTab::Interpolation => interpolation_tab(ui, state, &id, cmds),
        other => {
            egui::ScrollArea::vertical().id_salt("collection_editor").auto_shrink([false, false]).show(ui, |ui| match other {
                EditorTab::Params => {
                    let labels = KvLabels { key: "URL Param Key", value: "Value" };
                    changed |= kv_table::show(ui, "collection_params", &mut request.params, labels, &[]);
                }
                EditorTab::Headers => {
                    let labels = KvLabels { key: "Header Name (e.g. Authorization)", value: "Header Value (e.g. Bearer {{TOKEN}})" };
                    changed |= kv_table::show(ui, "collection_headers", &mut request.headers, labels, &[]);
                }
                EditorTab::Extract => changed |= extract_rules::show(ui, "collection_rules", &mut request.extract_rules),
                EditorTab::Steps => {
                    changed |= steps::show(ui, &mut request.pre_requests, &mut request.post_requests, &step_options)
                }
                _ => {}
            });
        }
    }

    if changed {
        state.mark_dirty(&id, now);
    }
    if send && !executing {
        cmds.push(AppCommand::Collections(CollectionsCmd::Execute(id)));
    }
}

fn step_options(trees: &[CollectionTreeItem], exclude: &str, prefix: &str) -> Vec<StepOption> {
    trees
        .iter()
        .flat_map(|folder| {
            let path = format!("{}{} / ", prefix, folder.name);
            let own = folder.requests.iter().filter(|r| r.id != exclude).map(|r| StepOption {
                id: r.id.clone(),
                label: format!("{}{} ({})", path, r.name, r.method),
            });
            own.chain(step_options(&folder.children, exclude, &path)).collect::<Vec<_>>()
        })
        .collect()
}

fn docs_tab(ui: &mut egui::Ui, request: &mut RequestItem, mode: &mut DocsMode) -> bool {
    let description = request.description.get_or_insert_with(String::new);
    let mut changed = false;

    ui.horizontal(|ui| {
        segmented(ui, mode, &[(DocsMode::Preview, "Preview"), (DocsMode::Edit, "Edit"), (DocsMode::Split, "Split")]);
        if !description.is_empty() {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(ui, icons::COPY, "Copy Markdown").clicked() {
                    ui.ctx().copy_text(description.clone());
                }
            });
        }
    });
    ui.add_space(4.0);

    let preview = |ui: &mut egui::Ui, text: &str, mode: &mut DocsMode| {
        egui::ScrollArea::vertical().id_salt("docs_preview").auto_shrink([false, false]).show(ui, |ui| {
            if text.trim().is_empty() {
                ui.label(RichText::new("No documentation yet").weak().italics());
                if ui.link("Write some").clicked() {
                    *mode = DocsMode::Edit;
                }
            } else {
                docs::markdown(ui, text);
            }
        });
    };

    match *mode {
        DocsMode::Preview => preview(ui, description, mode),
        DocsMode::Edit => changed |= body_editor::code_editor(ui, "docs_edit", description),
        DocsMode::Split => {
            ui.columns(2, |columns| {
                changed |= body_editor::code_editor(&mut columns[0], "docs_split", description);
                preview(&mut columns[1], description, mode);
            });
        }
    }
    changed
}

fn body_buffer(request: &mut RequestItem) -> Option<&mut String> {
    let (slot, default) = match request.body_type.as_str() {
        "json" => (&mut request.body_json, "{\n  \n}"),
        "raw" => (&mut request.body_raw, ""),
        t if is_multipart(t) => (&mut request.body_form_data, "[]"),
        t if is_urlencoded(t) => (&mut request.body_urlencoded, "[]"),
        _ => return None,
    };
    Some(slot.get_or_insert_with(|| default.to_string()))
}

fn body_tab(ui: &mut egui::Ui, request: &mut RequestItem) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        for (value, label) in COLLECTION_BODY_TYPES {
            let selected = match value {
                "form-data" => is_multipart(&request.body_type),
                "urlencoded" => is_urlencoded(&request.body_type),
                other => request.body_type == other,
            };
            if ui.radio(selected, label).clicked() && !selected {
                request.body_type = value.to_string();
                changed = true;
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            changed |= convert_menu(ui, request);
        });
    });
    ui.add_space(4.0);

    let body_type = request.body_type.clone();
    match body_buffer(request) {
        Some(content) => changed |= body_editor::show(ui, "collection_body", &body_type, content),
        None => {
            ui.label(RichText::new("This request has no body").weak().italics());
        }
    }
    changed
}

fn convert_menu(ui: &mut egui::Ui, request: &mut RequestItem) -> bool {
    let from = match request.body_type.as_str() {
        t if is_multipart(t) => "form-data".to_string(),
        t if is_urlencoded(t) => "urlencoded".to_string(),
        other => other.to_string(),
    };
    let targets: &[(&str, &str)] = match from.as_str() {
        "json" => &[("form-data", "JSON → form-data"), ("urlencoded", "JSON → x-www-form-urlencoded")],
        "raw" => &[("json", "Raw → JSON")],
        "form-data" => &[("json", "form-data → JSON"), ("urlencoded", "form-data → x-www-form-urlencoded")],
        "urlencoded" => &[("json", "x-www-form-urlencoded → JSON"), ("form-data", "x-www-form-urlencoded → form-data")],
        _ => &[],
    };
    if targets.is_empty() {
        return false;
    }

    let mut picked = None;
    ui.menu_button(format!("Convert {}", icons::CARET_DOWN), |ui| {
        for (to, label) in targets {
            if ui.button(*label).clicked() {
                picked = Some(*to);
                ui.close();
            }
        }
    });
    let Some(to) = picked else { return false };
    let source = body_buffer(request).cloned().unwrap_or_default();
    let converted = convert(&from, to, &source);
    request.body_type = to.to_string();
    if let Some(target) = body_buffer(request) {
        *target = converted;
    }
    true
}

fn interpolation_tab(ui: &mut egui::Ui, state: &mut CollectionsState, id: &str, cmds: &mut Commands) {
    ui.horizontal(|ui| {
        let modes = [(PreviewMode::Request, "Request"), (PreviewMode::FullUrl, "Custom"), (PreviewMode::Curl, "cURL")];
        segmented(ui, &mut state.preview_mode, &modes);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if icon_button(ui, icons::ARROW_CLOCKWISE, "Refresh").clicked() {
                cmds.push(AppCommand::Collections(CollectionsCmd::RefreshPreview(id.to_string())));
            }
            if let Some(Ok(preview)) = state.previews.get(id) {
                let text = match state.preview_mode {
                    PreviewMode::Request => &preview.full_request,
                    PreviewMode::FullUrl => &preview.full_url_request,
                    PreviewMode::Curl => &preview.curl_command,
                };
                if icon_button(ui, icons::COPY, "Copy").clicked() {
                    ui.ctx().copy_text(text.clone());
                }
            }
        });
    });
    ui.add_space(4.0);

    match state.previews.get(id) {
        Some(Ok(preview)) => {
            let text = match state.preview_mode {
                PreviewMode::Request => &preview.full_request,
                PreviewMode::FullUrl => &preview.full_url_request,
                PreviewMode::Curl => &preview.curl_command,
            };
            egui::ScrollArea::both().id_salt("collection_preview").auto_shrink([false, false]).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(text.replace("\r\n", "\n")).monospace()).extend());
            });
        }
        Some(Err(error)) => {
            ui.colored_label(theme::color(ui, Tone::Danger), error);
        }
        None => {
            ui.label(RichText::new("Resolving variables...").weak().italics());
        }
    }
}
