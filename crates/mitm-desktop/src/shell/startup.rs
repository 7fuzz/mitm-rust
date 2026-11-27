use std::sync::Arc;
use std::time::Duration;
use eframe::egui::{self, RichText};
use mitm_core::db::InitError;
use mitm_core::events::{CoreEvent, EventBus, MigrationProgressPayload};
use mitm_core::MitmCore;
use tokio::runtime::Runtime;
use tokio::sync::broadcast::{self, error::TryRecvError};
use crate::app::jobs::Jobs;
use crate::app::startup_state;
use crate::app::state::AppState;

pub struct Loaded {
    pub core: Arc<MitmCore>,
    pub state: AppState,
}

pub struct Starting {
    events: broadcast::Receiver<CoreEvent>,
    result: Jobs<Result<Loaded, InitError>>,
    progress: Option<MigrationProgressPayload>,
}

impl Starting {
    pub fn spawn(rt: &Runtime, ctx: &egui::Context) -> Self {
        let bus = EventBus::default();
        let events = bus.subscribe();
        let result = Jobs::default();
        let reply = result.reply(ctx);
        let handle = rt.handle().clone();
        rt.spawn_blocking(move || {
            let loaded = MitmCore::init_with_events(bus).map(|core| {
                let state = startup_state(&handle, &core);
                Loaded { core: Arc::new(core), state }
            });
            reply.send(loaded)
        });
        Self { events, result, progress: None }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<Result<Loaded, InitError>> {
        loop {
            match self.events.try_recv() {
                Ok(CoreEvent::DbMigrationProgress(progress)) => self.progress = Some(progress),
                Ok(_) | Err(TryRecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
        if let Some(result) = self.result.drain().next() {
            return Some(result);
        }
        ui.ctx().request_repaint_after(Duration::from_millis(50));

        let migration = self.progress.as_ref().filter(|p| !p.is_complete && p.total > 0);
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.4).max(24.0));
                ui.set_max_width(420.0);
                let Some(progress) = migration else {
                    ui.add(egui::Spinner::new().size(28.0));
                    ui.add_space(8.0);
                    ui.label(RichText::new("Starting").weak());
                    return;
                };
                ui.label(RichText::new("Upgrading database").heading());
                ui.add_space(8.0);
                let fraction = progress.step as f32 / progress.total as f32;
                ui.add(egui::ProgressBar::new(fraction).text(format!("{} / {}", progress.step, progress.total)));
                ui.label(RichText::new(&progress.name).monospace().weak().small());
            });
        });
        None
    }
}
