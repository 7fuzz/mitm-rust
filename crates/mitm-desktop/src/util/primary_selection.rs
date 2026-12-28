//! Linux middle-click paste and select-to-copy for egui text, which egui does not do itself. Selected text is offered
//! as the PRIMARY selection once the mouse is released, and a middle-click over a text field pastes it there. The
//! normal clipboard is never touched.
use eframe::egui::{self, CursorIcon, Event, PointerButton};

pub struct PrimarySelection {
    read: fn() -> Option<String>,
    write: fn(&str),
    over_text: bool,
    swallow_middle_release: bool,
    pending_paste: Option<String>,
    selection_may_have_changed: bool,
    probing: bool,
}

impl Default for PrimarySelection {
    fn default() -> Self {
        Self::new(super::primary_clipboard::get, super::primary_clipboard::set)
    }
}

impl PrimarySelection {
    fn new(read: fn() -> Option<String>, write: fn(&str)) -> Self {
        Self { read, write, over_text: false, swallow_middle_release: false, pending_paste: None, selection_may_have_changed: false, probing: false }
    }

    /// A middle-click over a text field becomes a left click, which focuses the field and places the caret; the paste
    /// follows in the next frame, since the field only takes it once it has focus. Anywhere else it is left alone.
    pub fn on_raw_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let probe = std::mem::take(&mut self.selection_may_have_changed);
        let paste = self.pending_paste.take();
        let mut events = Vec::with_capacity(raw.events.len() + 3);
        for event in raw.events.drain(..) {
            match &event {
                Event::PointerButton { pos, button: PointerButton::Middle, pressed: true, modifiers } if self.over_text => {
                    match (self.read)().filter(|text| !text.is_empty()) {
                        Some(text) => {
                            for pressed in [true, false] {
                                events.push(Event::PointerButton { pos: *pos, button: PointerButton::Primary, pressed, modifiers: *modifiers });
                            }
                            self.pending_paste = Some(text);
                            self.swallow_middle_release = true;
                        }
                        None => events.push(event),
                    }
                }
                Event::PointerButton { button: PointerButton::Middle, pressed: false, .. } if std::mem::take(&mut self.swallow_middle_release) => {}
                Event::PointerButton { button: PointerButton::Primary, pressed: false, .. } => {
                    self.selection_may_have_changed = true;
                    events.push(event);
                }
                _ => events.push(event),
            }
        }
        events.extend(paste.map(Event::Paste));
        self.probing = probe && !events.contains(&Event::Copy);
        if self.probing {
            events.push(Event::Copy);
        }
        raw.events = events;
        // The selection settles in the frame that handles the release, so the probe goes into the following one.
        if self.selection_may_have_changed || self.pending_paste.is_some() {
            ctx.request_repaint();
        }
    }

    /// Text that widgets copy in response to the probe belongs to the selection, not to the clipboard.
    pub fn after_frame(&mut self, ctx: &egui::Context) {
        self.over_text = ctx.output(|o| o.cursor_icon) == CursorIcon::Text;
        if !std::mem::take(&mut self.probing) {
            return;
        }
        let copied = ctx.output_mut(|o| {
            let mut copied = None;
            o.commands.retain(|command| match command {
                egui::OutputCommand::CopyText(text) => {
                    copied = Some(text.clone());
                    false
                }
                _ => true,
            });
            copied
        });
        if let Some(text) = copied.filter(|text| !text.is_empty()) {
            (self.write)(&text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn pasted() -> Option<String> {
        Some("PASTED".into())
    }

    fn nothing() -> Option<String> {
        None
    }

    fn ignore(_: &str) {}

    fn frame(ctx: &egui::Context, selection: &mut PrimarySelection, text: &mut String, events: Vec<Event>) -> egui::FullOutput {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))),
            events,
            ..Default::default()
        };
        selection.on_raw_input(ctx, &mut raw);
        let mut output = ctx.run_ui(raw, |ui| {
            ui.add(egui::TextEdit::multiline(text).desired_width(300.0));
            selection.after_frame(ui.ctx());
        });
        output.textures_delta.clear();
        output
    }

    fn press(button: PointerButton, pressed: bool, x: f32) -> Event {
        Event::PointerButton { pos: egui::pos2(x, 14.0), button, pressed, modifiers: Default::default() }
    }

    fn hover(x: f32) -> Event {
        Event::PointerMoved(egui::pos2(x, 14.0))
    }

    #[test]
    fn middle_click_over_a_text_field_pastes_the_selection_at_the_click() {
        let ctx = egui::Context::default();
        let mut selection = PrimarySelection::new(pasted, ignore);
        let mut text = "hello".to_string();
        frame(&ctx, &mut selection, &mut text, vec![]);
        frame(&ctx, &mut selection, &mut text, vec![hover(12.0)]);
        frame(&ctx, &mut selection, &mut text, vec![press(PointerButton::Middle, true, 12.0)]);
        frame(&ctx, &mut selection, &mut text, vec![press(PointerButton::Middle, false, 12.0)]);
        frame(&ctx, &mut selection, &mut text, vec![]);
        assert_eq!(text, "hPASTEDello");
    }

    #[test]
    fn middle_click_without_a_text_field_or_selection_is_left_alone() {
        let ctx = egui::Context::default();
        let mut text = "hello".to_string();
        let middle = || vec![press(PointerButton::Middle, true, 12.0), press(PointerButton::Middle, false, 12.0)];

        let mut away = PrimarySelection::new(pasted, ignore);
        frame(&ctx, &mut away, &mut text, vec![hover(380.0)]);
        frame(&ctx, &mut away, &mut text, middle());
        assert_eq!(text, "hello");

        let mut empty = PrimarySelection::new(nothing, ignore);
        frame(&ctx, &mut empty, &mut text, vec![hover(12.0)]);
        let mut raw = egui::RawInput { events: middle(), ..Default::default() };
        empty.on_raw_input(&ctx, &mut raw);
        assert!(raw.events.iter().all(|e| matches!(e, Event::PointerButton { button: PointerButton::Middle, .. })));
        assert_eq!(text, "hello");
    }

    static OFFERED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn offer(text: &str) {
        OFFERED.lock().unwrap().push(text.to_string());
    }

    fn select_everything(ctx: &egui::Context, selection: &mut PrimarySelection, text: &mut String) -> Vec<egui::FullOutput> {
        vec![
            frame(ctx, selection, text, vec![]),
            frame(ctx, selection, text, vec![hover(5.0)]),
            frame(ctx, selection, text, vec![press(PointerButton::Primary, true, 5.0)]),
            frame(ctx, selection, text, vec![hover(120.0)]),
            frame(ctx, selection, text, vec![press(PointerButton::Primary, false, 120.0)]),
            frame(ctx, selection, text, vec![]),
        ]
    }

    #[test]
    fn releasing_a_text_selection_offers_it_without_touching_the_clipboard() {
        let ctx = egui::Context::default();
        let mut selection = PrimarySelection::new(nothing, offer);
        let mut text = "select me".to_string();
        let outputs = select_everything(&ctx, &mut selection, &mut text);
        assert_eq!(OFFERED.lock().unwrap().as_slice(), ["select me"]);
        assert!(outputs.iter().all(|o| !o.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(_)))));
    }

    static LEAKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn leak(text: &str) {
        LEAKED.lock().unwrap().push(text.to_string());
    }

    #[test]
    fn a_real_copy_still_goes_to_the_clipboard() {
        let ctx = egui::Context::default();
        let mut selection = PrimarySelection::new(nothing, leak);
        let mut text = "select me".to_string();
        select_everything(&ctx, &mut selection, &mut text);
        LEAKED.lock().unwrap().clear();
        let output = frame(&ctx, &mut selection, &mut text, vec![Event::Copy]);
        assert!(output.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(t) if t == "select me")));
        assert!(LEAKED.lock().unwrap().is_empty());
    }
}
