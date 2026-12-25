use eframe::egui;

struct Dragged {
    list: &'static str,
    name: String,
}

/// Makes `row` draggable within `list` and marks the drop spot; reports `(dragged name, after)` when one is dropped on it.
pub fn row(ui: &egui::Ui, row: &egui::Response, list: &'static str, name: &str) -> Option<(String, bool)> {
    if row.drag_started() {
        row.dnd_set_drag_payload(Dragged { list, name: name.to_string() });
    }
    let other = |d: &Dragged| d.list == list && d.name != name;
    let after = || row.ctx.pointer_interact_pos().is_some_and(|p| p.y > row.rect.center().y);
    if row.dnd_hover_payload::<Dragged>().is_some_and(|d| other(&d)) {
        let y = if after() { row.rect.bottom() } else { row.rect.top() };
        ui.painter().hline(row.rect.x_range(), y, egui::Stroke::new(2.0, ui.visuals().selection.stroke.color));
    }
    row.dnd_release_payload::<Dragged>().filter(|d| other(d)).map(|d| (d.name.clone(), after()))
}

/// `names` with `dragged` moved next to `target` (after it when `after`).
pub fn moved(names: &[String], dragged: &str, target: &str, after: bool) -> Vec<String> {
    let mut out: Vec<String> = names.iter().filter(|n| *n != dragged).cloned().collect();
    let at = out.iter().position(|n| n == target).map_or(out.len(), |i| i + usize::from(after));
    out.insert(at, dragged.to_string());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_dragged_name_lands_before_or_after_its_target() {
        let list = names(&["a", "b", "c", "d"]);
        assert_eq!(moved(&list, "d", "b", false), names(&["a", "d", "b", "c"]));
        assert_eq!(moved(&list, "a", "c", true), names(&["b", "c", "a", "d"]));
        assert_eq!(moved(&list, "b", "gone", true), names(&["a", "c", "d", "b"]));
    }
}
