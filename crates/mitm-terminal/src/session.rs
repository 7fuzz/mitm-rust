use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::Processor;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

const INITIAL_SIZE: (usize, usize) = (100, 30);

#[derive(Clone)]
pub struct Listener {
    writer: SharedWriter,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(text) = event {
            let _ = self.writer.lock().unwrap().write_all(text.as_bytes());
        }
    }
}

struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

fn pty_size(cols: usize, rows: usize) -> PtySize {
    PtySize { rows: rows as u16, cols: cols as u16, pixel_width: 0, pixel_height: 0 }
}

pub struct Session {
    pub title: String,
    pub term: Arc<Mutex<Term<Listener>>>,
    pub size: (usize, usize),
    pub wants_focus: bool,
    exited: Arc<AtomicBool>,
    writer: SharedWriter,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
}

impl Session {
    pub fn spawn(
        title: String,
        program: &str,
        args: &[String],
        env: &[(String, String)],
        scrollback: usize,
        ctx: egui::Context,
    ) -> Result<Self, String> {
        let (cols, rows) = INITIAL_SIZE;
        let pair = native_pty_system().openpty(pty_size(cols, rows)).map_err(|e| e.to_string())?;

        let mut command = CommandBuilder::new(program);
        command.args(args);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        for (key, value) in env {
            command.env(key, value);
        }
        let child = pair.slave.spawn_command(command).map_err(|e| e.to_string())?;
        drop(pair.slave);

        let writer: SharedWriter = Arc::new(Mutex::new(pair.master.take_writer().map_err(|e| e.to_string())?));
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;

        let config = Config { scrolling_history: scrollback, ..Config::default() };
        let term = Arc::new(Mutex::new(Term::new(config, &Size { cols, rows }, Listener { writer: writer.clone() })));
        let exited = Arc::new(AtomicBool::new(false));

        let (thread_term, thread_exited) = (term.clone(), exited.clone());
        std::thread::spawn(move || {
            let mut processor: Processor = Processor::new();
            let mut buf = [0u8; 65536];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                processor.advance(&mut *thread_term.lock().unwrap(), &buf[..n]);
                ctx.request_repaint();
            }
            thread_exited.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        });

        Ok(Self { title, term, size: (cols, rows), wants_focus: true, exited, writer, master: pair.master, child })
    }

    pub fn write(&self, bytes: &[u8]) {
        let _ = self.writer.lock().unwrap().write_all(bytes);
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        if (cols, rows) == self.size || cols < 2 || rows < 1 {
            return;
        }
        self.size = (cols, rows);
        let _ = self.master.resize(pty_size(cols, rows));
        self.term.lock().unwrap().resize(Size { cols, rows });
    }

    pub fn is_exited(&self) -> bool {
        self.exited.load(Ordering::Relaxed)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::index::{Column, Line, Point};
    use std::time::{Duration, Instant};

    fn wait_until(mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    fn screen_text(session: &Session) -> String {
        let term = session.term.lock().unwrap();
        (0..3)
            .flat_map(|line| (0..12).map(move |col| (line, col)))
            .map(|(line, col)| term.grid()[Point::new(Line(line), Column(col))].c)
            .collect()
    }

    #[test]
    fn output_reaches_the_grid_and_exit_is_flagged() {
        let args = ["-c".to_string(), "printf hello".to_string()];
        let session = Session::spawn("t".into(), "sh", &args, &[], 100, egui::Context::default()).unwrap();
        assert!(wait_until(|| session.is_exited()));
        assert!(screen_text(&session).starts_with("hello"));
    }

    #[test]
    fn input_round_trips_through_the_pty() {
        let args = ["-c".to_string(), "read x; printf got-$x".to_string()];
        let session = Session::spawn("t".into(), "sh", &args, &[], 100, egui::Context::default()).unwrap();
        session.write(b"abc\n");
        assert!(wait_until(|| session.is_exited()));
        assert!(screen_text(&session).contains("got-abc"));
    }

    #[test]
    fn extra_env_reaches_the_child() {
        let args = ["-c".to_string(), "printf $MITM_T-$TERM".to_string()];
        let env = [("MITM_T".to_string(), "ok".to_string())];
        let session = Session::spawn("t".into(), "sh", &args, &env, 100, egui::Context::default()).unwrap();
        assert!(wait_until(|| session.is_exited()));
        assert!(screen_text(&session).starts_with("ok-xterm-256"));
    }

    #[test]
    fn resize_updates_size_and_ignores_degenerate_values() {
        let args = ["-c".to_string(), "sleep 5".to_string()];
        let mut session = Session::spawn("t".into(), "sh", &args, &[], 100, egui::Context::default()).unwrap();
        session.resize(80, 24);
        assert_eq!(session.size, (80, 24));
        session.resize(1, 24);
        assert_eq!(session.size, (80, 24));
    }
}
