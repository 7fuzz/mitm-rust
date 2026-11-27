use eframe::egui::{self, Align2, Key, Modifiers, RichText};
use mitm_core::workspace::{EnvironmentVariable, VariableVariant};
use super::{Cmd, EnvironmentsState};
use crate::app::command::Commands;
use crate::ui::theme::{self, Tone};
use crate::widgets::list_row::list_row;
use crate::widgets::search::search_field;

#[derive(Default, Clone, Copy, PartialEq)]
pub enum Scope {
    #[default]
    Workspace,
    Repeater,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum EditKind {
    Value,
    RenameVariable,
    RenameVariant,
    NewVariant,
    NewVariable,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Action {
    Down,
    Up,
    Left,
    Right,
    Enter,
    Escape,
    Search,
    NewVariant,
    NewVariable,
    RenameVariant,
    RenameVariable,
    DeleteVariant,
    DeleteVariable,
    CopyValue,
    CopyTag,
    NextEnv,
    PrevEnv,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Browse,
    Search,
    Edit,
}

#[derive(Default)]
pub struct QuickVars {
    pub open: bool,
    scope: Scope,
    query: String,
    searching: bool,
    selected: usize,
    editing: Option<(usize, EditKind)>,
    edit_text: String,
    notice: Option<String>,
    /// The variable a second `D` would delete.
    pending_delete: Option<usize>,
    /// An action picked from a row's context menu, run as if its key was pressed.
    queued: Option<Action>,
    /// Set when the keyboard moves the selection; scrolling every frame would undo mouse-wheel scrolling.
    scroll_to_selected: bool,
}

impl QuickVars {
    pub fn toggle(&mut self, scope: Scope) {
        *self = Self { open: !self.open, scope, ..Self::default() };
    }
}

pub fn show(ctx: &egui::Context, state: &mut EnvironmentsState, cmds: &mut Commands, now: f64) {
    if !state.quick.open {
        return;
    }
    let env_order: Vec<(String, String)> = state.environments.iter().map(|e| (e.id.clone(), e.name.clone())).collect();
    let EnvironmentsState { quick, environments, active_environment_id, repeater_env, .. } = state;
    let scope = quick.scope;
    let env = match scope {
        Scope::Workspace => environments.iter_mut().find(|e| Some(&e.id) == active_environment_id.as_ref()),
        Scope::Repeater => repeater_env.as_mut(),
    };
    let Some(env) = env else {
        quick.open = false;
        return;
    };
    let env_id = env.id.clone();
    let env_name = env.name.clone();
    let variables = &mut env.variables;
    let hint = match scope {
        Scope::Workspace => "Search variables",
        Scope::Repeater => "Search repeater variables",
    };
    let mut changed = false;

    let id = egui::Id::new("quick_variables");
    let area = egui::Modal::default_area(id).anchor(Align2::CENTER_TOP, egui::vec2(0.0, 80.0));
    let modal = egui::Modal::new(id).area(area).show(ctx, |ui| {
        ui.set_width(460.0);
        let mode = match (quick.editing, quick.searching) {
            (Some(_), _) => Mode::Edit,
            (None, true) => Mode::Search,
            (None, false) => Mode::Browse,
        };
        let action = quick.queued.take().or_else(|| next_action(ui, mode));
        if action.is_some() {
            quick.notice = None;
            if action != Some(Action::DeleteVariable) {
                quick.pending_delete = None;
            }
        }
        let matches = matching(variables, &quick.query);
        quick.selected = quick.selected.min(matches.len().saturating_sub(1));
        let mut focus_search = false;

        match (mode, action) {
            (_, None) => {}
            (Mode::Edit, Some(Action::Escape)) => quick.editing = None,
            (Mode::Edit, Some(_)) => {}
            (Mode::Search, Some(Action::Enter)) => quick.searching = false,
            (Mode::Search, Some(Action::Escape)) => {
                quick.query.clear();
                quick.searching = false;
                quick.selected = 0;
            }
            (_, Some(Action::Down)) => move_selection(quick, matches.len(), true),
            (_, Some(Action::Up)) => move_selection(quick, matches.len(), false),
            (Mode::Search, Some(_)) => {}
            (Mode::Browse, Some(action)) => {
                let target = matches.get(quick.selected).copied();
                match action {
                    Action::Search => focus_search = true,
                    Action::NewVariable => {
                        quick.editing = Some((variables.len(), EditKind::NewVariable));
                        quick.edit_text = quick.query.trim().to_string();
                    }
                    Action::NextEnv | Action::PrevEnv => {
                        cycle_environment(quick, cmds, &env_order, active_environment_id.as_deref(), scope, action == Action::NextEnv)
                    }
                    action => {
                        if let Some(var_idx) = target {
                            changed |= run_on_variable(ctx, quick, variables, var_idx, action);
                        }
                    }
                }
            }
        }

        ui.horizontal(|ui| {
            ui.label(RichText::new(&env_name).small().strong());
        });
        let search = search_field(ui, &mut quick.query, hint);
        if focus_search {
            search.request_focus();
        }
        quick.searching = search.has_focus();
        if search.changed() {
            quick.selected = 0;
            quick.scroll_to_selected = true;
        }
        ui.add_space(4.0);

        let matches = matching(variables, &quick.query);
        if matches.is_empty() && quick.editing.map(|(_, kind)| kind) != Some(EditKind::NewVariable) {
            ui.weak("No variables match");
        }
        crate::widgets::modal_scroll::vertical(320.0).auto_shrink([false, true]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (row, &var_idx) in matches.iter().enumerate() {
                let var = &mut variables[var_idx];
                if matches!(quick.editing, Some((idx, kind)) if idx == var_idx && kind != EditKind::NewVariable) {
                    changed |= edit_row(ui, quick, var);
                    continue;
                }
                let selected = row == quick.selected;
                let response = list_row(ui, selected, |ui| variable_row(ui, var));
                if selected && std::mem::take(&mut quick.scroll_to_selected) {
                    response.scroll_to_me(None);
                }
                if response.clicked() {
                    quick.selected = row;
                }
                if response.double_clicked() {
                    start_edit(quick, var_idx, var, EditKind::Value);
                }
                response.context_menu(|ui| {
                    quick.selected = row;
                    if let Some(action) = context_menu(ui, var) {
                        quick.queued = Some(action);
                        ui.ctx().request_repaint();
                    }
                });
            }
            if quick.editing.map(|(_, kind)| kind) == Some(EditKind::NewVariable) {
                changed |= new_variable_row(ui, quick, variables);
            }
        });

        ui.add_space(4.0);
        if let Some(notice) = &quick.notice {
            ui.label(RichText::new(notice).small().color(theme::color(ui, Tone::Warn)));
        }
        ui.label(RichText::new(shortcut_hints(mode, scope)).small().weak());
    });

    if changed {
        state.mark_dirty(&env_id, now);
    }
    if state.quick.editing.is_none() && !state.quick.searching && modal.should_close() {
        state.quick.open = false;
    }
}

fn move_selection(quick: &mut QuickVars, count: usize, down: bool) {
    if count == 0 {
        return;
    }
    quick.selected = match (down, quick.selected) {
        (true, s) => (s + 1) % count,
        (false, 0) => count - 1,
        (false, s) => s - 1,
    };
    quick.scroll_to_selected = true;
}

fn cycle_environment(
    quick: &mut QuickVars,
    cmds: &mut Commands,
    order: &[(String, String)],
    active: Option<&str>,
    scope: Scope,
    forward: bool,
) {
    if scope == Scope::Repeater || order.len() < 2 {
        quick.notice = Some("No other environment to switch to".to_string());
        return;
    }
    let current = order.iter().position(|(id, _)| Some(id.as_str()) == active).unwrap_or(0);
    let next = if forward { (current + 1) % order.len() } else { (current + order.len() - 1) % order.len() };
    cmds.push(Cmd::Select(Some(order[next].0.clone())));
    quick.notice = Some(format!("Switched environment: {}", order[next].1));
    quick.selected = 0;
}

/// Applies an action to the selected variable; returns whether the environment changed.
fn run_on_variable(ctx: &egui::Context, quick: &mut QuickVars, variables: &mut Vec<EnvironmentVariable>, var_idx: usize, action: Action) -> bool {
    match action {
        Action::Left | Action::Right => cycle_variant(&mut variables[var_idx], action == Action::Right),
        Action::Enter => {
            start_edit(quick, var_idx, &variables[var_idx], EditKind::Value);
            false
        }
        Action::RenameVariable => {
            start_edit(quick, var_idx, &variables[var_idx], EditKind::RenameVariable);
            false
        }
        Action::RenameVariant => {
            let var = &variables[var_idx];
            match var.variants.get(var.active_index.min(var.variants.len().saturating_sub(1))) {
                Some(variant) => {
                    quick.editing = Some((var_idx, EditKind::RenameVariant));
                    quick.edit_text = variant.name.clone();
                }
                None => quick.notice = Some("No variants yet; press n to add one".to_string()),
            }
            false
        }
        Action::NewVariant => {
            quick.editing = Some((var_idx, EditKind::NewVariant));
            quick.edit_text = format!("v{}", variables[var_idx].variants.len().max(1) + 1);
            false
        }
        Action::DeleteVariant => {
            let deleted = delete_active_variant(&mut variables[var_idx]);
            if !deleted {
                quick.notice = Some("Only one variant; nothing to delete".to_string());
            }
            deleted
        }
        Action::DeleteVariable => {
            if quick.pending_delete == Some(var_idx) {
                variables.remove(var_idx);
                quick.pending_delete = None;
                true
            } else {
                quick.pending_delete = Some(var_idx);
                quick.notice = Some(format!("Press D again to delete {}", variables[var_idx].key));
                false
            }
        }
        Action::CopyValue => {
            ctx.copy_text(variables[var_idx].current_value().to_string());
            quick.notice = Some("Copied value".to_string());
            false
        }
        Action::CopyTag => {
            let tag = format!("{{{{{}}}}}", variables[var_idx].key);
            quick.notice = Some(format!("Copied {tag}"));
            ctx.copy_text(tag);
            false
        }
        _ => false,
    }
}

/// Shift variants are tried first because a plain shortcut also matches with Shift held.
fn next_action(ui: &mut egui::Ui, mode: Mode) -> Option<Action> {
    ui.input_mut(|i| {
        let mut pressed = |mods: Modifiers, key: Key, action: Action| i.consume_key(mods, key).then_some(action);
        match mode {
            Mode::Edit => pressed(Modifiers::NONE, Key::Escape, Action::Escape),
            Mode::Search => pressed(Modifiers::NONE, Key::Enter, Action::Enter)
                .or_else(|| pressed(Modifiers::NONE, Key::Escape, Action::Escape))
                .or_else(|| pressed(Modifiers::NONE, Key::ArrowDown, Action::Down))
                .or_else(|| pressed(Modifiers::NONE, Key::ArrowUp, Action::Up)),
            Mode::Browse => pressed(Modifiers::COMMAND, Key::N, Action::NewVariable)
                .or_else(|| pressed(Modifiers::NONE, Key::ArrowDown, Action::Down))
                .or_else(|| pressed(Modifiers::NONE, Key::ArrowUp, Action::Up))
                .or_else(|| pressed(Modifiers::NONE, Key::ArrowLeft, Action::Left))
                .or_else(|| pressed(Modifiers::NONE, Key::ArrowRight, Action::Right))
                .or_else(|| pressed(Modifiers::NONE, Key::Enter, Action::Enter))
                .or_else(|| pressed(Modifiers::NONE, Key::Slash, Action::Search))
                .or_else(|| pressed(Modifiers::SHIFT, Key::E, Action::PrevEnv))
                .or_else(|| pressed(Modifiers::NONE, Key::E, Action::NextEnv))
                .or_else(|| pressed(Modifiers::SHIFT, Key::N, Action::NewVariable))
                .or_else(|| pressed(Modifiers::NONE, Key::N, Action::NewVariant))
                .or_else(|| pressed(Modifiers::SHIFT, Key::R, Action::RenameVariable))
                .or_else(|| pressed(Modifiers::NONE, Key::R, Action::RenameVariant))
                .or_else(|| pressed(Modifiers::SHIFT, Key::D, Action::DeleteVariable))
                .or_else(|| pressed(Modifiers::NONE, Key::D, Action::DeleteVariant))
                .or_else(|| pressed(Modifiers::SHIFT, Key::C, Action::CopyTag))
                .or_else(|| pressed(Modifiers::NONE, Key::C, Action::CopyValue)),
        }
    })
}

fn shortcut_hints(mode: Mode, scope: Scope) -> &'static str {
    match (mode, scope) {
        (Mode::Edit, _) => "Enter save  ·  Esc cancel",
        (Mode::Search, _) => "Enter done  ·  Esc clear  ·  ↑ ↓ select",
        (Mode::Browse, Scope::Workspace) => {
            "↑ ↓ select  ·  ← → variant  ·  Enter edit  ·  n/N new variant/variable  ·  r/R rename  ·  d/D delete  ·  c/C copy  ·  / search  ·  e/E environment  ·  Esc close"
        }
        (Mode::Browse, Scope::Repeater) => {
            "↑ ↓ select  ·  ← → variant  ·  Enter edit  ·  n/N new variant/variable  ·  r/R rename  ·  d/D delete  ·  c/C copy  ·  / search  ·  Esc close"
        }
    }
}

fn context_menu(ui: &mut egui::Ui, var: &EnvironmentVariable) -> Option<Action> {
    let has_variants = !var.variants.is_empty();
    let items = [
        ("Edit value", Action::Enter, true),
        ("Rename variable", Action::RenameVariable, true),
        ("Add variant", Action::NewVariant, true),
        ("Rename variant", Action::RenameVariant, has_variants),
        ("Delete variant", Action::DeleteVariant, var.variants.len() > 1),
        ("Copy value", Action::CopyValue, true),
        ("Copy {{tag}}", Action::CopyTag, true),
        ("Delete variable", Action::DeleteVariable, true),
    ];
    let mut chosen = None;
    for (label, action, enabled) in items {
        if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
            chosen = Some(action);
            ui.close();
        }
    }
    chosen
}

fn edit_row(ui: &mut egui::Ui, quick: &mut QuickVars, var: &mut EnvironmentVariable) -> bool {
    let Some((_, kind)) = quick.editing else { return false };
    let hint = match kind {
        EditKind::RenameVariable => "Variable name",
        EditKind::RenameVariant => "Variant name",
        EditKind::NewVariant => "New variant name",
        _ => "Value",
    };
    let renaming_key = kind == EditKind::RenameVariable;
    let edit = ui
        .horizontal(|ui| {
            if !renaming_key {
                key_cell(ui, &var.key);
            }
            ui.add(
                egui::TextEdit::singleline(&mut quick.edit_text)
                    .hint_text(hint)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(f32::INFINITY),
            )
        })
        .inner;
    if !edit_finished(ui, &edit) {
        return false;
    }
    let text = std::mem::take(&mut quick.edit_text);
    quick.editing = None;
    apply_edit(var, kind, text)
}

/// An edit ends on Enter or a click elsewhere; any other focus loss, such as an arrow key, keeps it open.
fn edit_finished(ui: &egui::Ui, edit: &egui::Response) -> bool {
    let keep_arrows = egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
    ui.memory_mut(|m| m.set_focus_lock_filter(edit.id, keep_arrows));
    let done = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter) || i.pointer.any_pressed());
    if !done {
        edit.request_focus();
    }
    done
}

fn new_variable_row(ui: &mut egui::Ui, quick: &mut QuickVars, variables: &mut Vec<EnvironmentVariable>) -> bool {
    let edit = ui
        .add(
            egui::TextEdit::singleline(&mut quick.edit_text)
                .hint_text("New variable name")
                .font(egui::TextStyle::Monospace)
                .desired_width(f32::INFINITY),
        );
    if !edit_finished(ui, &edit) {
        return false;
    }
    let key = std::mem::take(&mut quick.edit_text).trim().to_string();
    quick.editing = None;
    if key.is_empty() {
        return false;
    }
    variables.push(new_variable(key));
    quick.query.clear();
    quick.selected = variables.len() - 1;
    quick.scroll_to_selected = true;
    start_edit(quick, variables.len() - 1, &variables[variables.len() - 1], EditKind::Value);
    true
}

/// Name, active variant and value in fixed columns, so a long value truncates instead of overlapping the name.
fn variable_row(ui: &mut egui::Ui, var: &EnvironmentVariable) {
    key_cell(ui, &var.key);
    if var.variants.len() > 1 {
        let name = &var.variants[var.active_index.min(var.variants.len() - 1)].name;
        ui.label(RichText::new(name).small().weak()).on_hover_text("Variant; ← → to switch");
    }
    let value = if var.r#type == "secret" { "••••••" } else { var.current_value() };
    ui.add(egui::Label::new(RichText::new(value).monospace().weak()).truncate().selectable(false));
}

fn key_cell(ui: &mut egui::Ui, key: &str) {
    let width = (ui.available_width() * 0.36).min(180.0);
    let size = egui::vec2(width, ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(size, egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.set_width(width);
        ui.add(egui::Label::new(RichText::new(key).monospace()).truncate().selectable(false));
    });
}

fn start_edit(quick: &mut QuickVars, var_idx: usize, var: &EnvironmentVariable, kind: EditKind) {
    quick.editing = Some((var_idx, kind));
    quick.edit_text = match kind {
        EditKind::RenameVariable => var.key.clone(),
        _ => var.current_value().to_string(),
    };
}

fn apply_edit(var: &mut EnvironmentVariable, kind: EditKind, text: String) -> bool {
    let name = text.trim();
    match kind {
        EditKind::Value => set_value(var, text),
        EditKind::RenameVariable if !name.is_empty() => var.key = name.to_string(),
        EditKind::RenameVariant if !name.is_empty() => rename_active_variant(var, name),
        EditKind::NewVariant if !name.is_empty() => add_variant(var, name),
        _ => return false,
    }
    true
}

fn matching(variables: &[EnvironmentVariable], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    (0..variables.len())
        .filter(|&i| query.is_empty() || variables[i].key.to_lowercase().contains(&query))
        .collect()
}

fn new_variable(key: String) -> EnvironmentVariable {
    EnvironmentVariable {
        key,
        value: String::new(),
        enabled: true,
        r#type: "default".to_string(),
        active_index: 0,
        variants: Vec::new(),
    }
}

fn cycle_variant(var: &mut EnvironmentVariable, forward: bool) -> bool {
    let count = var.variants.len();
    if count < 2 {
        return false;
    }
    let current = var.active_index.min(count - 1);
    var.active_index = if forward { (current + 1) % count } else { (current + count - 1) % count };
    var.value = var.variants[var.active_index].value.clone();
    true
}

fn set_value(var: &mut EnvironmentVariable, value: String) {
    if let Some(variant) = var.variants.get_mut(var.active_index) {
        variant.value = value.clone();
    }
    var.value = value;
}

fn add_variant(var: &mut EnvironmentVariable, name: &str) {
    if var.variants.is_empty() {
        var.variants.push(VariableVariant { name: "default".to_string(), value: var.value.clone() });
    }
    var.variants.push(VariableVariant { name: name.to_string(), value: String::new() });
    var.active_index = var.variants.len() - 1;
    var.value = String::new();
}

fn rename_active_variant(var: &mut EnvironmentVariable, name: &str) {
    let last = var.variants.len().saturating_sub(1);
    if let Some(variant) = var.variants.get_mut(var.active_index.min(last)) {
        variant.name = name.to_string();
    }
}

fn delete_active_variant(var: &mut EnvironmentVariable) -> bool {
    if var.variants.len() < 2 {
        return false;
    }
    var.variants.remove(var.active_index.min(var.variants.len() - 1));
    var.active_index = var.active_index.min(var.variants.len() - 1);
    var.value = var.variants[var.active_index].value.clone();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use mitm_core::workspace::VariableVariant;

    fn with_variants() -> EnvironmentVariable {
        EnvironmentVariable {
            variants: vec![
                VariableVariant { name: "local".to_string(), value: "http://localhost".to_string() },
                VariableVariant { name: "prod".to_string(), value: "https://api.example.com".to_string() },
            ],
            ..new_variable("host".to_string())
        }
    }

    #[test]
    fn cycling_wraps_both_ways_and_skips_single_values() {
        let mut var = with_variants();
        assert!(cycle_variant(&mut var, false));
        assert_eq!(var.current_value(), "https://api.example.com");
        assert!(cycle_variant(&mut var, true));
        assert_eq!(var.value, "http://localhost");
        assert!(!cycle_variant(&mut new_variable("plain".to_string()), true));
    }

    #[test]
    fn setting_a_value_writes_the_active_variant() {
        let mut var = with_variants();
        var.active_index = 1;
        set_value(&mut var, "https://staging.example.com".to_string());
        assert_eq!(var.variants[1].value, "https://staging.example.com");
        assert_eq!(var.current_value(), "https://staging.example.com");
        assert_eq!(var.variants[0].value, "http://localhost");
    }

    #[test]
    fn matching_filters_keys_case_insensitively() {
        let vars = vec![new_variable("BASE_URL".to_string()), new_variable("token".to_string())];
        assert_eq!(matching(&vars, "url"), vec![0]);
        assert_eq!(matching(&vars, ""), vec![0, 1]);
    }

    #[test]
    fn adding_a_variant_keeps_the_old_value_as_default() {
        let mut var = new_variable("host".to_string());
        var.value = "http://localhost".to_string();
        add_variant(&mut var, "prod");
        assert_eq!(var.variants.len(), 2);
        assert_eq!(var.variants[0].name, "default");
        assert_eq!(var.variants[0].value, "http://localhost");
        assert_eq!(var.active_index, 1);
        assert_eq!(var.current_value(), "");
    }

    #[test]
    fn renaming_and_deleting_act_on_the_active_variant() {
        let mut var = with_variants();
        var.active_index = 1;
        rename_active_variant(&mut var, "live");
        assert_eq!(var.variants[1].name, "live");
        assert!(delete_active_variant(&mut var));
        assert_eq!(var.variants.len(), 1);
        assert_eq!(var.current_value(), "http://localhost");
        assert!(!delete_active_variant(&mut var));
    }

    #[test]
    fn blank_names_are_not_applied() {
        let mut var = with_variants();
        assert!(!apply_edit(&mut var, EditKind::RenameVariable, "  ".to_string()));
        assert!(apply_edit(&mut var, EditKind::RenameVariable, " base ".to_string()));
        assert_eq!(var.key, "base");
    }

    fn press(key: Key) -> egui::Event {
        egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: Modifiers::NONE }
    }

    #[test]
    fn arrow_keys_stay_in_the_rename_box() {
        let mut state = EnvironmentsState::default();
        state.environments.push(mitm_core::workspace::Environment {
            id: "e".into(),
            workspace_id: "w".into(),
            name: "Dev".into(),
            is_active: true,
            variables: vec![with_variants()],
            created_at_ms: 0,
            updated_at_ms: 0,
        });
        state.active_environment_id = Some("e".into());
        state.quick.toggle(Scope::Workspace);
        let ctx = egui::Context::default();
        let mut cmds = Commands::default();
        let mut frame = |state: &mut EnvironmentsState, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| show(ui.ctx(), state, &mut cmds, 0.0));
            output.textures_delta.clear();
        };
        frame(&mut state, vec![]);
        frame(&mut state, vec![press(Key::R)]);
        assert!(state.quick.editing.is_some());
        for _ in 0..3 {
            frame(&mut state, vec![]);
        }
        frame(&mut state, vec![press(Key::ArrowLeft)]);
        frame(&mut state, vec![press(Key::ArrowRight)]);
        assert_eq!(state.environments[0].variables[0].active_index, 0);
        assert!(state.quick.editing.is_some());
    }

    #[test]
    fn arrow_keys_stay_in_the_value_box() {
        let mut state = EnvironmentsState::default();
        let mut var = with_variants();
        var.active_index = 1;
        var.value = var.variants[1].value.clone();
        state.environments.push(mitm_core::workspace::Environment {
            id: "e".into(),
            workspace_id: "w".into(),
            name: "Dev".into(),
            is_active: true,
            variables: vec![var],
            created_at_ms: 0,
            updated_at_ms: 0,
        });
        state.active_environment_id = Some("e".into());
        state.quick.toggle(Scope::Workspace);
        let ctx = egui::Context::default();
        let mut cmds = Commands::default();
        let mut frame = |state: &mut EnvironmentsState, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| show(ui.ctx(), state, &mut cmds, 0.0));
            output.textures_delta.clear();
        };
        frame(&mut state, vec![]);
        frame(&mut state, vec![press(Key::Enter)]);
        assert_eq!(state.quick.editing.map(|(_, kind)| kind), Some(EditKind::Value));
        for _ in 0..3 {
            frame(&mut state, vec![]);
        }
        assert!(ctx.memory(|m| m.focused()).is_some());
        for _ in 0..60 {
            frame(&mut state, vec![press(Key::ArrowLeft)]);
            assert!(state.quick.editing.is_some(), "left arrow ended the edit");
        }
        for _ in 0..80 {
            frame(&mut state, vec![press(Key::ArrowRight)]);
            assert!(state.quick.editing.is_some(), "right arrow ended the edit");
        }
        assert_eq!(state.environments[0].variables[0].active_index, 1);

        frame(&mut state, vec![egui::Event::Text("!".to_string())]);
        frame(&mut state, vec![press(Key::Enter)]);
        assert!(state.quick.editing.is_none());
        assert!(state.environments[0].variables[0].current_value().contains('!'));
    }
}
