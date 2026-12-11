//! The live block on stderr: a spinner row per piece of work in progress,
//! redrawn in place until the work is done.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use aw_command::Status;

use crate::render::Painter;

/// How often the spinners move.
const TICK: Duration = Duration::from_millis(100);

/// The rows being drawn, and how many lines the last drawing took.
struct Block {
    rows: Vec<Status>,
    drawn: usize,
    tick: usize,
    painter: Painter,
}

impl Block {
    /// Replaces the last drawing with the current rows.
    fn draw(&mut self) {
        let mut out = String::new();
        for _ in 0..self.drawn {
            out.push_str("\x1b[1A\x1b[2K");
        }
        for row in &self.rows {
            out.push_str(&self.painter.working(row, self.tick));
        }
        self.drawn = self.rows.len();
        self.tick += 1;
        let mut stderr = io::stderr().lock();
        let _ = stderr.write_all(out.as_bytes()).and_then(|()| stderr.flush());
    }
}

/// A live block, redrawn by its own thread.
pub(crate) struct Live {
    block: Arc<Mutex<Block>>,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Live {
    /// Starts an empty block.
    pub(crate) fn start(painter: Painter) -> Self {
        let block = Arc::new(Mutex::new(Block {
            rows: Vec::new(),
            drawn: 0,
            tick: 0,
            painter,
        }));
        let running = Arc::new(AtomicBool::new(true));
        let thread = {
            let block = Arc::clone(&block);
            let running = Arc::clone(&running);
            std::thread::Builder::new()
                .name("aw-progress".to_string())
                .spawn(move || {
                    while running.load(Ordering::Relaxed) {
                        std::thread::sleep(TICK);
                        if running.load(Ordering::Relaxed) {
                            block.lock().unwrap_or_else(PoisonError::into_inner).draw();
                        }
                    }
                })
                .ok()
        };
        Self { block, running, thread }
    }

    /// Adds a row for `status`.
    pub(crate) fn add(&self, status: Status) {
        let mut block = self.block.lock().unwrap_or_else(PoisonError::into_inner);
        block.rows.push(status);
        block.draw();
    }

    /// Removes the row about `subject`.
    pub(crate) fn remove(&self, subject: Option<&str>) {
        let mut block = self.block.lock().unwrap_or_else(PoisonError::into_inner);
        block.rows.retain(|row| row.subject.as_deref() != subject);
        block.draw();
    }

    /// Stops redrawing and erases the block.
    pub(crate) fn finish(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let mut block = self.block.lock().unwrap_or_else(PoisonError::into_inner);
        block.rows.clear();
        block.draw();
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.stop();
        }
    }
}
