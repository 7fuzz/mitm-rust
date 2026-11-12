use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use eframe::egui::{self, RichText};

#[derive(Default)]
pub struct ClearProgress {
    done: AtomicU64,
    total: AtomicU64,
}

impl ClearProgress {
    pub fn set(&self, done: u64, total: u64) {
        self.done.store(done, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    fn fraction(&self) -> (u64, u64, f32) {
        let done = self.done.load(Ordering::Relaxed);
        let total = self.total.load(Ordering::Relaxed);
        let fraction = if total == 0 { 0.0 } else { done as f32 / total as f32 };
        (done, total, fraction)
    }
}

pub fn show(ctx: &egui::Context, progress: &Option<Arc<ClearProgress>>) {
    let Some(progress) = progress else { return };
    let (done, total, fraction) = progress.fraction();
    egui::Modal::new(egui::Id::new("clear_traffic_progress")).show(ctx, |ui| {
        ui.set_width(360.0);
        ui.heading("Clearing traffic");
        ui.add_space(6.0);
        ui.add(egui::ProgressBar::new(fraction).show_percentage());
        ui.add_space(4.0);
        let text = if total > 0 && done >= total { "Freeing space…".to_string() } else { format!("{done} of {total} requests") };
        ui.label(RichText::new(text).weak().monospace());
    });
}
