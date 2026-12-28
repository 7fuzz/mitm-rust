mod commands;
mod storage;
mod view;

use std::collections::{BTreeMap, BTreeSet};
use serde::{Deserialize, Serialize};
use mitm_core::proxy::listener::{ListenerConfig, ListenerStatus, ProxyMode};

pub use commands::{handle, poll, Cmd, Settings};
pub use view::show;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SettingsSection {
    #[default]
    Proxy,
    Certificate,
    Appearance,
    Shortcuts,
    Data,
    Storage,
    Credentials,
    Database,
}

impl SettingsSection {
    pub const ALL: [SettingsSection; 8] = [
        SettingsSection::Proxy,
        SettingsSection::Certificate,
        SettingsSection::Appearance,
        SettingsSection::Shortcuts,
        SettingsSection::Data,
        SettingsSection::Storage,
        SettingsSection::Credentials,
        SettingsSection::Database,
    ];

    pub fn name(self) -> &'static str {
        match self {
            SettingsSection::Proxy => "Proxy",
            SettingsSection::Certificate => "Certificate",
            SettingsSection::Appearance => "Appearance",
            SettingsSection::Shortcuts => "Shortcuts",
            SettingsSection::Data => "Data",
            SettingsSection::Storage => "Storage",
            SettingsSection::Credentials => "Credentials",
            SettingsSection::Database => "Database",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsPrefs {
    #[serde(deserialize_with = "crate::util::known_variant::or_default")]
    pub section: SettingsSection,
    pub list_fraction: f32,
}

impl Default for SettingsPrefs {
    fn default() -> Self {
        Self { section: SettingsSection::Proxy, list_fraction: 0.18 }
    }
}

#[derive(Default)]
pub struct CertificateState {
    pub info: Option<mitm_core::CaInfo>,
    pub status: Option<(String, crate::ui::theme::Tone)>,
    pub regenerating: bool,
    pub rotation_days: u32,
    pub sync_warning: Option<String>,
    /// Comma-separated domains being typed; `None` shows what the CA currently allows.
    pub scope_draft: Option<String>,
    exports: crate::app::jobs::Jobs<commands::CaExport>,
}

impl CertificateState {
    pub fn set_info(&mut self, info: Option<mitm_core::CaInfo>) {
        self.sync_warning = info.as_ref().and_then(|info| mitm_core::ca::sync_warning(std::path::Path::new(&info.ca_dir)));
        self.info = info;
    }
}

#[derive(Default)]
pub struct DataSectionState {
    pub counts: Option<mitm_core::db::DataCategoryCounts>,
    pub status: Option<(String, crate::ui::theme::Tone)>,
    pub factory_reset_open: bool,
    pub factory_reset_input: String,
    pub resetting: bool,
    pub storage: storage::StorageState,
}

pub struct ProxyState {
    pub mode: ProxyMode,
    pub running: bool,
    pub error: Option<String>,
    pub listener_errors: BTreeMap<u32, String>,
    pub running_listeners: BTreeSet<u32>,
    pub listeners: Vec<ListenerConfig>,
    pub host_ips: Vec<mitm_core::proxy::host_ips::HostIp>,
    pub active_summary: String,
    pub ignore_upstream_cert_errors: bool,
    /// Proxy jobs still running; their controls stay disabled until they report back.
    pub pending: u32,
    jobs: crate::app::jobs::Jobs<commands::ProxyJob>,
}

impl Default for ProxyState {
    fn default() -> Self {
        Self {
            mode: ProxyMode::On,
            running: false,
            error: None,
            listener_errors: BTreeMap::new(),
            running_listeners: BTreeSet::new(),
            listeners: Vec::new(),
            host_ips: Vec::new(),
            active_summary: String::new(),
            ignore_upstream_cert_errors: false,
            pending: 0,
            jobs: Default::default(),
        }
    }
}

impl ProxyState {
    pub fn busy(&self) -> bool {
        self.pending > 0
    }

    pub fn apply_statuses(&mut self, statuses: &[ListenerStatus]) {
        self.listeners = statuses.iter().map(|s| s.config.clone()).collect();
        self.running_listeners = statuses.iter().filter(|s| s.running).map(|s| s.config.id).collect();
        self.listener_errors = statuses.iter().filter_map(|s| Some((s.config.id, s.error.clone()?))).collect();
        if self.running {
            let running: Vec<_> = statuses.iter().filter(|s| s.running).map(|s| format!("{} ({})", s.config.label, s.config.address)).collect();
            self.active_summary = running.join("  |  ");
        }
    }

    pub fn reload_host_ips(&mut self) {
        self.host_ips = mitm_core::proxy::host_ips::list().unwrap_or_default();
    }
    pub fn problems(&self) -> Vec<String> {
        let listener_problems = self.listener_errors.iter().map(|(id, error)| {
            let label = self.listeners.iter().find(|l| l.id == *id).map_or("", |l| l.label.as_str());
            format!("#{} {}: {}", id, label, error)
        });
        self.error.iter().cloned().chain(listener_problems).collect()
    }

    pub fn set_started(&mut self, result: Result<Vec<String>, String>) {
        match result {
            Ok(started) => {
                self.running = true;
                self.active_summary = started.join("  |  ");
                self.error = None;
            }
            Err(e) => {
                self.running = false;
                self.error = Some(e);
            }
        }
    }
}

pub struct ListenerForm {
    pub label: String,
    pub host: String,
    pub port: String,
}

impl Default for ListenerForm {
    fn default() -> Self {
        Self {
            label: String::new(),
            host: String::new(),
            port: "8082".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_section_that_is_gone_resets_alone() {
        let load = |text: &str| eframe::get_value::<SettingsPrefs>(&crate::util::test_storage::with("settings", text), "settings").unwrap();
        let prefs = load("(section:Ssh,list_fraction:0.3)");
        assert_eq!((prefs.section, prefs.list_fraction), (SettingsSection::Proxy, 0.3));
        assert_eq!(load("(section:Database,list_fraction:0.3)").section, SettingsSection::Database);
    }
}
