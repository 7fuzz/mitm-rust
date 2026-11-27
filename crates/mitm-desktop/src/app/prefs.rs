use eframe::Storage;
use egui_dock::DockState;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use crate::ui::dock::{self, Tab};
use crate::features::collections::CollectionsPrefs;
use crate::features::credentials::CredentialsPrefs;
use crate::features::utilities::cvss::CvssPrefs;
use crate::features::utilities::encoding::EncodingPrefs;
use crate::features::fuzzer::{FuzzerConfig, FuzzerPrefs};
use crate::features::utilities::hashing::HashingPrefs;
use crate::features::utilities::hmac_tool::HmacToolPrefs;
use crate::features::utilities::json_diff::JsonDiffPrefs;
use crate::features::utilities::json_tools::JsonToolsPrefs;
use crate::features::utilities::markdown::MarkdownPrefs;
use crate::features::inspector::InspectorPrefs;
use crate::features::intercept::InterceptPrefs;
use crate::features::repeater::RepeaterPrefs;
use crate::features::rewrite::RewritePrefs;
use crate::features::settings::SettingsPrefs;
use crate::features::ssh::SshPrefs;
use crate::features::traffic::TrafficPrefs;
use crate::features::webhooks::WebhooksPrefs;
use crate::features::websockets::WebSocketsPrefs;
use crate::app::state::AppState;

// Separate keys, so a section that stops parsing resets alone instead of wiping the rest.
trait Section: Serialize + DeserializeOwned + Default {
    const KEY: &'static str;
}

#[derive(Serialize, Deserialize, Default)]
struct DockLayout(Option<DockState<Tab>>);

impl Section for DockLayout {
    const KEY: &'static str = "dock";
}

impl Section for InspectorPrefs {
    const KEY: &'static str = "inspector";
}

impl Section for RepeaterPrefs {
    const KEY: &'static str = "repeater";
}

impl Section for SettingsPrefs {
    const KEY: &'static str = "settings";
}

impl Section for InterceptPrefs {
    const KEY: &'static str = "intercept";
}

impl Section for RewritePrefs {
    const KEY: &'static str = "rewrite";
}

impl Section for TrafficPrefs {
    const KEY: &'static str = "traffic";
}

impl Section for CollectionsPrefs {
    const KEY: &'static str = "collections";
}

impl Section for FuzzerPrefs {
    const KEY: &'static str = "fuzzer";
}

impl Section for FuzzerConfig {
    const KEY: &'static str = "fuzzer_config";
}

impl Section for WebSocketsPrefs {
    const KEY: &'static str = "websockets";
}

impl Section for WebhooksPrefs {
    const KEY: &'static str = "webhooks";
}

impl Section for EncodingPrefs {
    const KEY: &'static str = "encoding";
}

impl Section for HashingPrefs {
    const KEY: &'static str = "hashing";
}

impl Section for HmacToolPrefs {
    const KEY: &'static str = "hmac_tool";
}

impl Section for CvssPrefs {
    const KEY: &'static str = "cvss";
}

impl Section for JsonDiffPrefs {
    const KEY: &'static str = "json_diff";
}

impl Section for CredentialsPrefs {
    const KEY: &'static str = "credentials";
}

impl Section for JsonToolsPrefs {
    const KEY: &'static str = "json_tools";
}

impl Section for SshPrefs {
    const KEY: &'static str = "ssh_terminal";
}

impl Section for MarkdownPrefs {
    const KEY: &'static str = "markdown";
}

fn load<T: Section>(storage: Option<&dyn Storage>) -> T {
    storage.and_then(|s| eframe::get_value(s, T::KEY)).unwrap_or_default()
}

fn save<T: Section>(storage: &mut dyn Storage, value: &T) {
    eframe::set_value(storage, T::KEY, value);
}

pub fn restore(storage: Option<&dyn Storage>, state: &mut AppState) -> DockState<Tab> {
    state.inspector.prefs = load(storage);
    state.repeater.prefs = load(storage);
    state.collections.prefs = load(storage);
    state.fuzzer.prefs = load(storage);
    state.fuzzer.restore(load(storage));
    state.websockets.prefs = load(storage);
    state.webhooks.prefs = load(storage);
    state.cvss.prefs = load(storage);
    state.encoding.prefs = load(storage);
    state.hashing.prefs = load(storage);
    state.hmac_tool.prefs = load(storage);
    state.json_diff.prefs = load(storage);
    state.json_tools.prefs = load(storage);
    state.markdown.prefs = load(storage);
    state.settings = load(storage);
    state.traffic.prefs = load(storage);
    state.intercept.prefs = load(storage);
    state.rewrite.prefs = load(storage);
    state.credentials.prefs = load(storage);
    state.ssh.prefs = load(storage);
    load::<DockLayout>(storage).0.unwrap_or_else(dock::initial_layout)
}

pub fn carry_over(from: &mut AppState, to: &mut AppState) {
    to.inspector.prefs = std::mem::take(&mut from.inspector.prefs);
    to.repeater.prefs = std::mem::take(&mut from.repeater.prefs);
    to.collections.prefs = std::mem::take(&mut from.collections.prefs);
    to.fuzzer.prefs = std::mem::take(&mut from.fuzzer.prefs);
    to.websockets.prefs = std::mem::take(&mut from.websockets.prefs);
    to.webhooks.prefs = std::mem::take(&mut from.webhooks.prefs);
    to.cvss.prefs = std::mem::take(&mut from.cvss.prefs);
    to.encoding.prefs = std::mem::take(&mut from.encoding.prefs);
    to.hashing.prefs = std::mem::take(&mut from.hashing.prefs);
    to.hmac_tool.prefs = std::mem::take(&mut from.hmac_tool.prefs);
    to.json_diff.prefs = std::mem::take(&mut from.json_diff.prefs);
    to.json_tools.prefs = std::mem::take(&mut from.json_tools.prefs);
    to.markdown.prefs = std::mem::take(&mut from.markdown.prefs);
    to.settings = std::mem::take(&mut from.settings);
    to.traffic.prefs = std::mem::take(&mut from.traffic.prefs);
    to.intercept.prefs = std::mem::take(&mut from.intercept.prefs);
    to.rewrite.prefs = std::mem::take(&mut from.rewrite.prefs);
    to.credentials.prefs = std::mem::take(&mut from.credentials.prefs);
    to.ssh.prefs = std::mem::take(&mut from.ssh.prefs);
}

pub fn persist(storage: &mut dyn Storage, dock: &DockState<Tab>, state: &AppState) {
    save(storage, &DockLayout(Some(dock.clone())));
    save(storage, &state.inspector.prefs);
    save(storage, &state.repeater.prefs);
    save(storage, &state.collections.prefs);
    save(storage, &state.fuzzer.prefs);
    save(storage, &state.fuzzer.snapshot());
    save(storage, &state.websockets.prefs);
    save(storage, &state.webhooks.prefs);
    save(storage, &state.cvss.prefs);
    save(storage, &state.encoding.prefs);
    save(storage, &state.hashing.prefs);
    save(storage, &state.hmac_tool.prefs);
    save(storage, &state.json_diff.prefs);
    save(storage, &state.json_tools.prefs);
    save(storage, &state.markdown.prefs);
    save(storage, &state.settings);
    save(storage, &state.traffic.prefs);
    save(storage, &state.intercept.prefs);
    save(storage, &state.rewrite.prefs);
    save(storage, &state.credentials.prefs);
    save(storage, &state.ssh.prefs);
}
