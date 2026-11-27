mod report;
mod view;

use crate::util::copy::Exchange;
use crate::features::request_editor::run_list::url_path;
use report::Section;

pub use view::{send_menu, show};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub fn name(self) -> &'static str {
        match self {
            Slot::A => "A",
            Slot::B => "B",
        }
    }
}

#[derive(Clone)]
pub struct Entry {
    pub label: String,
    pub exchange: Exchange,
}

impl Entry {
    pub fn new(exchange: Exchange) -> Self {
        let status = if exchange.status_code == 0 { String::new() } else { format!(" · {}", exchange.status_code) };
        Self { label: format!("{} {}{}", exchange.method, url_path(&exchange.url), status), exchange }
    }
}

#[derive(Clone)]
pub enum Cmd {
    Set(Slot, Entry),
    Swap,
    Clear,
}

impl From<Cmd> for crate::app::command::AppCommand {
    fn from(cmd: Cmd) -> Self {
        crate::app::command::AppCommand::Compare(cmd)
    }
}

#[derive(Default)]
pub struct CompareState {
    a: Option<Entry>,
    b: Option<Entry>,
    sections: Vec<Section>,
}

impl CompareState {
    pub fn apply(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Set(Slot::A, entry) => self.a = Some(entry),
            Cmd::Set(Slot::B, entry) => self.b = Some(entry),
            Cmd::Swap => std::mem::swap(&mut self.a, &mut self.b),
            Cmd::Clear => {
                self.a = None;
                self.b = None;
            }
        }
        self.sections = match (&self.a, &self.b) {
            (Some(a), Some(b)) => report::compare(&a.exchange, &b.exchange),
            _ => Vec::new(),
        };
    }
}
