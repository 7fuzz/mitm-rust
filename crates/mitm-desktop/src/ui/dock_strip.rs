//! egui_dock only folds a collapsed panel into a bar when it sits above or below another one. Beside another panel it
//! hides the content but keeps the width, so here the split narrows to a side strip of vertical tab names and
//! widens back to the old size when the panel is opened again.
use std::collections::HashMap;

use eframe::egui::{self, epaint::TextShape, vec2, Align2, FontId, Rect, Sense, Stroke};
use egui_dock::{DockState, Node, NodePath, TabIndex};

use super::dock::Tab;
use super::theme::Palette;

const STRIP_WIDTH: f32 = 32.0;

#[derive(Default)]
pub struct Strips {
    restore: HashMap<NodePath, f32>,
}

impl Strips {
    pub fn fit_splits(&mut self, dock: &mut DockState<Tab>) {
        let splits: Vec<(NodePath, bool, bool)> = dock
            .iter_all_nodes()
            .filter(|(_, node)| node.is_horizontal())
            .map(|(path, _)| (path, dock[path.surface][path.node.left()].is_collapsed(), dock[path.surface][path.node.right()].is_collapsed()))
            .collect();
        for (path, left, right) in splits {
            let Node::Horizontal(split) = &mut dock[path.surface][path.node] else { continue };
            match (left, right) {
                (true, false) | (false, true) => {
                    let width = split.rect.width();
                    if width <= STRIP_WIDTH * 2.0 {
                        continue;
                    }
                    self.restore.entry(path).or_insert(split.fraction);
                    let strip = STRIP_WIDTH / width;
                    split.fraction = if left { strip } else { 1.0 - strip };
                }
                (false, false) => {
                    if let Some(fraction) = self.restore.remove(&path) {
                        split.fraction = fraction;
                    }
                }
                (true, true) => {}
            }
        }
        self.restore.retain(|path, _| dock[path.surface][path.node].is_horizontal());
    }
}

fn is_strip(rect: Rect) -> bool {
    rect.width() > 0.0 && rect.width() <= STRIP_WIDTH + 2.0
}

pub fn show(ui: &mut egui::Ui, dock: &mut DockState<Tab>) {
    let palette = Palette::of(ui.visuals());
    let mut picked: Option<(NodePath, usize)> = None;
    for (path, leaf) in dock.iter_leaves() {
        if !path.surface.is_main() || !leaf.collapsed || !is_strip(leaf.rect) {
            continue;
        }
        let rect = leaf.rect;
        let painter = ui.painter();
        painter.rect_filled(rect, 0.0, palette.base);
        let edge = if rect.center().x < ui.max_rect().center().x { rect.right() } else { rect.left() };
        painter.vline(edge, rect.y_range(), Stroke::new(1.0, palette.border));

        let button = Rect::from_min_size(rect.min, vec2(rect.width(), 30.0));
        let response = ui.interact(button, ui.id().with(("strip_expand", path)), Sense::click()).on_hover_text("Expand");
        let color = if response.hovered() { palette.text } else { palette.text_weak };
        painter.text(button.center(), Align2::CENTER_CENTER, if edge == rect.right() { "▶" } else { "◀" }, FontId::proportional(11.0), color);
        if response.clicked() {
            picked = Some((path, leaf.active.0));
        }

        let font = FontId::proportional(13.0);
        let mut top = button.bottom() + 6.0;
        for (index, tab) in leaf.tabs.iter().enumerate() {
            let active = TabIndex(index) == leaf.active;
            let galley = painter.layout_no_wrap(tab.name().to_string(), font.clone(), if active { palette.text_strong } else { palette.text_weak });
            let cell = Rect::from_min_size(egui::pos2(rect.left(), top), vec2(rect.width(), galley.size().x + 16.0));
            top = cell.bottom() + 2.0;
            if cell.top() > rect.bottom() {
                break;
            }
            let response = ui.interact(cell, ui.id().with(("strip_tab", path, index)), Sense::click());
            if response.hovered() {
                painter.rect_filled(cell, 0.0, palette.hover);
            }
            let origin = egui::pos2(cell.center().x + galley.size().y / 2.0, cell.top() + 8.0);
            painter.add(TextShape::new(origin, galley, palette.text).with_angle(std::f32::consts::FRAC_PI_2));
            if response.clicked() {
                picked = Some((path, index));
            }
        }
    }
    if let Some((path, index)) = picked {
        expand(dock, path, index);
    }
}

fn expand(dock: &mut DockState<Tab>, path: NodePath, tab: usize) {
    let Ok(leaf) = dock.leaf_mut(path) else { return };
    leaf.collapsed = false;
    leaf.active = TabIndex(tab.min(leaf.tabs.len().saturating_sub(1)));
    let mut parent = path.node.parent();
    while let Some(index) = parent {
        parent = index.parent();
        let surface = &mut dock[path.surface];
        let (left, right) = (surface[index.left()].collapsed_leaf_count(), surface[index.right()].collapsed_leaf_count());
        let horizontal = surface[index].is_horizontal();
        surface[index].set_collapsed(false);
        surface[index].set_collapsed_leaf_count(if horizontal { left.max(right) } else { left + right });
    }
    dock.set_focused_node_and_surface(path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_dock::NodeIndex;
    use egui_dock::Split;

    fn side_by_side() -> (DockState<Tab>, NodePath) {
        let mut dock = DockState::new(vec![Tab::Traffic]);
        let main = NodePath { surface: egui_dock::SurfaceIndex::main(), node: NodeIndex::root() };
        dock.split(main, Split::Right, 0.5, Node::leaf(Tab::Repeater));
        if let Node::Horizontal(split) = &mut dock[main.surface][main.node] {
            split.rect = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(1000.0, 600.0));
        }
        (dock, main)
    }

    #[test]
    fn collapsed_leaf_narrows_to_a_strip_and_the_old_split_comes_back() {
        let (mut dock, root) = side_by_side();
        let right = NodePath { surface: root.surface, node: root.node.right() };
        dock.leaf_mut(right).unwrap().collapsed = true;
        dock[root.surface][root.node].set_collapsed(false);
        let mut strips = Strips::default();
        strips.fit_splits(&mut dock);
        let Node::Horizontal(split) = &dock[root.surface][root.node] else { panic!() };
        assert!((split.fraction - (1.0 - STRIP_WIDTH / 1000.0)).abs() < 1e-4);
        expand(&mut dock, right, 0);
        strips.fit_splits(&mut dock);
        let Node::Horizontal(split) = &dock[root.surface][root.node] else { panic!() };
        assert_eq!(split.fraction, 0.5);
    }
}
