use eframe::egui::{self, RichText};
use crate::app::command::{AppCommand, Commands};
use crate::features::request_editor::response_panel::{self, header_pairs, ResponseData};
use crate::features::request_editor::run_list::{self, local_time, Run, RunAction};
use crate::ui::theme::{self, Tone};
use crate::widgets::confirm::confirm_button;
use crate::widgets::pills::method_text;
use crate::widgets::split;
use super::{editor, examples, extract_modal, tree, CollectionsCmd, CollectionsState, DrawerTab, ExampleDraft, ExampleTarget};
use crate::ui::icons;
use crate::widgets::button::icon_button;
use crate::widgets::section::section_with;

pub fn show(ui: &mut egui::Ui, state: &mut CollectionsState, cmds: &mut Commands) {
    let now = ui.input(|i| i.time);

    egui::Panel::left("collections_sidebar")
        .resizable(true)
        .default_size(240.0)
        .size_range(160.0..=480.0)
        .show(ui, |ui| tree::show(ui, state, cmds));

    egui::CentralPanel::no_frame().show(ui, |ui| {
        tab_strip(ui, state, cmds);
        ui.add_space(4.0);

        let Some(active_id) = state.active_id.clone() else {
            ui.vertical_centered(|ui| {
                ui.add_space(60.0);
                ui.label(RichText::new("Open a request from the tree").weak());
            });
            return;
        };

        if state.prefs.history_open {
            egui::Panel::right("collections_history")
                .resizable(true)
                .default_size(288.0)
                .size_range(200.0..=520.0)
                .show(ui, |ui| history_drawer(ui, state, &active_id, cmds));
        }

        egui::CentralPanel::no_frame().show(ui, |ui| {
            let [mut request_ui, mut response_ui] = split::oriented(ui, "collections_split", &mut state.prefs.split, state.prefs.stacked);
            editor::show(&mut request_ui, state, cmds, now);
            response(&mut response_ui, state, &active_id, cmds);
        });
    });

    extract_modal::show(ui.ctx(), state, cmds);
    examples::show_modal(ui.ctx(), state, cmds);
}

fn tab_strip(ui: &mut egui::Ui, state: &CollectionsState, cmds: &mut Commands) {
    egui::ScrollArea::horizontal()
        .id_salt("collections_tabs")
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                for request in &state.open {
                    let active = state.active_id.as_deref() == Some(request.id.as_str());
                    let style = ui.style().clone();
                    let mut text = egui::text::LayoutJob::default();
                    method_text(ui.visuals(), &request.method).append_to(&mut text, &style, egui::FontSelection::Default, egui::Align::Center);
                    RichText::new(format!(" {}", request.name)).append_to(&mut text, &style, egui::FontSelection::Default, egui::Align::Center);

                    let response = ui.add(egui::Button::selectable(active, text));
                    if response.clicked() {
                        cmds.push(AppCommand::Collections(CollectionsCmd::Activate(request.id.clone())));
                    }
                    let close = icon_button(ui, icons::X, "Close tab").clicked();
                    if close || response.middle_clicked() {
                        cmds.push(AppCommand::Collections(CollectionsCmd::Close(request.id.clone())));
                    }
                    ui.add_space(6.0);
                }
            });
        });
}

fn response(ui: &mut egui::Ui, state: &mut CollectionsState, request_id: &str, cmds: &mut Commands) {
    let runs = state.runs.get(request_id).map(Vec::as_slice).unwrap_or_default();
    let latest = state.latest.get(request_id);

    if state.executing.contains(request_id) {
        ui.vertical_centered(|ui| {
            ui.add_space(60.0);
            ui.spinner();
            ui.label(RichText::new("Executing request...").weak());
        });
        return;
    }

    let run_index = state
        .selected_run
        .get(request_id)
        .and_then(|id| runs.iter().position(|r| r.id == *id))
        .unwrap_or(0);
    let run = runs.get(run_index);

    let example = state
        .selected_example
        .get(request_id)
        .and_then(|id| state.examples.get(request_id)?.iter().find(|e| e.id == *id));

    let data = match (example, run, latest) {
        (Some(example), _, _) => Some(ResponseData {
            cache_key: examples::cache_key(example),
            status_code: example.status_code,
            status_text: &example.name,
            duration_ms: example.duration_ms,
            size: example.response_body.as_deref().map_or(0, str::len) as u64,
            headers: header_pairs(&example.response_headers),
            body: example.response_body.as_deref().unwrap_or_default(),
        }),
        (None, Some(run), _) => Some(ResponseData {
            cache_key: run.id as u64,
            status_code: run.status_code,
            status_text: latest.filter(|l| l.history_id == run.id).map_or("", |l| l.status_text.as_str()),
            duration_ms: run.duration_ms,
            size: run.response_body().len() as u64,
            headers: header_pairs(&run.response_headers),
            body: run.response_body(),
        }),
        (None, None, Some(latest)) => Some(ResponseData {
            cache_key: latest.history_id as u64,
            status_code: latest.status_code,
            status_text: &latest.status_text,
            duration_ms: latest.duration_ms,
            size: latest.response_size,
            headers: header_pairs(&latest.response_headers),
            body: &latest.response_body,
        }),
        (None, None, None) => None,
    };
    let exchange = match example {
        Some(example) => Some(examples::exchange(example)),
        None => run.map(Run::exchange),
    };
    let older_run = run.filter(|_| example.is_none() && run_index > 0).map(|r| (runs.len() - run_index, local_time(r.executed_at_ms)));
    let example_label = example.map(|e| e.name.clone());
    let saveable = match (example, run, latest) {
        (Some(_), _, _) => None,
        (None, Some(run), _) => Some((run.id, run.status_code)),
        (None, None, Some(latest)) => Some((latest.history_id, latest.status_code)),
        (None, None, None) => None,
    };
    let mut show_latest = false;
    let mut new_draft = None;

    let mut history_open = state.prefs.history_open;
    let mut stacked = state.prefs.stacked;
    let save = response_panel::show(ui, "collections_response", &mut state.response_pane, data, None, exchange.as_ref(), |ui| {
        response_panel::history_toggle(ui, &mut history_open);
        response_panel::stack_toggle(ui, &mut stacked);
        crate::features::compare::send_menu(ui, cmds, exchange.as_ref());
        if let Some((history_id, status_code)) = saveable {
            if icon_button(ui, icons::BOOKMARK_SIMPLE, "Save as example").clicked() {
                new_draft = Some(ExampleDraft {
                    request_id: request_id.to_string(),
                    target: ExampleTarget::FromRun { history_id },
                    name: examples::suggested_name(status_code).to_string(),
                    description: String::new(),
                    focus: true,
                });
            }
        }
        if let Some(label) = &example_label {
            if ui.small_button("Latest").on_hover_text("Back to the latest run").clicked() {
                show_latest = true;
            }
            ui.label(RichText::new(format!("Example · {label}")).color(theme::color(ui, Tone::Warn)).small());
        }
        if let Some((number, time)) = &older_run {
            if ui.small_button("Latest").on_hover_text("Show the latest run").clicked() {
                show_latest = true;
            }
            ui.label(RichText::new(format!("Run {} · {}", number, time)).color(theme::color(ui, Tone::Warn)).small());
        }
    });
    state.prefs.history_open = history_open;
    state.prefs.stacked = stacked;
    if new_draft.is_some() {
        state.example_draft = new_draft;
    }
    if show_latest {
        state.selected_run.remove(request_id);
        state.selected_example.remove(request_id);
    }
    if let Some(save) = save {
        cmds.push(AppCommand::SaveBody(save));
    }
}

fn history_drawer(ui: &mut egui::Ui, state: &mut CollectionsState, request_id: &str, cmds: &mut Commands) {
    let run_count = state.runs.get(request_id).map_or(0, Vec::len);
    let example_count = state.examples.get(request_id).map_or(0, Vec::len);

    section_with(ui, "History", |ui| {
        if icon_button(ui, icons::X, "Close history").clicked() {
            state.prefs.history_open = false;
        }
    });
    ui.horizontal(|ui| {
        ui.selectable_value(&mut state.drawer_tab, DrawerTab::Runs, format!("Runs · {run_count}"));
        ui.selectable_value(&mut state.drawer_tab, DrawerTab::Examples, format!("Examples · {example_count}"));
    });
    ui.add_space(4.0);

    match state.drawer_tab {
        DrawerTab::Runs => runs_list(ui, state, request_id, cmds),
        DrawerTab::Examples => examples::list(ui, state, request_id, cmds),
    }
}

fn runs_list(ui: &mut egui::Ui, state: &mut CollectionsState, request_id: &str, cmds: &mut Commands) {
    let runs = state.runs.get(request_id).map(Vec::as_slice).unwrap_or_default();

    ui.horizontal(|ui| {
        let confirm_id = ui.id().with(("clear_runs", request_id));
        let hover = "Delete all recorded runs of this request";
        if !runs.is_empty() && confirm_button(ui, confirm_id, RichText::new(icons::TRASH), "Clear all?", hover) {
            cmds.push(AppCommand::Collections(CollectionsCmd::ClearRuns(request_id.to_string())));
        }
    });

    let selected = match state.selected_example.contains_key(request_id) {
        true => None,
        false => state.selected_run.get(request_id).copied().or_else(|| runs.first().map(|r| r.id)),
    };
    if let Some(RunAction::Select(run_id)) = run_list::show(ui, "collections_runs", runs, selected, false, &mut state.run_details) {
        state.selected_example.remove(request_id);
        let newest = runs.first().is_some_and(|r| r.id == run_id);
        if newest {
            state.selected_run.remove(request_id);
        } else {
            state.selected_run.insert(request_id.to_string(), run_id);
        }
    }
}
