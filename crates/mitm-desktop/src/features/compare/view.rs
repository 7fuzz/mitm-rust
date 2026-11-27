use eframe::egui::{self, RichText};
use crate::app::command::{AppCommand, Commands};
use crate::ui::icons;
use crate::ui::theme::{self, Tone};
use crate::util::copy::Exchange;
use crate::widgets::diff;
use super::report::Section;
use super::{Cmd, CompareState, Entry, Slot};

pub fn show(ui: &mut egui::Ui, state: &CompareState, cmds: &mut Commands) {
    ui.horizontal(|ui| {
        if ui.button("Swap").clicked() {
            cmds.push(Cmd::Swap);
        }
        if ui.button("Clear").clicked() {
            cmds.push(Cmd::Clear);
        }
    });
    ui.add_space(6.0);
    slot_label(ui, Slot::A, state.a.as_ref());
    slot_label(ui, Slot::B, state.b.as_ref());
    ui.add_space(8.0);

    egui::ScrollArea::vertical().id_salt("compare_sections").auto_shrink([false, false]).show(ui, |ui| {
        for section in &state.sections {
            section_view(ui, section);
        }
    });
}

fn slot_label(ui: &mut egui::Ui, slot: Slot, entry: Option<&Entry>) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(slot.name()).strong().monospace());
        match entry {
            Some(entry) => ui.add(egui::Label::new(RichText::new(&entry.label).monospace()).truncate()),
            None => ui.label(RichText::new("empty").weak()),
        };
    });
}

fn section_view(ui: &mut egui::Ui, section: &Section) {
    if section.is_identical() {
        ui.label(RichText::new(format!("{} {}", icons::CHECK, section.title)).color(theme::color(ui, Tone::Success)));
        return;
    }
    ui.horizontal(|ui| {
        ui.label(RichText::new(section.title).strong());
        ui.label(RichText::new(format!("+{} -{}", section.added, section.removed)).weak());
    });
    diff::show(ui, section.title, &section.lines);
    ui.add_space(8.0);
}

/// The "Compare" submenu of a request/response view; `exchange` is what gets sent.
pub fn send_menu(ui: &mut egui::Ui, cmds: &mut Commands, exchange: Option<&Exchange>) {
    ui.add_enabled_ui(exchange.is_some(), |ui| {
        ui.menu_button("Compare", |ui| {
            for slot in [Slot::A, Slot::B] {
                if ui.button(format!("Set as {}", slot.name())).clicked() {
                    if let Some(exchange) = exchange {
                        cmds.push(AppCommand::SendToCompare(slot, exchange.clone()));
                    }
                    ui.close();
                }
            }
        });
    });
}
