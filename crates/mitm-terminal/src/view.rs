use crate::input::{clipboard_action, cut_is_ctrl_x, key_bytes, paste_payload, ClipboardAction};
use crate::primary;
use crate::session::Session;
use crate::theme::Theme;
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{viewport_to_point, TermMode};
use egui::{Event, EventFilter, FontId, Key, PointerButton, Pos2, Rect, Sense, Vec2};

const PADDING: f32 = 4.0;

fn copy_to_clipboard(text: String) {
    if let Ok(mut clipboard) = arboard::Clipboard::new() {
        let _ = clipboard.set_text(text);
    }
}

fn write_paste(session: &Session, text: &str) {
    let bracketed = session.term.lock().unwrap().mode().contains(TermMode::BRACKETED_PASTE);
    session.term.lock().unwrap().scroll_display(Scroll::Bottom);
    session.write(&paste_payload(text, bracketed));
}

fn paste(session: &Session) {
    if let Ok(text) = arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
        write_paste(session, &text);
    }
}

fn paste_primary(session: &Session) {
    if let Some(text) = primary::get().filter(|t| !t.is_empty()) {
        write_paste(session, &text);
    }
}

fn selected_text(session: &Session) -> Option<String> {
    session.term.lock().unwrap().selection_to_string().filter(|t| !t.is_empty())
}

fn copy_selection(session: &Session) {
    if let Some(text) = selected_text(session) {
        copy_to_clipboard(text);
    }
}

fn offer_selection(session: &Session) {
    if let Some(text) = selected_text(session) {
        primary::set(&text);
    }
}

fn has_selection_now(session: &Session) -> bool {
    selected_text(session).is_some()
}

fn clear_selection(session: &Session) {
    session.term.lock().unwrap().selection = None;
}

fn handle_keyboard(ui: &egui::Ui, session: &Session) {
    let events = ui.input(|i| i.events.clone());
    let alt = ui.input(|i| i.modifiers.alt);
    let mode = *session.term.lock().unwrap().mode();
    let has_selection = selected_text(session).is_some();
    let modifiers = ui.input(|i| i.modifiers);
    let ctrl_x_key = events.iter().any(|e| matches!(e, Event::Key { key: Key::X, pressed: true, modifiers, .. } if modifiers.ctrl));
    for event in events {
        match event {
            Event::Paste(text) => write_paste(session, &text),
            Event::Cut if cut_is_ctrl_x(modifiers, ctrl_x_key) => {
                clear_selection(session);
                session.term.lock().unwrap().scroll_display(Scroll::Bottom);
                session.write(&[0x18]);
            }
            Event::Key { key, pressed: true, modifiers, .. } => match clipboard_action(key, modifiers, has_selection) {
                Some(ClipboardAction::Copy) => copy_selection(session),
                Some(ClipboardAction::CopyAndClear) => {
                    copy_selection(session);
                    clear_selection(session);
                }
                Some(ClipboardAction::Paste) => paste(session),
                Some(ClipboardAction::Ignore) => {}
                None => {
                    if let Some(bytes) = key_bytes(key, modifiers, mode) {
                        clear_selection(session);
                        session.term.lock().unwrap().scroll_display(Scroll::Bottom);
                        session.write(&bytes);
                    }
                }
            },
            Event::Text(text) => {
                clear_selection(session);
                session.term.lock().unwrap().scroll_display(Scroll::Bottom);
                if alt {
                    session.write(&[&[0x1b][..], text.as_bytes()].concat());
                } else {
                    session.write(text.as_bytes());
                }
            }
            _ => {}
        }
    }
}

const MAX_EDGE_SCROLL_LINES: i32 = 6;

/// Lines to scroll per frame while a selection is dragged past the top (positive, towards history) or the bottom
/// (negative) of the view; the further out the pointer, the faster.
fn edge_scroll_lines(y: f32, top: f32, bottom: f32, cell_h: f32) -> i32 {
    let (beyond, up) = if y < top {
        (top - y, true)
    } else if y > bottom {
        (y - bottom, false)
    } else {
        return 0;
    };
    let lines = ((1.0 + beyond / cell_h) as i32).min(MAX_EDGE_SCROLL_LINES);
    if up { lines } else { -lines }
}

pub fn show(ui: &mut egui::Ui, session: &mut Session, theme: &Theme, font: &FontId) {
    let (cell_w, cell_h) = ui.fonts_mut(|f| (f.glyph_width(font, 'M'), f.row_height(font)));
    let available = ui.available_size();
    let (rect, response) = ui.allocate_exact_size(available, Sense::click_and_drag());
    let rect = rect.shrink(PADDING);

    let cols = (rect.width() / cell_w).floor() as usize;
    let rows = (rect.height() / cell_h).floor() as usize;
    session.resize(cols, rows);

    if std::mem::take(&mut session.wants_focus) || response.clicked() || response.drag_started() {
        response.request_focus();
    }
    ui.memory_mut(|m| {
        m.set_focus_lock_filter(
            response.id,
            EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
        )
    });
    if response.has_focus() {
        handle_keyboard(ui, session);
    }

    let cell_at = |pos: Pos2| -> (Point, Side) {
        let x = ((pos.x - rect.left()) / cell_w).max(0.0);
        let col = (x as usize).min(cols.saturating_sub(1));
        let row = (((pos.y - rect.top()) / cell_h).max(0.0) as usize).min(rows.saturating_sub(1));
        let side = if x.fract() < 0.5 { Side::Left } else { Side::Right };
        let offset = session.term.lock().unwrap().grid().display_offset();
        (viewport_to_point(offset, Point::new(row, Column(col))), side)
    };

    if let Some(pos) = response.interact_pointer_pos() {
        let kind = if response.triple_clicked() {
            Some(SelectionType::Lines)
        } else if response.double_clicked() {
            Some(SelectionType::Semantic)
        } else if response.drag_started() {
            Some(SelectionType::Simple)
        } else {
            None
        };
        if kind.is_none() && response.dragged() {
            let lines = edge_scroll_lines(pos.y, rect.top(), rect.bottom(), cell_h);
            if lines != 0 {
                let mut term = session.term.lock().unwrap();
                if !term.mode().contains(TermMode::ALT_SCREEN) {
                    term.scroll_display(Scroll::Delta(lines));
                }
                ui.ctx().request_repaint();
            }
        }
        let mut term = session.term.lock().unwrap();
        if let Some(kind) = kind {
            let anchor = if kind == SelectionType::Simple { ui.input(|i| i.pointer.press_origin()).unwrap_or(pos) } else { pos };
            let (point, side) = cell_at(anchor);
            term.selection = Some(Selection::new(kind, point, side));
            if kind == SelectionType::Simple {
                let (point, side) = cell_at(pos);
                if let Some(selection) = term.selection.as_mut() {
                    selection.update(point, side);
                }
            }
        } else if response.dragged() {
            let (point, side) = cell_at(pos);
            if let Some(selection) = term.selection.as_mut() {
                selection.update(point, side);
            }
        }
    }
    if response.clicked() {
        session.term.lock().unwrap().selection = None;
    }
    if response.drag_stopped() || response.double_clicked() || response.triple_clicked() {
        offer_selection(session);
        if theme.copy_on_select {
            copy_selection(session);
        }
    }
    if response.clicked_by(PointerButton::Middle) {
        paste_primary(session);
    }
    if response.secondary_clicked() {
        if has_selection_now(session) {
            copy_selection(session);
            clear_selection(session);
        } else {
            paste(session);
        }
    }

    if response.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        let lines = (scroll / cell_h).round() as i32;
        if lines != 0 {
            let mut term = session.term.lock().unwrap();
            if term.mode().contains(TermMode::ALT_SCREEN) {
                let arrow = if lines > 0 { b"\x1b[A" } else { b"\x1b[B" };
                for _ in 0..lines.abs() {
                    session.write(arrow);
                }
            } else {
                term.scroll_display(Scroll::Delta(lines));
            }
        }
    }

    let metrics = Metrics { rect, cell_w, cell_h };
    paint(ui, session, theme, font, metrics, response.has_focus());
}

struct Metrics {
    rect: Rect,
    cell_w: f32,
    cell_h: f32,
}

fn paint(ui: &egui::Ui, session: &Session, theme: &Theme, font: &FontId, metrics: Metrics, focused: bool) {
    let Metrics { rect, cell_w, cell_h } = metrics;
    let painter = ui.painter_at(rect.expand(PADDING));
    painter.rect_filled(rect.expand(PADDING), 0.0, theme.bg);

    let term = session.term.lock().unwrap();
    let content = term.renderable_content();
    let offset = content.display_offset as i32;
    let cell_pos = |line: i32, col: usize| {
        Pos2::new(rect.left() + col as f32 * cell_w, rect.top() + (line + offset) as f32 * cell_h)
    };
    let show_cursor = content.mode.contains(TermMode::SHOW_CURSOR);
    let cursor = content.cursor.point;
    let mut cursor_char = None;

    for indexed in content.display_iter {
        let cell = indexed.cell;
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        if show_cursor && indexed.point == cursor {
            cursor_char = Some(cell.c);
        }
        let (line, col) = (indexed.point.line.0, indexed.point.column.0);
        let (mut fg, mut bg) = (theme.resolve(cell.fg), theme.resolve(cell.bg));
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if cell.flags.contains(Flags::DIM) {
            fg = fg.gamma_multiply(0.6);
        }
        let width = if cell.flags.contains(Flags::WIDE_CHAR) { 2.0 } else { 1.0 } * cell_w;
        let origin = cell_pos(line, col);
        let cell_rect = Rect::from_min_size(origin, Vec2::new(width, cell_h));

        if content.selection.is_some_and(|s| s.contains(indexed.point)) {
            painter.rect_filled(cell_rect, 0.0, theme.selection);
        } else if bg != theme.bg {
            painter.rect_filled(cell_rect, 0.0, bg);
        }

        if cell.c != ' ' && cell.c != '\0' && !cell.flags.contains(Flags::HIDDEN) {
            painter.text(origin, egui::Align2::LEFT_TOP, cell.c, font.clone(), fg);
        }
        if cell.flags.intersects(Flags::ALL_UNDERLINES) {
            let y = origin.y + cell_h - 1.0;
            painter.line_segment([Pos2::new(origin.x, y), Pos2::new(origin.x + width, y)], (1.0, fg));
        }
        if cell.flags.contains(Flags::STRIKEOUT) {
            let y = origin.y + cell_h / 2.0;
            painter.line_segment([Pos2::new(origin.x, y), Pos2::new(origin.x + width, y)], (1.0, fg));
        }
    }

    if show_cursor {
        let origin = cell_pos(cursor.line.0, cursor.column.0);
        let cursor_rect = Rect::from_min_size(origin, Vec2::new(cell_w, cell_h));
        if focused {
            painter.rect_filled(cursor_rect, 0.0, theme.cursor);
            if let Some(c) = cursor_char.filter(|c| *c != ' ' && *c != '\0') {
                painter.text(origin, egui::Align2::LEFT_TOP, c, font.clone(), theme.bg);
            }
        } else {
            painter.rect_stroke(cursor_rect, 0.0, (1.0, theme.cursor), egui::StrokeKind::Inside);
        }
    }
}


#[cfg(test)]
mod tests {
    use super::edge_scroll_lines;

    #[test]
    fn dragging_past_an_edge_scrolls_that_way_faster_the_further_out() {
        assert_eq!(edge_scroll_lines(50.0, 10.0, 100.0, 10.0), 0);
        assert_eq!(edge_scroll_lines(5.0, 10.0, 100.0, 10.0), 1);
        assert_eq!(edge_scroll_lines(-10.0, 10.0, 100.0, 10.0), 3);
        assert_eq!(edge_scroll_lines(105.0, 10.0, 100.0, 10.0), -1);
        assert_eq!(edge_scroll_lines(900.0, 10.0, 100.0, 10.0), -6);
    }

    use super::*;

    #[test]
    fn renders_a_frame_and_sizes_the_pty_to_the_panel() {
        let ctx = egui::Context::default();
        let args = ["-c".to_string(), "printf hi; sleep 2".to_string()];
        let mut session = Session::spawn("t".into(), "sh", &args, &[], 100, ctx.clone()).unwrap();
        let theme = Theme::default();
        let font = FontId::monospace(14.0);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            show(ui, &mut session, &theme, &font);
        });
        output.textures_delta.clear();
        assert_ne!(session.size, (100, 30));
    }
}
