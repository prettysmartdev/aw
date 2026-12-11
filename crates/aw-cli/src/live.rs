//! The live block on stderr: a row per piece of work in progress, with a
//! spinner or a download bar, redrawn in place until the work is done.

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
    /// Replaces the last drawing with the current rows, each cut to the
    /// terminal's width so none wraps.
    fn draw(&mut self) {
        let columns = crossterm::terminal::size().map_or(80, |(columns, _)| usize::from(columns));
        let subject_width = self
            .rows
            .iter()
            .filter_map(|row| row.subject.as_deref())
            .map(|subject| subject.chars().count())
            .max()
            .unwrap_or(0);
        let mut out = String::new();
        for _ in 0..self.drawn {
            out.push_str("\x1b[1A\x1b[2K");
        }
        for row in &self.rows {
            out.push_str(
                &self
                    .painter
                    .row(row, subject_width, self.tick, columns.saturating_sub(1)),
            );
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

    /// Shows `status` in the row about its subject, adding the row when
    /// there is none. A new row is drawn at once; changes to a row are drawn
    /// at the next tick, however often they come.
    pub(crate) fn set(&self, status: Status) {
        let mut block = self.block.lock().unwrap_or_else(PoisonError::into_inner);
        match block.rows.iter_mut().find(|row| row.subject == status.subject) {
            Some(row) => *row = status,
            None => {
                block.rows.push(status);
                block.draw();
            }
        }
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
