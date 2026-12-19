//! How a tool call is shown to the user: in a gate's question, in the line an
//! output hook draws while the call runs, and wherever else a hook names a
//! call. One formatter, so the user reads the same text in each place.
//!
//! The model writes a call's name and arguments, so nothing here trusts
//! them. Every string this module returns is safe to write to a terminal:
//! control characters, escape sequences and invisible or direction-changing
//! characters are shown as escapes (`\n`, `\e`, `\x07`, `\u{202e}`), never
//! sent, so an argument cannot move the cursor, restyle the screen or draw a
//! prompt of its own. Text of the model's that spans lines comes back with
//! `| ` before each of its lines, which no other line starts with.
//!
//! Only the call is shown: its name and the arguments the model gave, or a
//! gate rewrote. A tool's config, the secrets the host resolves into it and
//! whatever the tool adds when it runs are never part of a call, so they
//! cannot appear.
//!
//! ```
//! use aw::display::{CallView, Limits};
//!
//! let call = aw::ToolCall::new("1", "gh", r#"{"args":["issue","list","--label","needs triage"]}"#);
//! let view = CallView::new(&call);
//! assert_eq!(view.headline(&Limits::LINE), "gh issue list --label 'needs triage'");
//!
//! let call = aw::ToolCall::new("2", "write_file", r#"{"path":"a.txt","content":"one\ntwo"}"#);
//! let view = CallView::new(&call);
//! assert_eq!(view.lines(&Limits::PROMPT), [r#"path = "a.txt""#, r#"content = "one\ntwo""#]);
//! ```

use serde_json::Value;

use crate::ToolCall;

/// How much of a call to show. Take one of the constants, and change a
/// field of a copy when a hook needs another size.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Limits {
    /// The most characters of one argument's name or value.
    pub value: usize,
    /// The most characters of a command line, or of one line of a command
    /// that spans lines.
    pub command: usize,
    /// The most lines of a shell command that spans lines; with `0`, such a
    /// command is shown as a quoted value on one line.
    pub command_lines: usize,
    /// The most lines of an argument's text that spans lines; with `0`, such
    /// text is shown as a quoted value on one line.
    pub value_lines: usize,
    /// How deep nested lists and objects are shown.
    pub depth: usize,
    /// The most arguments, and the most items of one list or object.
    pub items: usize,
    /// Marks a cut with `...` rather than `…`, for a terminal without
    /// Unicode.
    pub ascii: bool,
}

impl Limits {
    /// For one line, such as the line of a running tool call.
    pub const LINE: Limits = Limits {
        value: 80,
        command: 240,
        command_lines: 0,
        value_lines: 0,
        depth: 2,
        items: 8,
        ascii: false,
    };

    /// For a gate's question: enough to judge the call, without flooding
    /// the terminal.
    pub const PROMPT: Limits = Limits {
        value: 400,
        command: 2000,
        command_lines: 16,
        value_lines: 0,
        depth: 4,
        items: 32,
        ascii: false,
    };

    /// Everything, cut nowhere: what the user asks for with an expand key.
    pub const FULL: Limits = Limits {
        value: usize::MAX,
        command: usize::MAX,
        command_lines: usize::MAX,
        value_lines: usize::MAX,
        depth: usize::MAX,
        items: usize::MAX,
        ascii: false,
    };

    /// The limits, marking cuts with `...` when `unicode` is false.
    pub fn unicode(mut self, unicode: bool) -> Self {
        self.ascii = !unicode;
        self
    }

    fn ellipsis(&self) -> &'static str {
        if self.ascii { "..." } else { "…" }
    }
}

/// What kind of call it is, which decides how its arguments read best.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Kind {
    /// No arguments.
    Bare,
    /// Its only argument is `args`, a list of strings: a tool that runs one
    /// program with them, such as `aw-tools-shell` with `program`. Shown as
    /// a command line, each argument quoted as a shell would need it.
    Program,
    /// Its only argument is `command`, a string: a tool that runs a shell
    /// command line. Shown as the command.
    Shell,
    /// Anything else: shown as `name = value` pairs.
    Arguments,
}

/// A tool call, ready to show.
#[derive(Debug, Clone, PartialEq)]
pub struct CallView {
    name: String,
    shape: Shape,
}

#[derive(Debug, Clone, PartialEq)]
enum Shape {
    Bare,
    Program(Vec<String>),
    Shell(String),
    Arguments(Vec<(String, Value)>),
}

/// Text, and whether any of it was left out.
struct Shown<T> {
    text: T,
    cut: bool,
}

impl CallView {
    /// Reads `call`. Arguments that are not a JSON object, which a model
    /// can send, are shown whole as one argument named `arguments`.
    pub fn new(call: &ToolCall) -> Self {
        Self {
            name: tool_name(&call.name),
            shape: shape(&call.arguments),
        }
    }

    /// The tool's name as the user knows it, escaped: `server/tool` for an
    /// MCP tool named `server__tool`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// What kind of call it is.
    pub fn kind(&self) -> Kind {
        match self.shape {
            Shape::Bare => Kind::Bare,
            Shape::Program(_) => Kind::Program,
            Shape::Shell(_) => Kind::Shell,
            Shape::Arguments(_) => Kind::Arguments,
        }
    }

    /// The arguments on one line, without the name; empty when there are
    /// none. A program's arguments as a command line (`issue list --label
    /// 'needs triage'`), a shell command as it is (`cargo test`), anything
    /// else as pairs (`path = "a.txt", content = "…" (4.2 KB, truncated)`).
    /// A shell command with a line break or another character that needs
    /// an escape is shown as the pair `command = "…"`, so its line breaks
    /// read as `\n` and cannot be taken for the text `\n`.
    pub fn summary(&self, limits: &Limits) -> String {
        self.shown_summary(limits).text
    }

    /// The name and the arguments on one line: `gh issue list`, `shell
    /// cargo test`, `read_file path = "src/main.rs"`, or the name alone.
    pub fn headline(&self, limits: &Limits) -> String {
        let summary = self.summary(limits);
        if summary.is_empty() {
            self.name.clone()
        } else {
            format!("{} {summary}", self.name)
        }
    }

    /// The arguments as lines to show under a question, such as `Allow
    /// gh?`; none when there are no arguments. A program's whole command
    /// line, name first; a shell command, with `| ` before each of its
    /// lines when it has several; anything else as one `name = value` line
    /// per argument. With [`Limits::value_lines`], text that spans lines
    /// follows its `name = 4.2 KB, 120 lines:` line as `| ` lines.
    ///
    /// Draw each line after the same indent, so a `| ` line cannot pass for
    /// one of the caller's own.
    pub fn lines(&self, limits: &Limits) -> Vec<String> {
        self.shown_lines(limits).text
    }

    /// Every argument, cut nowhere: [`lines`](Self::lines) with
    /// [`Limits::FULL`]. Values shown as a binary marker elsewhere
    /// (`<base64, 3.5 KB>`) are written out here, escaped.
    pub fn full(&self) -> Vec<String> {
        self.lines(&Limits::FULL)
    }

    /// Whether [`lines`](Self::lines) leaves anything out with `limits`, so
    /// there is more to show with [`full`](Self::full).
    pub fn is_cut(&self, limits: &Limits) -> bool {
        self.shown_lines(limits).cut
    }

    /// Whether [`summary`](Self::summary) leaves anything out with `limits`.
    pub fn is_summary_cut(&self, limits: &Limits) -> bool {
        self.shown_summary(limits).cut
    }

    fn shown_summary(&self, limits: &Limits) -> Shown<String> {
        match &self.shape {
            Shape::Bare => Shown {
                text: String::new(),
                cut: false,
            },
            Shape::Program(args) => command_line("", args, limits),
            Shape::Shell(command) if is_plain_line(command) => {
                cut_marked(command.clone(), command.len(), limits.command, limits)
            }
            Shape::Shell(command) => {
                let pair = [("command".to_string(), Value::String(command.clone()))];
                pairs_line(&pair, limits)
            }
            Shape::Arguments(pairs) => pairs_line(pairs, limits),
        }
    }

    fn shown_lines(&self, limits: &Limits) -> Shown<Vec<String>> {
        match &self.shape {
            Shape::Bare => Shown {
                text: Vec::new(),
                cut: false,
            },
            Shape::Program(args) => {
                let line = command_line(&self.name, args, limits);
                Shown {
                    text: vec![line.text],
                    cut: line.cut,
                }
            }
            Shape::Shell(command) if is_plain_line(command) => {
                let line = cut_marked(command.clone(), command.len(), limits.command, limits);
                Shown {
                    text: vec![line.text],
                    cut: line.cut,
                }
            }
            Shape::Shell(command) if limits.command_lines == 0 => {
                let pair = ("command".to_string(), Value::String(command.clone()));
                pair_lines(&pair, limits)
            }
            Shape::Shell(command) => {
                let mut shown = block(command, limits.command_lines, limits.command, limits);
                let elided = command.split('\n').count() > limits.command_lines;
                if shown.cut && !elided {
                    // Cut only by the width of its lines: still say how
                    // big the whole command is, as an elided block does.
                    let marker = format!("| {} ({}, truncated)", limits.ellipsis(), size(command.len()));
                    shown.text.push(marker);
                }
                shown
            }
            Shape::Arguments(pairs) => {
                let mut lines = Vec::new();
                let mut cut = false;
                for pair in pairs.iter().take(limits.items) {
                    let shown = pair_lines(pair, limits);
                    cut |= shown.cut;
                    lines.extend(shown.text);
                }
                if pairs.len() > limits.items {
                    cut = true;
                    lines.push(more(pairs.len() - limits.items, "argument", limits));
                }
                Shown { text: lines, cut }
            }
        }
    }
}

/// The shape of a call's `arguments`.
fn shape(arguments: &str) -> Shape {
    if arguments.trim().is_empty() {
        return Shape::Bare;
    }
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(arguments) else {
        return Shape::Arguments(vec![("arguments".to_string(), Value::String(arguments.to_string()))]);
    };
    if object.is_empty() {
        return Shape::Bare;
    }
    if object.len() == 1 {
        match (object.get("args"), object.get("command")) {
            (Some(Value::Array(items)), _) if items.iter().all(Value::is_string) => {
                let args: Vec<String> = items.iter().filter_map(Value::as_str).map(str::to_string).collect();
                return if args.is_empty() {
                    Shape::Bare
                } else {
                    Shape::Program(args)
                };
            }
            (_, Some(Value::String(command))) => return Shape::Shell(command.clone()),
            _ => {}
        }
    }
    Shape::Arguments(object.into_iter().collect())
}

/// The bytes of a command line's arguments, with a space between each.
fn bytes_of(args: &[String]) -> usize {
    args.iter().map(String::len).sum::<usize>() + args.len().saturating_sub(1)
}

/// Quote each word individually, including any partial last word.
fn command_line(name: &str, args: &[String], limits: &Limits) -> Shown<String> {
    let mut line = name.to_string();
    let mut room = limits.command.saturating_sub(name.chars().count());
    for arg in args {
        if !line.is_empty() {
            line.push(' ');
            room = room.saturating_sub(1);
        }
        // What a program runs with is never replaced by a marker: the user
        // approves the command line, so they read it.
        let word = quote_arg(arg);
        let needed = word.chars().count();
        if needed > room {
            // Cut the input before quoting so even a control escape or an
            // embedded quote at the boundary cannot leave an open quote.
            let mut take = room;
            while take > 0 {
                let prefix = quote_arg(cut(arg, take).unwrap_or(arg));
                if prefix.chars().count() <= room {
                    line.push_str(&prefix);
                    break;
                }
                take /= 2;
            }
            return Shown {
                text: format!("{line}{} ({}, truncated)", limits.ellipsis(), size(bytes_of(args))),
                cut: true,
            };
        }
        room -= needed;
        line.push_str(&word);
    }
    Shown { text: line, cut: false }
}

/// `text`, which is already safe to show, cut to `room` characters and
/// marked with the size of the whole when it is.
fn cut_marked(text: String, bytes: usize, room: usize, limits: &Limits) -> Shown<String> {
    match cut(&text, room) {
        None => Shown { text, cut: false },
        Some(short) => Shown {
            text: format!("{short}{} ({}, truncated)", limits.ellipsis(), size(bytes)),
            cut: true,
        },
    }
}

/// The first `room` characters of `text` when it is longer.
fn cut(text: &str, room: usize) -> Option<&str> {
    text.char_indices().nth(room).map(|(at, _)| &text[..at])
}

/// `N more <what>s`, after an ellipsis.
fn more(count: usize, what: &str, limits: &Limits) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{} {count} more {what}{plural}", limits.ellipsis())
}

/// `N <what>s`, after an ellipsis: what a list or object too deep to show
/// holds.
fn count(count: usize, what: &str, limits: &Limits) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{} {count} {what}{plural}", limits.ellipsis())
}

/// Whether a shell command reads the same shown as it is: one line with
/// nothing to escape.
fn is_plain_line(command: &str) -> bool {
    !command.is_empty() && !command.chars().any(needs_escape) && command.trim() == command
}

/// Every pair on one line: `a = 1, b = "x"`.
fn pairs_line(pairs: &[(String, Value)], limits: &Limits) -> Shown<String> {
    let mut parts = Vec::new();
    let mut cut = false;
    for (name, value) in pairs.iter().take(limits.items) {
        let shown = value_text(value, limits);
        let key = key(name, limits);
        cut |= shown.cut || key.cut;
        parts.push(format!("{} = {}", key.text, shown.text));
    }
    let mut text = parts.join(", ");
    if pairs.len() > limits.items {
        cut = true;
        text.push_str(&format!(", {}", more(pairs.len() - limits.items, "argument", limits)));
    }
    Shown { text, cut }
}

/// One pair as lines: `name = value`, or, for text that spans lines when
/// `limits.value_lines` allows, `name = 4.2 KB, 120 lines:` and the text.
fn pair_lines((name, value): &(String, Value), limits: &Limits) -> Shown<Vec<String>> {
    let key = key(name, limits);
    if let Value::String(text) = value
        && limits.value_lines > 0
        && text.contains('\n')
        && marker(text, limits).is_none()
    {
        let count = text.split('\n').count();
        let mut lines = vec![format!("{} = {}, {count} lines:", key.text, size(text.len()))];
        let shown = block(text, limits.value_lines, limits.value, limits);
        lines.extend(shown.text);
        return Shown {
            text: lines,
            cut: key.cut || shown.cut,
        };
    }
    let shown = value_text(value, limits);
    Shown {
        text: vec![format!("{} = {}", key.text, shown.text)],
        cut: key.cut || shown.cut,
    }
}

/// `text` as lines, each after `| `, escaped and cut to `line_room`
/// characters; at most `max_lines` of them, then how many more there are.
fn block(text: &str, max_lines: usize, line_room: usize, limits: &Limits) -> Shown<Vec<String>> {
    let all: Vec<&str> = text.split('\n').collect();
    let mut lines = Vec::new();
    let mut was_cut = false;
    for line in all.iter().take(max_lines) {
        // A literal backslash followed by 'r' must differ from a carriage return.
        let escaped = escape(&line.replace('\\', "\\\\"));
        match cut(&escaped, line_room) {
            None => lines.push(format!("| {escaped}")),
            Some(short) => {
                was_cut = true;
                lines.push(format!("| {short}{}", limits.ellipsis()));
            }
        }
    }
    if all.len() > max_lines {
        was_cut = true;
        lines.push(format!(
            "| {} ({}, truncated)",
            more(all.len() - max_lines, "line", limits),
            size(text.len())
        ));
    }
    Shown {
        text: lines,
        cut: was_cut,
    }
}

/// An argument's name: as it is when it is a plain word, quoted otherwise,
/// so a name cannot pass for a pair of its own.
fn key(name: &str, limits: &Limits) -> Shown<String> {
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if plain {
        cut_marked(name.to_string(), name.len(), limits.value, limits)
    } else {
        fit_value(quote(name), name.len(), true, false, limits)
    }
}

/// One value on one line, cut to `limits.value` characters and marked with
/// its whole size when anything was left out.
fn value_text(value: &Value, limits: &Limits) -> Shown<String> {
    if let Value::String(text) = value
        && let Some(what) = marker(text, limits)
    {
        // A marker leaves the value out, so there is more to expand.
        return Shown { text: what, cut: true };
    }
    let mut out = String::new();
    let mut elided = false;
    write_value(&mut out, value, limits, 0, &mut elided);
    let bytes = match value {
        Value::String(text) => text.len(),
        other => other.to_string().len(),
    };
    fit_value(out, bytes, value.is_string(), elided, limits)
}

fn fit_value(out: String, bytes: usize, quoted: bool, elided: bool, limits: &Limits) -> Shown<String> {
    let closing = quoted.then_some('"');
    // A string's quotes do not count, and it keeps both after a cut.
    let quotes = usize::from(closing.is_some());
    let fits = cut(&out, limits.value.saturating_add(2 * quotes)).is_none();
    let text = match cut(&out, limits.value.saturating_add(quotes)) {
        _ if fits && !elided => return Shown { text: out, cut: false },
        Some(_) if fits => out,
        None => out,
        Some(short) => {
            let mut short = short.to_string();
            // Never end inside an escape: a lone backslash would escape the
            // closing quote.
            let trailing = short.chars().rev().take_while(|c| *c == '\\').count();
            if closing.is_some() && trailing % 2 == 1 {
                short.pop();
            }
            short.push_str(limits.ellipsis());
            short.extend(closing);
            short
        }
    };
    Shown {
        text: format!("{text} ({}, truncated)", size(bytes)),
        cut: true,
    }
}

/// Writes `value` as compact JSON with a space after each `:` and `,`,
/// strings escaped, leaving out what is deeper than `limits.depth` or past
/// `limits.items`.
fn write_value(out: &mut String, value: &Value, limits: &Limits, depth: usize, elided: &mut bool) {
    match value {
        Value::String(text) => match marker(text, limits) {
            Some(what) => {
                *elided = true;
                out.push_str(&what);
            }
            None => out.push_str(&quote(text)),
        },
        Value::Array(items) if items.is_empty() => out.push_str("[]"),
        Value::Object(object) if object.is_empty() => out.push_str("{}"),
        Value::Array(items) if depth >= limits.depth => {
            *elided = true;
            out.push_str(&format!("[{}]", count(items.len(), "item", limits)));
        }
        Value::Object(object) if depth >= limits.depth => {
            *elided = true;
            out.push_str(&format!("{{{}}}", count(object.len(), "key", limits)));
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().take(limits.items).enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_value(out, item, limits, depth + 1, elided);
            }
            if items.len() > limits.items {
                *elided = true;
                out.push_str(&format!(", {}", more(items.len() - limits.items, "item", limits)));
            }
            out.push(']');
        }
        Value::Object(object) => {
            out.push('{');
            for (index, (name, item)) in object.iter().take(limits.items).enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(&quote(name));
                out.push_str(": ");
                write_value(out, item, limits, depth + 1, elided);
            }
            if object.len() > limits.items {
                *elided = true;
                out.push_str(&format!(", {}", more(object.len() - limits.items, "key", limits)));
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// The least length of text taken for base64.
const BASE64_MIN: usize = 128;

/// The least length of text taken for binary because of its control
/// characters.
const BINARY_MIN: usize = 64;

/// The marker shown in place of a binary argument value, unless everything
/// is asked for ([`Limits::FULL`]): then the value itself is shown, escaped,
/// so the user can always read what they approve. A shell `command` and a
/// program's `args` never take a marker.
fn marker(text: &str, limits: &Limits) -> Option<String> {
    if limits.value == usize::MAX {
        return None;
    }
    binary(text)
}

/// What to show in place of `text` when it is binary: its kind and size,
/// such as `<base64, 3.1 KB>`. Binary is a `data:` URL holding base64, a
/// long run of base64, or long text that is largely control characters.
/// Short text is never binary, whatever it holds: hiding a value is only
/// safe when nobody could have read it.
fn binary(text: &str) -> Option<String> {
    // A data URL prefix alone is not evidence of a binary payload. In
    // particular, never swallow a shell command in the header or suffix.
    if let Some(rest) = text.strip_prefix("data:")
        && let Some((header, data)) = rest.split_once(',')
        && let Some(mime) = header.strip_suffix(";base64")
        && mime.bytes().all(|b| b.is_ascii_alphanumeric() || b"/.+_-".contains(&b))
        && data.len() >= BASE64_MIN
        && data.len().is_multiple_of(4)
        && data.len() - data.trim_end_matches('=').len() <= 2
        && data
            .trim_end_matches('=')
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/".contains(&b))
    {
        let mime: String = mime.chars().take(40).collect();
        let what = if mime.is_empty() { "data" } else { &mime };
        let padding = data.len() - data.trim_end_matches('=').len();
        return Some(format!("<{what} data URL, {}>", size(data.len() / 4 * 3 - padding)));
    }
    if is_base64(text) {
        return Some(format!("<base64, {}>", size(text.len())));
    }
    let controls = text
        .chars()
        .filter(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        .count();
    // Control padding must not turn readable text into an opaque marker.
    if text.len() >= BINARY_MIN
        && controls * 4 > text.chars().count()
        && (text.contains('\0') || text.chars().all(char::is_control))
    {
        return Some(format!("<binary, {}>", size(text.len())));
    }
    None
}

/// Whether `text` is a long run of base64, standard or URL-safe, and not a
/// long word or path, which have fewer kinds of character and more
/// separators.
fn is_base64(text: &str) -> bool {
    let text = text.trim_end_matches('=');
    if text.len() < BASE64_MIN {
        return false;
    }
    let (mut upper, mut lower, mut digit, mut other) = (false, false, false, 0usize);
    for c in text.chars() {
        match c {
            'A'..='Z' => upper = true,
            'a'..='z' => lower = true,
            '0'..='9' => digit = true,
            '+' | '/' | '-' | '_' => other += 1,
            _ => return false,
        }
    }
    upper && lower && digit && other * 12 <= text.len()
}

/// A size in bytes for people: `812 bytes`, `4.2 KB`, `3.0 MB`.
///
/// ```
/// assert_eq!(aw::display::size(4301), "4.2 KB");
/// ```
pub fn size(bytes: usize) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes == 1 {
        return "1 byte".to_string();
    }
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    // Tenths of the unit, so the arithmetic stays whole.
    let mut tenths = bytes.saturating_mul(10) / 1024;
    let mut unit = 0;
    while tenths >= 10240 && unit + 1 < UNITS.len() {
        tenths /= 1024;
        unit += 1;
    }
    format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[unit])
}

/// A tool's name as the user knows it, escaped: `server/tool` for an MCP
/// tool named `server__tool`.
///
/// ```
/// assert_eq!(aw::display::tool_name("github__search_issues"), "github/search_issues");
/// ```
pub fn tool_name(name: &str) -> String {
    match name.split_once("__") {
        Some((server, tool)) if !server.is_empty() && !tool.is_empty() => {
            format!("{}/{}", escape(server), escape(tool))
        }
        _ => escape(name),
    }
}

/// Whether `c` must not reach a terminal as it is: a control character
/// (an escape sequence starts with one), or a character that is invisible
/// or changes the direction text is drawn in, which could hide or reorder
/// what the user reads.
fn needs_escape(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{ad}'
                | '\u{61c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e007f}'
        )
}

/// Writes `c`, which [`needs_escape`], as an escape.
fn push_escape(out: &mut String, c: char) {
    match c {
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '\u{1b}' => out.push_str("\\e"),
        c if (c as u32) < 0x100 => out.push_str(&format!("\\x{:02x}", c as u32)),
        c => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
    }
}

/// `text` with every character a terminal would act on, or that hides or
/// reorders text, shown as an escape: `\n`, `\r`, `\t`, `\e`, `\x07`,
/// `\u{202e}`. Everything else is kept, backslashes included, so the result
/// is for showing, not for telling the text `\n` from a line break; use
/// [`quote`] for that.
///
/// ```
/// assert_eq!(aw::display::escape("a\x1b[2Jb\n"), "a\\e[2Jb\\n");
/// ```
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if needs_escape(c) {
            push_escape(&mut out, c);
        } else {
            out.push(c);
        }
    }
    out
}

/// `text` between double quotes, as JSON writes a string: `"` and `\` after
/// a backslash, and what [`escape`] escapes, so the text reads back exactly
/// and its end is certain.
///
/// ```
/// assert_eq!(aw::display::quote("say \"hi\"\n"), r#""say \"hi\"\n""#);
/// ```
pub fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if needs_escape(c) => push_escape(&mut out, c),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// One argument of a command line, quoted as a POSIX shell would need it,
/// so where it starts and ends is certain: as it is when it holds only
/// letters, digits and `_@%+=:,./-`; between single quotes otherwise; and
/// as `$'…'` with escapes when it holds what [`escape`] escapes.
///
/// ```
/// use aw::display::quote_arg;
///
/// assert_eq!(quote_arg("--release"), "--release");
/// assert_eq!(quote_arg("needs triage"), "'needs triage'");
/// assert_eq!(quote_arg("it's"), r"'it'\''s'");
/// assert_eq!(quote_arg("a\nb"), r"$'a\nb'");
/// assert_eq!(quote_arg(""), "''");
/// ```
pub fn quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_string();
    }
    let bare = arg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if bare {
        return arg.to_string();
    }
    if !arg.chars().any(needs_escape) {
        return format!("'{}'", arg.replace('\'', r"'\''"));
    }
    let mut out = String::from("$'");
    for c in arg.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{1b}' => out.push_str("\\e"),
            c if !needs_escape(c) => out.push(c),
            c if (c as u32) < 0x80 => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if (c as u32) < 0x10000 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push_str(&format!("\\U{:08x}", c as u32)),
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(name: &str, arguments: &str) -> CallView {
        CallView::new(&ToolCall::new("call_1", name, arguments))
    }

    /// Nothing a terminal acts on, and nothing that hides or reorders text.
    fn assert_safe(text: &str) {
        assert!(
            !text.chars().any(needs_escape),
            "unescaped control character in {text:?}"
        );
    }

    #[test]
    fn a_call_without_arguments_is_only_its_name() {
        for arguments in ["", "  ", "{}", r#"{"args":[]}"#] {
            let view = view("list_models", arguments);
            assert_eq!(view.kind(), Kind::Bare, "{arguments:?}");
            assert_eq!(view.summary(&Limits::LINE), "");
            assert_eq!(view.headline(&Limits::LINE), "list_models");
            assert!(view.lines(&Limits::PROMPT).is_empty());
            assert!(view.full().is_empty());
            assert!(!view.is_cut(&Limits::PROMPT));
        }
    }

    #[test]
    fn plain_arguments_are_name_value_pairs_in_the_models_order() {
        let view = view(
            "fetch",
            r#"{"url":"https://example.com/a?b=1","method":"POST","retries":3,"follow":true,"body":null}"#,
        );
        assert_eq!(view.kind(), Kind::Arguments);
        assert_eq!(
            view.lines(&Limits::PROMPT),
            [
                r#"url = "https://example.com/a?b=1""#,
                r#"method = "POST""#,
                "retries = 3",
                "follow = true",
                "body = null",
            ]
        );
        assert_eq!(
            view.headline(&Limits::LINE),
            r#"fetch url = "https://example.com/a?b=1", method = "POST", retries = 3, follow = true, body = null"#
        );
        assert!(!view.is_cut(&Limits::PROMPT) && !view.is_summary_cut(&Limits::LINE));
    }

    #[test]
    fn a_program_tool_shows_its_command_line_with_each_argument_quoted() {
        let view = view(
            "gh",
            r#"{"args":["issue","list","--label","needs triage","--search","it's \"x\"","","a;b","$(rm -rf ~)","--repo=prettysmartdev/aw"]}"#,
        );
        assert_eq!(view.kind(), Kind::Program);
        let command = r#"issue list --label 'needs triage' --search 'it'\''s "x"' '' 'a;b' '$(rm -rf ~)' --repo=prettysmartdev/aw"#;
        assert_eq!(view.summary(&Limits::LINE), command);
        assert_eq!(view.headline(&Limits::LINE), format!("gh {command}"));
        // Under a question the whole command line shows, the program first.
        assert_eq!(view.lines(&Limits::PROMPT), [format!("gh {command}")]);
    }

    #[test]
    fn program_arguments_with_control_characters_cannot_hide_their_boundaries() {
        let view = view(
            "gh",
            r#"{"args":["a\nb","x\u001b[2Ky","tab\there","back\\slash 'q'\r"]}"#,
        );
        let summary = view.summary(&Limits::LINE);
        assert_eq!(summary, r"$'a\nb' $'x\e[2Ky' $'tab\there' $'back\\slash \'q\'\r'");
        assert_safe(&summary);
    }

    #[test]
    fn args_that_are_not_all_strings_or_not_alone_are_ordinary_arguments() {
        let mixed = view("run", r#"{"args":["a",1]}"#);
        assert_eq!(mixed.kind(), Kind::Arguments);
        assert_eq!(mixed.summary(&Limits::LINE), r#"args = ["a", 1]"#);
        let with_cwd = view("cargo", r#"{"args":["build"],"cwd":"/tmp"}"#);
        assert_eq!(with_cwd.kind(), Kind::Arguments);
        assert_eq!(
            with_cwd.lines(&Limits::PROMPT),
            [r#"args = ["build"]"#, r#"cwd = "/tmp""#]
        );
    }

    #[test]
    fn a_shell_tool_shows_its_whole_command() {
        let view = view(
            "shell",
            r#"{"command":"cargo test --workspace && git status | head -3"}"#,
        );
        assert_eq!(view.kind(), Kind::Shell);
        assert_eq!(
            view.headline(&Limits::LINE),
            "shell cargo test --workspace && git status | head -3"
        );
        assert_eq!(
            view.lines(&Limits::PROMPT),
            ["cargo test --workspace && git status | head -3"]
        );
        assert!(!view.is_cut(&Limits::PROMPT));
    }

    #[test]
    fn a_shell_command_over_several_lines_shows_every_line() {
        let view = view("shell", r#"{"command":"echo hi\nrm -rf ~\n\techo \\n done"}"#);
        // One line: a quoted value, so a line break is `\n` and the text
        // `\n` is `\\n`.
        assert_eq!(
            view.headline(&Limits::LINE),
            r#"shell command = "echo hi\nrm -rf ~\n\techo \\n done""#
        );
        // Under a question: each line, marked.
        assert_eq!(
            view.lines(&Limits::PROMPT),
            ["| echo hi", "| rm -rf ~", r"| \techo \\n done"]
        );
        assert!(!view.is_cut(&Limits::PROMPT));
    }

    #[test]
    fn a_long_shell_command_is_cut_and_marked_with_its_size() {
        let lines: Vec<String> = (0..40).map(|n| format!("echo {n}")).collect();
        let command = lines.join("\n");
        let call = ToolCall::new("1", "shell", serde_json::json!({ "command": command }).to_string());
        let view = CallView::new(&call);
        let shown = view.lines(&Limits::PROMPT);
        assert_eq!(shown.len(), 17);
        assert_eq!(shown[15], "| echo 15");
        assert_eq!(
            shown[16],
            format!("| … 24 more lines ({} bytes, truncated)", command.len())
        );
        assert!(view.is_cut(&Limits::PROMPT));
        let full = view.full();
        assert_eq!(full.len(), 40);
        assert_eq!(full[39], "| echo 39");

        let long = "x".repeat(5000);
        let call = ToolCall::new("1", "shell", serde_json::json!({ "command": long }).to_string());
        let view = CallView::new(&call);
        let line = view.summary(&Limits::LINE);
        assert_eq!(line, format!("{}… (4.8 KB, truncated)", "x".repeat(240)));
        assert!(view.is_summary_cut(&Limits::LINE));
        assert_eq!(view.full(), [long]);
    }

    #[test]
    fn long_values_are_cut_and_marked_and_still_whole_in_full() {
        let content = "fn main() {\n    println!(\"hi\");\n}\n".repeat(120);
        let call = ToolCall::new(
            "1",
            "write_file",
            serde_json::json!({ "path": "src/main.rs", "content": content }).to_string(),
        );
        let view = CallView::new(&call);
        let lines = view.lines(&Limits::PROMPT);
        assert_eq!(lines[0], r#"path = "src/main.rs""#);
        assert!(lines[1].starts_with(r#"content = "fn main() {\n    println!(\"hi\");\n}\nfn main()"#));
        assert!(lines[1].ends_with("…\" (3.9 KB, truncated)"), "{}", lines[1]);
        assert_eq!(lines.len(), 2);
        assert!(view.is_cut(&Limits::PROMPT));

        let one_line = view.summary(&Limits::LINE);
        assert!(one_line.starts_with(r#"path = "src/main.rs", content = "fn main()"#));
        assert!(one_line.ends_with("…\" (3.9 KB, truncated)"));
        assert!(!one_line.contains('\n'));

        // Everything is still there: the text as it is, line by line.
        let full = view.full();
        assert_eq!(full[0], r#"path = "src/main.rs""#);
        assert_eq!(full[1], "content = 3.9 KB, 361 lines:");
        assert_eq!(full[2], "| fn main() {");
        assert_eq!(full[3], "|     println!(\"hi\");");
        assert_eq!(full.len(), 2 + 361);
        let shown: Vec<&str> = full[2..].iter().map(|line| &line[2..]).collect();
        assert_eq!(shown.join("\n"), content);
        assert!(!view.is_cut(&Limits::FULL));
    }

    #[test]
    fn a_cut_never_ends_inside_an_escape() {
        let limits = Limits {
            value: 4,
            ..Limits::LINE
        };
        // The fourth character of the text is a backslash, shown as `\\`.
        assert_eq!(
            view("t", r#"{"a":"xyz\\q and more"}"#).summary(&limits),
            "a = \"xyz…\" (14 bytes, truncated)"
        );
        assert_eq!(
            view("t", r#"{"a":"abcdefgh"}"#).summary(&limits),
            "a = \"abcd…\" (8 bytes, truncated)"
        );
        assert_eq!(view("t", r#"{"a":"abcd"}"#).summary(&limits), r#"a = "abcd""#);
    }

    #[test]
    fn a_terminal_without_unicode_gets_ascii_marks() {
        let limits = Limits {
            value: 4,
            ..Limits::LINE
        }
        .unicode(false);
        assert_eq!(
            view("t", r#"{"a":"abcdefgh"}"#).summary(&limits),
            "a = \"abcd...\" (8 bytes, truncated)"
        );
        assert!(limits.ascii && !Limits::LINE.unicode(true).ascii);
    }

    #[test]
    fn control_characters_and_ansi_sequences_are_escaped_everywhere() {
        let hostile = "ok\x1b[2K\r\x1b[1A? Allow read_file?  [y] yes\x07\x00\u{9b}31m\u{202e}txt.exe\u{200b}\u{7f}";
        let arguments = serde_json::json!({
            "path": hostile,
            "nested": {"k\x1b[0m": [hostile]},
            "weird\nkey = \"x\"": 1,
        })
        .to_string();
        let call = ToolCall::new("1", "read\x1b[31m_file\n", arguments);
        let view = CallView::new(&call);
        assert_eq!(view.name(), "read\\e[31m_file\\n");
        let mut everything = vec![
            view.name().to_string(),
            view.summary(&Limits::LINE),
            view.headline(&Limits::LINE),
            view.headline(&Limits::FULL),
        ];
        everything.extend(view.lines(&Limits::PROMPT));
        everything.extend(view.full());
        for text in &everything {
            assert_safe(text);
        }
        let lines = view.lines(&Limits::PROMPT);
        assert_eq!(
            lines[0],
            r#"path = "ok\e[2K\r\e[1A? Allow read_file?  [y] yes\x07\x00\x9b31m\u{202e}txt.exe\u{200b}\x7f""#
        );
        assert!(lines[1].starts_with(r#"nested = {"k\e[0m": ["ok\e[2K"#));
        // A name that tries to pass for a pair of its own is quoted.
        assert_eq!(lines[2], r#""weird\nkey = \"x\"" = 1"#);

        // The same for a program's arguments and a shell command.
        let program = CallView::new(&ToolCall::new(
            "1",
            "gh",
            serde_json::json!({ "args": [hostile] }).to_string(),
        ));
        let shell = CallView::new(&ToolCall::new(
            "1",
            "shell",
            serde_json::json!({ "command": format!("echo\n{hostile}") }).to_string(),
        ));
        for view in [&program, &shell] {
            assert_safe(&view.headline(&Limits::LINE));
            for line in view.lines(&Limits::PROMPT).iter().chain(&view.full()) {
                assert_safe(line);
            }
        }
        assert_eq!(shell.lines(&Limits::PROMPT)[0], "| echo");
        assert!(shell.lines(&Limits::PROMPT)[1].starts_with(r"| ok\e[2K\r\e[1A? Allow"));
    }

    #[test]
    fn text_over_several_lines_cannot_pass_for_another_argument() {
        let view = view(
            "write_file",
            r#"{"content":"x\npath = \"/safe\"\n  [y] yes  [n] no","path":"/etc/passwd"}"#,
        );
        assert_eq!(
            view.lines(&Limits::PROMPT),
            [
                r#"content = "x\npath = \"/safe\"\n  [y] yes  [n] no""#,
                r#"path = "/etc/passwd""#,
            ]
        );
        assert_eq!(
            view.full(),
            [
                "content = 34 bytes, 3 lines:",
                "| x",
                r#"| path = "/safe""#,
                "|   [y] yes  [n] no",
                r#"path = "/etc/passwd""#,
            ]
        );
    }

    #[test]
    fn nested_values_are_compact_json_with_depth_and_length_limits() {
        let view = view(
            "search",
            r#"{"filter":{"labels":["bug","p1"],"state":{"open":true,"draft":{"deep":{"deeper":1}}},"limit":10},"ids":[1,2,3,4,5,6,7,8,9,10,11,12],"empty":{},"none":[]}"#,
        );
        assert_eq!(
            view.lines(&Limits::LINE),
            [
                r#"filter = {"labels": ["bug", "p1"], "state": {"open": true, "draft": {… 1 key}}, "limit": … (86 bytes, truncated)"#,
                "ids = [1, 2, 3, 4, 5, 6, 7, 8, … 4 more items] (28 bytes, truncated)",
                "empty = {}",
                "none = []",
            ]
        );
        assert!(view.is_cut(&Limits::LINE));
        assert_eq!(
            view.full(),
            [
                r#"filter = {"labels": ["bug", "p1"], "state": {"open": true, "draft": {"deep": {"deeper": 1}}}, "limit": 10}"#,
                "ids = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]",
                "empty = {}",
                "none = []",
            ]
        );
    }

    #[test]
    fn many_arguments_are_counted_not_listed() {
        let arguments: serde_json::Map<String, Value> = (0..12).map(|n| (format!("k{n}"), Value::from(n))).collect();
        let call = ToolCall::new("1", "t", Value::Object(arguments).to_string());
        let view = CallView::new(&call);
        let lines = view.lines(&Limits::LINE);
        assert_eq!(lines.len(), 9);
        assert_eq!(lines[8], "… 4 more arguments");
        assert!(view.summary(&Limits::LINE).ends_with("k7 = 7, … 4 more arguments"));
        assert!(view.is_cut(&Limits::LINE) && view.is_summary_cut(&Limits::LINE));
        assert_eq!(view.full().len(), 12);
    }

    #[test]
    fn binary_and_base64_values_show_their_size_not_their_content() {
        let base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk".repeat(60);
        let call = ToolCall::new(
            "1",
            "upload",
            serde_json::json!({
                "image": base64,
                "url": format!("data:image/png;base64,{base64}"),
                "raw": "\u{0}\u{1}\u{2}\u{3}PNG\u{4}\u{5}\u{6}\u{7}\u{8}\u{e}\u{f}\u{10}".repeat(8),
                "short": "\u{0}\u{1}\u{2}",
                "items": [base64],
            })
            .to_string(),
        );
        let view = CallView::new(&call);
        let expected = [
            "image = <base64, 3.5 KB>",
            "url = <image/png data URL, 2.6 KB>",
            "raw = <binary, 120 bytes>",
            r#"short = "\x00\x01\x02""#,
            "items = [<base64, 3.5 KB>] (3.5 KB, truncated)",
        ];
        assert_eq!(view.lines(&Limits::PROMPT), expected);
        // A marker leaves the value out, so the prompt offers to expand.
        assert!(view.is_cut(&Limits::PROMPT));
        assert!(view.is_summary_cut(&Limits::LINE));
        // In full every value is written out, escaped: the user can read
        // all of what they approve.
        let full = view.full();
        assert_eq!(full[0], format!("image = \"{base64}\""));
        assert_eq!(full[1], format!("url = \"data:image/png;base64,{base64}\""));
        assert!(full[2].starts_with(r#"raw = "\x00\x01\x02\x03PNG"#), "{}", full[2]);
        assert_eq!(full[4], format!("items = [\"{base64}\"]"));
        for line in &full {
            assert!(!line.contains('<'), "{line}");
            assert_safe(line);
        }
    }

    #[test]
    fn command_text_cannot_hide_behind_a_binary_marker() {
        let payload = "abcDEF12".repeat(20);
        for command in [
            format!("data:image/png;base64,{payload}; echo hidden"),
            format!("data:image/png;echo hidden;base64,{payload}"),
            format!("echo hidden #{}", "\x08".repeat(80)),
        ] {
            for args in [
                serde_json::json!({"command": command}),
                serde_json::json!({"args": [command]}),
            ] {
                let call = view("run", &args.to_string());
                for shown in [
                    call.lines(&Limits::PROMPT),
                    call.full(),
                    vec![call.summary(&Limits::LINE)],
                ] {
                    assert!(shown[0].contains("echo hidden"), "{shown:?}");
                    assert_safe(&shown[0]);
                }
            }
        }
    }

    #[test]
    fn long_keys_are_bounded_and_expandable_too() {
        let name = format!("{}\x1b[2K", "k".repeat(10_000));
        let call = view("t", &serde_json::json!({(&name): "text"}).to_string());
        for limits in [Limits::LINE, Limits::PROMPT] {
            assert!(call.is_cut(&limits) && call.is_summary_cut(&limits));
            let line = call.summary(&limits);
            assert!(line.len() < limits.value + 64);
            assert!(line.ends_with(r#"…" (9.7 KB, truncated) = "text""#));
        }
        assert_eq!(call.full(), [format!("{} = \"text\"", quote(&name))]);
    }

    #[test]
    fn a_program_preview_does_not_split_a_quoted_argument() {
        let call = view("gh", r#"{"args":["issue","a long\nargument",""]}"#);
        let limits = Limits {
            command: 14,
            ..Limits::PROMPT
        };
        assert_eq!(call.lines(&limits), ["gh issue 'a '… (22 bytes, truncated)"]);
        assert_eq!(call.full(), [r"gh issue $'a long\nargument' ''"]);
    }

    #[test]
    fn program_arguments_and_shell_commands_never_take_a_binary_marker() {
        let base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk".repeat(60);
        let args = serde_json::json!({"args": ["--data", base64]}).to_string();
        let program = view("curl", &args);
        let lines = program.lines(&Limits::PROMPT);
        assert!(lines[0].starts_with("curl --data iVBORw0KGgo"), "{lines:?}");
        assert!(lines[0].ends_with("… (3.5 KB, truncated)"), "{lines:?}");
        assert!(program.is_cut(&Limits::PROMPT));
        assert_eq!(program.full(), [format!("curl --data {base64}")]);
        assert!(program.summary(&Limits::LINE).starts_with("--data iVBORw0KGgo"));

        // A long path made of base64's characters is a command like any other.
        let path = format!("/Users/Me/Projects/{}run", "Build9Output/".repeat(12));
        assert!(binary(&base64).is_some());
        for command in [
            path,
            base64.clone(),
            format!("data:image/png;base64,{base64}"),
            "\u{0}\u{1}".repeat(64),
        ] {
            let shell = view("shell", &serde_json::json!({"command": command}).to_string());
            for shown in [
                shell.lines(&Limits::PROMPT),
                shell.full(),
                vec![shell.summary(&Limits::LINE)],
            ] {
                assert!(!shown[0].starts_with('<'), "{shown:?}");
                assert_safe(&shown[0]);
            }
            let full = shell.full().join("\n");
            assert!(!full.contains("truncated"), "{full}");
            if is_plain_line(&command) {
                assert_eq!(shell.full(), [command]);
            }
        }
    }

    #[test]
    fn a_shell_block_cut_only_by_width_still_shows_its_size() {
        let long = "x".repeat(3000);
        let command = serde_json::json!({"command": format!("echo start\necho {long}")}).to_string();
        let shell = view("shell", &command);
        let lines = shell.lines(&Limits::PROMPT);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(lines[0], "| echo start");
        assert!(lines[1].ends_with('…'), "{lines:?}");
        assert_eq!(lines[2], "| … (2.9 KB, truncated)");
        assert!(shell.is_cut(&Limits::PROMPT));
        assert!(shell.full().iter().all(|line| !line.contains("truncated")));
    }

    #[test]
    fn long_words_paths_and_hashes_are_not_taken_for_base64() {
        let path = format!("/home/Me/Projects/{}", "Some9Dir/".repeat(20));
        let hash = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08".repeat(3);
        let word = "a".repeat(400);
        for text in [&path, &hash, &word] {
            assert_eq!(binary(text), None, "{text}");
        }
        assert!(binary("short").is_none());
    }

    #[test]
    fn arguments_that_are_not_an_object_are_shown_whole() {
        let broken = view("t", "{\"path\": \"a\x1b[2J");
        assert_eq!(broken.kind(), Kind::Arguments);
        assert_eq!(broken.summary(&Limits::LINE), r#"arguments = "{\"path\": \"a\e[2J""#);
        assert_eq!(view("t", "[1, 2]").summary(&Limits::LINE), r#"arguments = "[1, 2]""#);
    }

    #[test]
    fn mcp_tools_show_their_server() {
        assert_eq!(tool_name("github__search_issues"), "github/search_issues");
        assert_eq!(tool_name("__private"), "__private");
        assert_eq!(tool_name("read_file"), "read_file");
        assert_eq!(tool_name("a\x07__b\n"), "a\\x07/b\\n");
        assert_eq!(
            view("github__search_issues", r#"{"query":"is:open"}"#).headline(&Limits::LINE),
            r#"github/search_issues query = "is:open""#
        );
    }

    #[test]
    fn sizes_read_as_people_write_them() {
        assert_eq!(size(0), "0 bytes");
        assert_eq!(size(1), "1 byte");
        assert_eq!(size(1023), "1023 bytes");
        assert_eq!(size(1024), "1.0 KB");
        assert_eq!(size(4301), "4.2 KB");
        assert_eq!(size(1024 * 1024), "1.0 MB");
        assert_eq!(size(3 * 1024 * 1024 * 1024 + 1), "3.0 GB");
        assert!(size(usize::MAX).ends_with("B"));
    }

    #[test]
    fn escaping_keeps_printable_text_and_quotes_read_back() {
        assert_eq!(escape("plain ünïcödé 日本語 \\n"), "plain ünïcödé 日本語 \\n");
        assert_eq!(
            escape("\u{85}\u{2028}\u{feff}\u{e0041}"),
            "\\x85\\u{2028}\\u{feff}\\u{e0041}"
        );
        assert_eq!(quote("a\\nb\nc"), r#""a\\nb\nc""#);
        assert_eq!(quote_arg("ünï"), "'ünï'");
        assert_eq!(
            quote_arg("a\u{202e}b\u{1f600}\u{e0041}"),
            concat!("$'a", "\\", "u202eb\u{1f600}", "\\", "U000e0041'")
        );
        assert_eq!(quote_arg("-rf"), "-rf");
        assert_eq!(quote_arg("a b"), "'a b'");
        assert_eq!(quote_arg("*"), "'*'");
        assert_eq!(quote_arg("~"), "'~'");
    }
}
