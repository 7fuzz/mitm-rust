use egui_dock::{DockState, NodeIndex, NodePath, SurfaceIndex, TabPath};
use serde::{Deserialize, Deserializer, Serialize};
use crate::ui::dock::Tab;
use crate::util::known_variant;

/// The dock as saved. Tabs this version no longer has are closed on load; `None` when nothing else was open.
#[derive(Serialize, Deserialize, Default)]
#[serde(from = "StoredLayout")]
pub struct DockLayout(pub Option<DockState<Tab>>);

#[derive(Deserialize)]
struct StoredLayout(Option<DockState<StoredTab>>);

struct StoredTab(Option<Tab>);

impl<'de> Deserialize<'de> for StoredTab {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        known_variant::or_none(deserializer).map(Self)
    }
}

impl From<StoredLayout> for DockLayout {
    fn from(stored: StoredLayout) -> Self {
        Self(stored.0.and_then(close_unknown_tabs))
    }
}

fn close_unknown_tabs(mut stored: DockState<StoredTab>) -> Option<DockState<Tab>> {
    let mut closed_any = false;
    // One at a time through `remove_tab`: egui_dock's own tab filters leave `active` out of range and lose nested splits.
    while let Some(path) = first_unknown(&stored) {
        stored.remove_tab(path);
        closed_any = true;
    }
    if closed_any && stored.iter_all_tabs().next().is_none() {
        return None;
    }
    let focused = stored.find_active_focused().and_then(|(_, tab)| tab.0);
    let mut dock = stored.filter_map_tabs(|tab| tab.0);
    // Converting renumbers floating windows, so the focus is found again by its tab.
    let focus = focused
        .and_then(|tab| dock.find_tab(&tab))
        .map_or(NodePath { surface: SurfaceIndex::main(), node: NodeIndex::root() }, |path| path.node_path());
    dock.set_focused_node_and_surface(focus);
    Some(dock)
}

fn first_unknown(stored: &DockState<StoredTab>) -> Option<TabPath> {
    stored.iter_all_tabs().find(|(_, tab)| tab.0.is_none()).map(|(path, _)| path)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use egui_dock::{Node, Split};
    use super::*;

    #[derive(Default)]
    struct Storage(HashMap<String, String>);

    impl eframe::Storage for Storage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }
        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_string(), value);
        }
        fn remove_string(&mut self, key: &str) {
            self.0.remove(key);
        }
        fn flush(&mut self) {}
    }

    /// Goes through eframe's own save and load, with `Hashing` and `Cvss` standing in for tabs that no longer exist.
    fn reload(dock: DockState<Tab>) -> Option<DockState<Tab>> {
        let mut storage = Storage::default();
        eframe::set_value(&mut storage, "dock", &DockLayout(Some(dock)));
        let saved = storage.0["dock"].replace("Hashing", "RemovedA").replace("Cvss", "RemovedB");
        storage.0.insert("dock".to_string(), saved);
        eframe::get_value::<DockLayout>(&storage, "dock").expect("the layout still parses").0
    }

    fn tabs(dock: &DockState<Tab>) -> Vec<Tab> {
        dock.iter_all_tabs().map(|(_, tab)| *tab).collect()
    }

    fn active(dock: &DockState<Tab>, tab: Tab) -> Tab {
        let leaf = dock.leaf(dock.find_tab(&tab).unwrap().node_path()).unwrap();
        leaf.tabs[leaf.active.0]
    }

    #[test]
    fn a_layout_saved_by_0_3_1_keeps_its_other_tabs() {
        let saved = "(Some((surfaces:[Main((nodes:[Leaf((rect:(min:(x:0.0,y:35.0),max:(x:1241.8125,y:659.8125)),viewport:(min:(x:0.0,y:65.0),max:(x:1241.8125,y:659.8125)),tabs:[Traffic,Ssh,DbViewer],active:(2),scroll:0.0,collapsed:false,tab_bar_hidden:false))],focused_node:Some((0)),collapsed:false,collapsed_leaf_count:1))],focused_surface:Some((0)))))";
        let storage = Storage(HashMap::from([("dock".to_string(), saved.to_string())]));
        let mut dock = eframe::get_value::<DockLayout>(&storage, "dock").unwrap().0.unwrap();
        assert_eq!(tabs(&dock), [Tab::Traffic, Tab::Ssh]);
        assert_eq!(dock.find_active_focused().map(|(_, tab)| *tab), Some(Tab::Ssh));
    }

    #[test]
    fn a_layout_of_known_tabs_is_unchanged() {
        let mut dock = DockState::new(vec![Tab::Traffic, Tab::Repeater]);
        dock.main_surface_mut().split_right(NodeIndex::root(), 0.3, vec![Tab::Fuzzer, Tab::Help]);
        dock.add_window(vec![Tab::Totp]);
        let before = eframe_text(&dock);
        assert_eq!(eframe_text(&reload(dock).unwrap()), before);
    }

    fn eframe_text(dock: &DockState<Tab>) -> String {
        let mut storage = Storage::default();
        eframe::set_value(&mut storage, "dock", dock);
        storage.0.remove("dock").unwrap()
    }

    #[test]
    fn a_split_beside_a_closed_panel_survives() {
        let mut dock = DockState::new(vec![Tab::Hashing]);
        let [_, right] = dock.main_surface_mut().split_right(NodeIndex::root(), 0.5, vec![Tab::Traffic, Tab::Cvss, Tab::Repeater]);
        let right = NodePath { surface: SurfaceIndex::main(), node: right };
        dock.leaf_mut(right).unwrap().active = egui_dock::TabIndex(2);
        dock.split(right, Split::Below, 0.5, Node::leaf(Tab::Fuzzer));
        let dock = reload(dock).unwrap();
        let mut open = tabs(&dock);
        open.sort_by_key(|tab| tab.name());
        assert_eq!(open, [Tab::Fuzzer, Tab::Repeater, Tab::Traffic]);
        assert_eq!(active(&dock, Tab::Traffic), Tab::Repeater);
        assert_eq!(dock.iter_leaves().count(), 2);
    }

    #[test]
    fn closed_floating_windows_go_and_the_focused_one_keeps_focus() {
        let mut dock = DockState::new(vec![Tab::Traffic]);
        dock.add_window(vec![Tab::Hashing]);
        dock.add_window(vec![Tab::Cvss, Tab::Repeater]);
        let repeater = dock.find_tab(&Tab::Repeater).unwrap();
        dock.set_active_tab(repeater).unwrap();
        dock.set_focused_node_and_surface(repeater.node_path());
        let mut dock = reload(dock).unwrap();
        assert_eq!(tabs(&dock), [Tab::Traffic, Tab::Repeater]);
        assert!(dock.focused_leaf().is_some());
        crate::ui::dock::open_tab(&mut dock, Tab::Help);
        assert!(dock.find_tab(&Tab::Help).is_some());
    }

    #[test]
    fn nothing_left_means_no_layout_but_a_layout_saved_empty_stays_empty() {
        assert!(reload(DockState::new(vec![Tab::Hashing, Tab::Cvss])).is_none());
        let mut empty = DockState::new(vec![Tab::Traffic]);
        empty.remove_tab(empty.find_tab(&Tab::Traffic).unwrap());
        assert_eq!(tabs(&reload(empty).unwrap()), []);
    }
}
