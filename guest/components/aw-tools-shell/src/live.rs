//! A command's output as the user sees it while it runs.
//!
//! The model's result is the merged bytes of both pipes, exactly as they
//! arrive. The user also sees each pipe's output live, as display lines:
//! whole lines as soon as they end, and a partial line once it has gone
//! [`PARTIAL_AFTER`] without a newline, so prompts and `\r` progress bars
//! show. Bytes are decoded lossily, but only at line boundaries or after a
//! whole character, never in the middle of one. A line longer than
//! [`MAX_LINE`] bytes is cut, so one huge line costs no more than that.

use std::future::Future;
use std::time::Duration;

use aw::{Deadline, OutputStream};
use futures::future::{Fuse, FutureExt};
use futures::{Stream, StreamExt, pin_mut, select_biased};

use super::MAX_OUTPUT;

/// How long a partial line waits for its newline before it is shown.
pub const PARTIAL_AFTER: Duration = Duration::from_millis(250);

/// The most bytes of one line the user sees; the rest of it is left out.
pub const MAX_LINE: usize = 4 * 1024;

/// What a running command reports to the user.
#[derive(Debug, Clone, PartialEq)]
pub enum Report {
    /// How long the command may run, sent once, before any output.
    Deadline(Deadline),
    /// Display text from one pipe.
    Output(OutputStream, String),
}

/// Reads both pipes in arrival order and returns the bounded result text
/// the model sees. Along the way it reports the deadline
/// first, then the display text of each pipe.
pub async fn read<S, T>(
    pipes: S,
    time_limit_ms: u64,
    mut report: impl FnMut(Report),
    now: impl Fn() -> Duration,
    sleep: impl Fn(Duration) -> T,
) -> String
where
    S: Stream<Item = (OutputStream, Vec<u8>)> + Unpin,
    T: Future<Output = ()>,
{
    report(Report::Deadline(Deadline::new(time_limit_ms, time_limit_ms)));
    let mut merged = Output::default();
    let mut lines = Display::default();
    let mut pipes = pipes.fuse();
    loop {
        let timer = match lines.due_in(now()) {
            Some(wait) => sleep(wait).fuse(),
            None => Fuse::terminated(),
        };
        pin_mut!(timer);
        select_biased! {
            chunk = pipes.next() => match chunk {
                Some((stream, bytes)) => {
                    merged.push(&bytes);
                    lines.flush_due(now(), &mut report);
                    lines.push(stream, &bytes, now(), &mut report);
                }
                None => break,
            },
            () = timer => lines.flush_due(now(), &mut report),
        }
    }
    lines.finish(&mut report);
    merged.finish()
}

/// Reproduce lossy decoding, trim_end and the old head/tail cut without
/// retaining the entire command output. Even trailing whitespace can be
/// arbitrarily long, and may turn out to be internal on the next read.
#[derive(Default)]
pub(super) struct Output {
    partial: Vec<u8>,
    head: String,
    tail: String,
    whitespace: String,
    bytes: u64,
    trimmed: u64,
}

impl Output {
    pub(super) fn push(&mut self, bytes: &[u8]) {
        let mut buffer = std::mem::take(&mut self.partial);
        buffer.extend_from_slice(bytes);
        let whole = buffer.len() - incomplete_tail(&buffer);
        self.decoded(&String::from_utf8_lossy(&buffer[..whole]));
        self.partial.extend_from_slice(&buffer[whole..]);
    }

    fn decoded(&mut self, text: &str) {
        if self.head.len() < MAX_OUTPUT {
            self.head
                .push_str(&text[..text.ceil_char_boundary(MAX_OUTPUT - self.head.len())]);
        }
        let body = text.trim_end();
        if !body.is_empty() {
            append_tail(&mut self.tail, &self.whitespace);
            self.whitespace.clear();
            append_tail(&mut self.tail, body);
            self.trimmed = self.bytes.saturating_add(body.len() as u64);
        }
        append_tail(&mut self.whitespace, &text[body.len()..]);
        self.bytes = self.bytes.saturating_add(text.len() as u64);
    }

    pub(super) fn finish(mut self) -> String {
        let partial = std::mem::take(&mut self.partial);
        self.decoded(&String::from_utf8_lossy(&partial));
        if self.trimmed <= MAX_OUTPUT as u64 {
            self.head.truncate(self.trimmed as usize);
            return self.head;
        }
        let head = &self.head[..self.head.floor_char_boundary(MAX_OUTPUT / 3)];
        let start = self.tail.len().saturating_sub(MAX_OUTPUT - head.len());
        let tail = &self.tail[self.tail.ceil_char_boundary(start)..];
        let skipped = self.trimmed - (head.len() + tail.len()) as u64;
        format!("{head}\n[… {skipped} bytes left out …]\n{tail}")
    }
}

fn append_tail(buffer: &mut String, text: &str) {
    buffer.push_str(text);
    if buffer.len() > MAX_OUTPUT * 2 {
        buffer.drain(..buffer.ceil_char_boundary(buffer.len() - MAX_OUTPUT));
    }
}

/// Both pipes' display line buffers.
#[derive(Default)]
pub struct Display {
    stdout: Lines,
    stderr: Lines,
}

impl Display {
    /// Takes `bytes` from `stream` at time `now`, reporting what is ready.
    pub fn push(&mut self, stream: OutputStream, bytes: &[u8], now: Duration, report: &mut impl FnMut(Report)) {
        if let Some(text) = self.lines(stream).push(bytes, now) {
            report(Report::Output(stream, text));
        }
    }

    /// How long until a partial line is due, if one is waiting.
    pub fn due_in(&self, now: Duration) -> Option<Duration> {
        [self.stdout.due_in(now), self.stderr.due_in(now)]
            .into_iter()
            .flatten()
            .min()
    }

    /// Reports every partial line that has waited long enough.
    pub fn flush_due(&mut self, now: Duration, report: &mut impl FnMut(Report)) {
        for stream in [OutputStream::Stdout, OutputStream::Stderr] {
            let lines = self.lines(stream);
            if lines.due_in(now) == Some(Duration::ZERO)
                && let Some(text) = lines.partial()
            {
                report(Report::Output(stream, text));
            }
        }
    }

    /// Reports what is left once the pipes have ended.
    pub fn finish(&mut self, report: &mut impl FnMut(Report)) {
        for stream in [OutputStream::Stdout, OutputStream::Stderr] {
            if let Some(text) = self.lines(stream).rest() {
                report(Report::Output(stream, text));
            }
        }
    }

    fn lines(&mut self, stream: OutputStream) -> &mut Lines {
        match stream {
            OutputStream::Stderr => &mut self.stderr,
            _ => &mut self.stdout,
        }
    }
}

/// One pipe's display line buffer.
#[derive(Default)]
struct Lines {
    /// Bytes not yet reported.
    pending: Vec<u8>,
    /// Bytes of the current line taken so far, reported or not.
    line: usize,
    /// Whether the current line was cut: its bytes are dropped up to the
    /// next line ending.
    cut: bool,
    /// When the partial line in `pending` started waiting for a newline.
    waiting_since: Option<Duration>,
}

impl Lines {
    /// Takes `bytes`, and returns the whole lines they complete.
    fn push(&mut self, bytes: &[u8], now: Duration) -> Option<String> {
        let mut ended = false;
        for &byte in bytes {
            match byte {
                b'\n' | b'\r' => {
                    self.pending.push(byte);
                    self.line = 0;
                    self.cut = false;
                    ended |= byte == b'\n';
                }
                _ if self.cut => {}
                // Never cut inside a character: its continuation bytes
                // still belong to it.
                _ if self.line >= MAX_LINE && !(is_continuation(byte) && incomplete_tail(&self.pending) > 0) => {
                    self.cut = true;
                    self.pending.extend_from_slice("…".as_bytes());
                }
                _ => {
                    self.pending.push(byte);
                    self.line += 1;
                }
            }
        }
        // A pipe can send only CR updates without ever yielding to a timer.
        let boundary = self.pending.iter().rposition(|&byte| byte == b'\n').or_else(|| {
            (self.pending.len() > MAX_LINE * 2)
                .then(|| self.pending.iter().rposition(|&byte| byte == b'\r'))
                .flatten()
        });
        let text = match boundary {
            Some(end) => {
                let rest = self.pending.split_off(end + 1);
                let lines = std::mem::replace(&mut self.pending, rest);
                self.waiting_since = None;
                Some(String::from_utf8_lossy(&lines).into_owned())
            }
            None => None,
        };
        if self.pending.is_empty() {
            self.waiting_since = None;
        } else if ended || self.waiting_since.is_none() {
            self.waiting_since = Some(now);
        }
        text
    }

    fn due_in(&self, now: Duration) -> Option<Duration> {
        let since = self.waiting_since?;
        Some(PARTIAL_AFTER.saturating_sub(now.saturating_sub(since)))
    }

    /// The partial line up to its last whole character, if any of it is.
    fn partial(&mut self) -> Option<String> {
        let whole = self.pending.len() - incomplete_tail(&self.pending);
        let rest = self.pending.split_off(whole);
        let text = std::mem::replace(&mut self.pending, rest);
        // What is left is part of a character: it waits for the rest of it.
        self.waiting_since = None;
        (!text.is_empty()).then(|| String::from_utf8_lossy(&text).into_owned())
    }

    /// Everything not yet reported.
    fn rest(&mut self) -> Option<String> {
        self.waiting_since = None;
        let text = std::mem::take(&mut self.pending);
        (!text.is_empty()).then(|| String::from_utf8_lossy(&text).into_owned())
    }
}

fn is_continuation(byte: u8) -> bool {
    byte & 0b1100_0000 == 0b1000_0000
}

/// How many bytes at the end of `bytes` start a UTF-8 character that has
/// not arrived whole.
fn incomplete_tail(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(4) {
        let byte = bytes[bytes.len() - back];
        if is_continuation(byte) {
            continue;
        }
        let needs = match byte {
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 1,
        };
        return if needs > back { back } else { 0 };
    }
    0
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use futures::channel::mpsc;
    use futures::executor::block_on;

    use super::*;

    const OUT: OutputStream = OutputStream::Stdout;
    const ERR: OutputStream = OutputStream::Stderr;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn push(display: &mut Display, stream: OutputStream, bytes: &[u8], now: Duration) -> Vec<Report> {
        let mut reports = Vec::new();
        display.push(stream, bytes, now, &mut |report| reports.push(report));
        reports
    }

    fn flush(display: &mut Display, now: Duration) -> Vec<Report> {
        let mut reports = Vec::new();
        display.flush_due(now, &mut |report| reports.push(report));
        reports
    }

    fn out(stream: OutputStream, text: &str) -> Report {
        Report::Output(stream, text.to_string())
    }

    #[test]
    fn whole_lines_are_sent_at_once_and_a_partial_line_after_250_ms() {
        let mut display = Display::default();
        assert_eq!(
            push(&mut display, OUT, b"one\ntwo\nthr", ms(0)),
            [out(OUT, "one\ntwo\n")]
        );
        assert_eq!(display.due_in(ms(100)), Some(ms(150)));
        assert_eq!(flush(&mut display, ms(249)), []);
        assert_eq!(flush(&mut display, ms(250)), [out(OUT, "thr")]);
        assert_eq!(display.due_in(ms(300)), None);
        assert_eq!(push(&mut display, OUT, b"ee\n", ms(400)), [out(OUT, "ee\n")]);
    }

    #[test]
    fn a_line_that_keeps_growing_without_a_newline_still_shows() {
        // A `\r` progress bar never pauses; it still shows every 250 ms.
        let mut display = Display::default();
        assert_eq!(push(&mut display, OUT, b"10%\r", ms(0)), []);
        assert_eq!(push(&mut display, OUT, b"20%\r", ms(200)), []);
        assert_eq!(flush(&mut display, ms(250)), [out(OUT, "10%\r20%\r")]);
        assert_eq!(push(&mut display, OUT, b"30%\r", ms(300)), []);
        assert_eq!(display.due_in(ms(300)), Some(ms(250)));
    }

    #[test]
    fn each_pipe_has_its_own_line_and_tag() {
        let mut display = Display::default();
        assert_eq!(push(&mut display, OUT, b"out ", ms(0)), []);
        assert_eq!(push(&mut display, ERR, b"err\n", ms(1)), [out(ERR, "err\n")]);
        assert_eq!(push(&mut display, OUT, b"line\n", ms(2)), [out(OUT, "out line\n")]);
    }

    #[test]
    fn a_character_split_across_chunks_decodes_whole() {
        let mut display = Display::default();
        let text = "héllo ✓\n".as_bytes();
        // Split inside `é` and inside `✓`.
        assert_eq!(push(&mut display, OUT, &text[..2], ms(0)), []);
        assert_eq!(flush(&mut display, ms(250)), [out(OUT, "h")]);
        assert_eq!(push(&mut display, OUT, &text[2..8], ms(260)), []);
        assert_eq!(flush(&mut display, ms(510)), [out(OUT, "éllo ")]);
        assert_eq!(push(&mut display, OUT, &text[8..], ms(520)), [out(OUT, "✓\n")]);
    }

    #[test]
    fn invalid_utf8_is_replaced_at_a_line_boundary() {
        let mut display = Display::default();
        assert_eq!(
            push(&mut display, ERR, b"bad \xff\xfe\n", ms(0)),
            [out(ERR, "bad \u{fffd}\u{fffd}\n")]
        );
        // A partial line that is only the start of a character waits.
        assert_eq!(push(&mut display, OUT, b"\xe2\x9c", ms(0)), []);
        assert_eq!(flush(&mut display, ms(250)), []);
        let mut rest = Vec::new();
        display.finish(&mut |report| rest.push(report));
        assert_eq!(rest, [out(OUT, "\u{fffd}")]);
    }

    #[test]
    fn a_long_line_is_cut_at_4_kib() {
        let mut display = Display::default();
        let long = "a".repeat(MAX_LINE * 3);
        assert_eq!(push(&mut display, OUT, long.as_bytes(), ms(0)), []);
        assert_eq!(
            push(&mut display, OUT, b"bbb\nnext\n", ms(1)),
            [out(OUT, &format!("{}…\nnext\n", "a".repeat(MAX_LINE)))]
        );
    }

    #[test]
    fn a_cut_never_splits_a_character() {
        let mut display = Display::default();
        let line = format!("{}é{}\n", "a".repeat(MAX_LINE - 1), "z".repeat(10));
        let reports = push(&mut display, OUT, line.as_bytes(), ms(0));
        assert_eq!(reports, [out(OUT, &format!("{}é…\n", "a".repeat(MAX_LINE - 1)))]);
    }

    #[test]
    fn malformed_continuations_and_carriage_returns_do_not_grow_the_line_buffer() {
        let mut lines = Lines::default();
        lines.push(&vec![0x80; MAX_LINE * 10], ms(0));
        assert_eq!(lines.pending.len(), MAX_LINE + "…".len());
        let text = lines.push(b"\nnext\n", ms(0)).unwrap();
        assert!(text.ends_with("…\nnext\n"));
        for _ in 0..100 {
            lines.push(&vec![b'\r'; MAX_LINE], ms(0));
            assert!(lines.pending.len() <= MAX_LINE * 2);
        }
    }

    #[test]
    fn bounded_output_matches_whole_buffer_decoding_and_trimming() {
        let mut bytes = "€".repeat(MAX_OUTPUT).into_bytes();
        bytes.extend_from_slice(&[0xff, 0xf0, 0x9f, 0x98, 0x80]);
        bytes.extend_from_slice(" \t　".repeat(MAX_OUTPUT).as_bytes());
        for suffix in [&b""[..], b"end", b"\xe2\x9c"] {
            bytes.extend_from_slice(suffix);
            for size in [1, 13, 8192] {
                let mut output = Output::default();
                for chunk in bytes.chunks(size) {
                    output.push(chunk);
                    assert!(output.head.len() <= MAX_OUTPUT + 3);
                    assert!(output.tail.len() <= 2 * MAX_OUTPUT);
                    assert!(output.whitespace.len() <= 2 * MAX_OUTPUT);
                    assert!(output.partial.len() <= 3);
                }
                assert_eq!(output.finish(), crate::truncate(&String::from_utf8_lossy(&bytes)));
            }
        }
    }

    #[test]
    fn any_bytes_in_any_chunks_never_panic() {
        let mut display = Display::default();
        let mut seed = 7u32;
        for step in 0..2_000u64 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let len = (seed >> 16) as usize % 64;
            let bytes: Vec<u8> = (0..len).map(|i| (seed >> (i % 24)) as u8).collect();
            let stream = if seed & 1 == 0 { OUT } else { ERR };
            push(&mut display, stream, &bytes, ms(step * 37));
            flush(&mut display, ms(step * 37 + 1));
        }
        display.finish(&mut |_| {});
    }

    #[test]
    fn the_first_report_is_the_deadline_and_output_follows() {
        let (sender, receiver) = mpsc::unbounded();
        sender.unbounded_send((OUT, b"hi\n".to_vec())).unwrap();
        sender.unbounded_send((ERR, b"oops".to_vec())).unwrap();
        sender.unbounded_send((OUT, b"there\n".to_vec())).unwrap();
        drop(sender);
        let mut reports = Vec::new();
        let merged = block_on(read(
            receiver,
            120_000,
            |report| reports.push(report),
            || Duration::ZERO,
            |_| async {},
        ));
        assert_eq!(merged, "hi\noopsthere");
        assert_eq!(
            reports,
            [
                Report::Deadline(Deadline::new(120_000, 120_000)),
                out(OUT, "hi\n"),
                out(OUT, "there\n"),
                out(ERR, "oops"),
            ]
        );
    }

    #[test]
    fn a_quiet_partial_line_is_sent_while_the_pipes_stay_open() {
        let (sender, receiver) = mpsc::unbounded();
        let clock = Cell::new(Duration::ZERO);
        let reports = std::cell::RefCell::new(Vec::new());
        sender.unbounded_send((OUT, b"Password: ".to_vec())).unwrap();
        let reading = read(
            receiver,
            1_000,
            |report| {
                // Once the prompt shows, the user answers and the pipe ends.
                if report == out(OUT, "Password: ") {
                    let _ = sender.unbounded_send((OUT, b"\n".to_vec()));
                    sender.close_channel();
                }
                reports.borrow_mut().push(report);
            },
            || clock.get(),
            |wait| {
                clock.set(clock.get() + wait);
                async {}
            },
        );
        let merged = block_on(reading);
        assert_eq!(merged, "Password:");
        let reports = reports.into_inner();
        assert_eq!(
            reports,
            [
                Report::Deadline(Deadline::new(1_000, 1_000)),
                out(OUT, "Password: "),
                out(OUT, "\n"),
            ]
        );
    }
}
