//! Laying out and styling what commands report.

use std::fmt::Write as _;

use aw_command::{
    ApprovalRequest, CheckReport, Inspection, ListedSession, LogLevel, ManifestList, OutputStyle, Question, Report,
    SessionList, Status, StatusKind,
};

/// A style from the palette in `cli.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Paint {
    /// Errors and denials.
    Error,
    /// Warnings.
    Warning,
    /// Success marks.
    Success,
    /// Names of hooks, files and commands.
    Name,
    /// Secondary detail.
    Dim,
    /// Emphasis.
    Bold,
}

/// Styles text for one stream.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Painter {
    style: OutputStyle,
}

/// The colour codes [`Painter::paint`] uses. While a line is built each is
/// one private-use character, so that [`Painter::finish`] can tell the
/// painter's own codes from escape sequences in the text it was given: the
/// marks become codes, and anything else that would act on the terminal is
/// written out. Text that holds a mark itself gets only one of these
/// colours.
const CODES: [&str; 6] = ["1;31", "1;33", "32", "36", "2", "1"];
const START: char = '\u{f8f0}';
const RESET: char = '\u{f8f6}';

/// The mark that starts `code`.
fn start(code: &str) -> char {
    let index = CODES.iter().position(|known| *known == code).unwrap_or(0);
    char::from_u32(START as u32 + index as u32).unwrap_or(START)
}

impl Painter {
    pub(crate) fn new(style: OutputStyle) -> Self {
        Self { style }
    }

    /// The stream's style.
    pub(crate) fn style(&self) -> OutputStyle {
        self.style
    }

    fn paint(&self, text: &str, paint: Paint) -> String {
        if !self.style.color || text.is_empty() {
            return text.to_string();
        }
        let code = match paint {
            Paint::Error => "1;31",
            Paint::Warning => "1;33",
            Paint::Success => "32",
            Paint::Name => "36",
            Paint::Dim => "2",
            Paint::Bold => "1",
        };
        format!("{}{text}{RESET}", start(code))
    }

    /// What is written to the terminal: `text` as the `raw_` methods built
    /// it, with the painter's own marks turned into colour codes and every
    /// other control, escape or invisible character written as its escape
    /// (`\u{1b}`). The text shown comes from manifests, components and
    /// providers; none of it may act on the terminal.
    fn finish(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            match c {
                '\n' => out.push(c),
                RESET => out.push_str("\x1b[0m"),
                c if (START..RESET).contains(&c) => {
                    let code = CODES.get(c as usize - START as usize).copied().unwrap_or("0");
                    out.push_str(&format!("\x1b[{code}m"));
                }
                c if aw_command::is_hidden(c) => out.push_str(&format!("\\u{{{:x}}}", u32::from(c))),
                c => out.push(c),
            }
        }
        out
    }

    /// A suggested message as the line editor shows it in the empty input
    /// line: the text dim, then a dim hint naming the key that takes it,
    /// `add a retry hook  ⇥ tab`.
    pub(crate) fn suggestion(&self, text: &str, key: &str) -> String {
        self.finish(&self.raw_suggestion(text, key))
    }

    /// An error in the standard shape.
    pub(crate) fn report(&self, report: &Report, verbose: bool) -> String {
        self.finish(&self.raw_report(report, verbose))
    }

    /// A progress or summary line.
    pub(crate) fn status(&self, status: &Status) -> String {
        self.finish(&self.raw_status(status))
    }

    /// A row of the live block: a [`StatusKind::Working`] line with a
    /// spinner frame for `tick`, or a [`StatusKind::Transfer`] line with a
    /// bar. The subject is padded to `subject_width` and the row cut to
    /// `width` columns.
    pub(crate) fn row(&self, status: &Status, subject_width: usize, tick: usize, width: usize) -> String {
        self.finish(&self.raw_row(status, subject_width, tick, width))
    }

    /// A log record from a hook.
    pub(crate) fn log(&self, level: LogLevel, source: &str, message: &str) -> String {
        self.finish(&self.raw_log(level, source, message))
    }

    /// The hooks of a checked manifest and their grants.
    pub(crate) fn check(&self, report: &CheckReport) -> String {
        self.finish(&self.raw_check(report))
    }

    /// A warning the command continued after.
    pub(crate) fn warning(&self, text: &str) -> String {
        self.finish(&self.raw_warning(text))
    }

    /// A reload to approve: what is asked, each change (the widening ones
    /// marked), the diff with removals in red and additions in green, then
    /// the question with its keys, the default last.
    pub(crate) fn approval(&self, request: &ApprovalRequest) -> String {
        self.finish(&self.raw_approval(request))
    }

    /// The last line of [`approval`](Self::approval) alone: the question
    /// with its keys, to return to it unanswered.
    pub(crate) fn approval_question(&self, request: &ApprovalRequest) -> String {
        self.finish(&self.raw_approval_question(request))
    }

    /// What follows the question once `y` is pressed, until Enter.
    pub(crate) fn approval_confirm(&self, request: &ApprovalRequest) -> String {
        self.finish(&self.paint(&request.confirm, Paint::Bold))
    }

    /// A question being asked, one line per answer, the selected one marked.
    /// On a terminal too narrow (`columns`) for that, the question has a
    /// line of its own above the answers.
    pub(crate) fn question(&self, question: &Question, selected: usize, columns: usize) -> Vec<String> {
        self.raw_question(question, selected, columns)
            .iter()
            .map(|line| self.finish(line))
            .collect()
    }

    /// A question once answered, on one line.
    pub(crate) fn answered(&self, question: &Question, picked: usize) -> String {
        self.finish(&self.raw_answered(question, picked))
    }

    /// The named manifests.
    pub(crate) fn manifests(&self, list: &ManifestList) -> String {
        self.finish(&self.raw_manifests(list))
    }

    /// The sessions that can be resumed.
    pub(crate) fn sessions(&self, list: &SessionList) -> String {
        self.finish(&self.raw_sessions(list))
    }

    /// A component, as `aw inspect` shows it.
    pub(crate) fn inspection(&self, report: &Inspection) -> String {
        self.finish(&self.raw_inspection(report))
    }

    /// `text` with every `` `name` `` styled as a name.
    fn names(&self, text: &str) -> String {
        if !self.style.color {
            return text.to_string();
        }
        let mut out = String::new();
        for (index, part) in text.split('`').enumerate() {
            if index > 0 {
                out.push('`');
            }
            if index % 2 == 1 && text.matches('`').count().is_multiple_of(2) {
                out.push_str(&self.paint(part, Paint::Name));
            } else {
                out.push_str(part);
            }
        }
        out
    }

    fn raw_suggestion(&self, text: &str, key: &str) -> String {
        format!(
            "{}  {}",
            self.paint(text, Paint::Dim),
            self.paint(&format!("{}{key}", self.symbol("⇥ ", "")), Paint::Dim)
        )
    }

    fn symbol(&self, unicode: &'static str, ascii: &'static str) -> &'static str {
        if self.style.unicode { unicode } else { ascii }
    }

    fn raw_report(&self, report: &Report, verbose: bool) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{}{} {}",
            self.paint(&format!("error[{}]", report.code), Paint::Error),
            self.paint(":", Paint::Bold),
            self.names(&report.message)
        );
        let gutter = report
            .location
            .as_ref()
            .and_then(|location| location.excerpt.last())
            .map_or(1, |(line, _)| line.to_string().len());
        if let Some(location) = &report.location {
            let _ = writeln!(
                out,
                "{:gutter$}{} {}:{}:{}",
                "",
                self.paint("-->", Paint::Dim),
                location.path,
                location.line,
                location.column
            );
            if !location.excerpt.is_empty() {
                let bar = self.paint("|", Paint::Dim);
                let _ = writeln!(out, "{:gutter$} {bar}", "");
                for (number, text) in &location.excerpt {
                    let number = self.paint(&format!("{number:>gutter$}"), Paint::Dim);
                    let _ = writeln!(out, "{number} {bar} {text}");
                }
                let _ = writeln!(out, "{:gutter$} {bar}", "");
            }
        }
        if let Some(help) = &report.help {
            let mut lines = help.lines();
            let _ = writeln!(
                out,
                "{} {}",
                self.paint("help:", Paint::Bold),
                self.names(lines.next().unwrap_or_default())
            );
            for line in lines {
                let _ = writeln!(out, "      {line}");
            }
        }
        if verbose {
            for cause in &report.causes {
                for line in cause.lines() {
                    let _ = writeln!(out, "  {}", self.paint(line, Paint::Dim));
                }
            }
        }
        out
    }

    fn raw_status(&self, status: &Status) -> String {
        let mut parts = Vec::new();
        if let Some(subject) = &status.subject {
            parts.push(self.paint(subject, Paint::Name));
        }
        parts.push(status.text.clone());
        if let Some(detail) = &status.detail {
            parts.push(self.paint(detail, Paint::Dim));
        }
        let line = parts.join("  ");
        match status.kind {
            StatusKind::Working | StatusKind::Transfer { .. } | StatusKind::Progress => format!("  {line}\n"),
            StatusKind::Done if self.style.terminal => {
                format!("{} {line}\n", self.paint(self.symbol("✓", "+"), Paint::Success))
            }
            StatusKind::Done => format!("{line}\n"),
            StatusKind::Failed if self.style.terminal => {
                format!("{} {line}\n", self.paint(self.symbol("✗", "x"), Paint::Error))
            }
            StatusKind::Failed => format!("failed: {line}\n"),
            StatusKind::Reloaded if self.style.terminal => {
                format!("{} {line}\n", self.paint(self.symbol("↻", "~"), Paint::Name))
            }
            StatusKind::Reloaded => format!("{line}\n"),
            StatusKind::Forked if self.style.terminal => {
                format!(
                    "{}\n",
                    self.paint(&format!("{} {line}", self.symbol("⑂", "Y")), Paint::Dim)
                )
            }
            StatusKind::Forked => format!("{line}\n"),
            StatusKind::Plain => format!("{}\n\n", status.text),
            StatusKind::Info => {
                let plain: Vec<_> = [Some(status.text.as_str()), status.detail.as_deref()]
                    .into_iter()
                    .flatten()
                    .collect();
                format!("{}\n", self.paint(&plain.join(" "), Paint::Dim))
            }
        }
    }

    fn raw_row(&self, status: &Status, subject_width: usize, tick: usize, width: usize) -> String {
        const UNICODE: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        const ASCII: [&str; 4] = ["|", "/", "-", "\\"];
        const BAR: u64 = 20;
        let spinner = if self.style.unicode {
            UNICODE[tick % UNICODE.len()]
        } else {
            ASCII[tick % ASCII.len()]
        };
        let subject = status.subject.as_deref().unwrap_or_default();
        let mut parts = vec![
            ("  ".to_string(), None),
            (format!("{subject:subject_width$}"), Some(Paint::Name)),
            ("  ".to_string(), None),
        ];
        match status.kind {
            StatusKind::Transfer {
                received,
                size: Some(size),
            } if size > 0 => {
                let filled = usize::try_from(received.min(size) * BAR / size).unwrap_or(0);
                let empty = usize::try_from(BAR).unwrap_or(0) - filled;
                parts.push((self.symbol("━", "#").repeat(filled), None));
                parts.push((self.symbol("─", "-").repeat(empty), Some(Paint::Dim)));
                parts.push((format!("  {}", status.text), None));
            }
            _ => parts.push((format!("{} ", status.text), None)),
        }
        if !matches!(status.kind, StatusKind::Transfer { size: Some(_), .. }) {
            parts.push((spinner.to_string(), Some(Paint::Dim)));
        }
        if let Some(detail) = &status.detail {
            parts.push(("  ".to_string(), None));
            parts.push((detail.clone(), Some(Paint::Dim)));
        }
        let mut room = width;
        let mut row = String::new();
        for (text, paint) in parts {
            let cut: String = text.chars().take(room).collect();
            room -= cut.chars().count();
            row.push_str(&match paint {
                Some(paint) => self.paint(&cut, paint),
                None => cut,
            });
        }
        row.push('\n');
        row
    }

    fn raw_log(&self, level: LogLevel, source: &str, message: &str) -> String {
        let label = match level {
            LogLevel::Error => self.paint("error:", Paint::Error),
            LogLevel::Warn => self.paint("warning:", Paint::Warning),
            other => self.paint(&format!("{}:", other.as_str()), Paint::Dim),
        };
        format!("{label} {}: {message}\n", self.paint(source, Paint::Name))
    }

    fn raw_check(&self, report: &CheckReport) -> String {
        let name_width = report.hooks.iter().map(|hook| hook.name.len()).max().unwrap_or(0);
        let kind_width = report.hooks.iter().map(|hook| hook.kind.len()).max().unwrap_or(0);
        let mut out = String::new();
        for hook in &report.hooks {
            let name = self.paint(&format!("{:name_width$}", hook.name), Paint::Name);
            let plugin = hook
                .plugin
                .as_ref()
                .map(|plugin| format!("  {}", self.paint(&format!("(plugin {plugin})"), Paint::Dim)))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "{name}  {:kind_width$}  {}{plugin}",
                hook.kind,
                self.paint(&hook.digest_label(), Paint::Dim)
            );
            let indent = name_width + kind_width + 2;
            for grant in &hook.grants {
                let _ = writeln!(out, "{:indent$}  {grant}", "");
            }
            for line in hook.ungranted_lines() {
                let _ = writeln!(out, "{:indent$}  {}", "", self.paint(&line, Paint::Warning));
            }
            for setting in &hook.settings {
                let _ = writeln!(out, "{:indent$}  {}", "", self.paint(setting, Paint::Dim));
            }
            for reference in &hook.references {
                let _ = writeln!(out, "{:indent$}  {}", "", self.paint(reference, Paint::Dim));
            }
        }
        out
    }
}

impl Painter {
    fn raw_warning(&self, text: &str) -> String {
        format!("{} {}\n", self.paint("warning:", Paint::Warning), self.names(text))
    }

    fn raw_approval(&self, request: &ApprovalRequest) -> String {
        let mut out = format!(
            "{} {}\n",
            self.paint("?", Paint::Warning),
            self.paint(&request.title, Paint::Bold)
        );
        for change in &request.changes {
            if change.widening {
                out.push_str(&format!(
                    "  {} {}\n",
                    self.paint(self.symbol("▲", "+"), Paint::Warning),
                    change.text
                ));
            } else {
                out.push_str(&format!("    {}\n", self.paint(&change.text, Paint::Dim)));
            }
        }
        if !request.diff.is_empty() {
            out.push('\n');
            for line in request.diff.lines() {
                let paint = if line.starts_with("+++") || line.starts_with("---") {
                    Paint::Bold
                } else if line.starts_with("@@") {
                    Paint::Dim
                } else if line.starts_with('-') {
                    Paint::Error
                } else if line.starts_with('+') {
                    Paint::Success
                } else {
                    out.push_str(&format!("{line}\n"));
                    continue;
                };
                out.push_str(&format!("{}\n", self.paint(line, paint)));
            }
        }
        out.push('\n');
        out.push_str(&self.raw_approval_question(request));
        out
    }

    fn raw_approval_question(&self, request: &ApprovalRequest) -> String {
        format!(
            "{} {}  {}  ",
            self.paint("?", Paint::Warning),
            request.question,
            self.paint("[y/N]", Paint::Dim)
        )
    }

    fn raw_question(&self, question: &Question, selected: usize, columns: usize) -> Vec<String> {
        let prompt = format!(
            "{} {}",
            self.paint("?", Paint::Success),
            self.paint(&question.text, Paint::Bold)
        );
        let indent = question.text.chars().count() + 4;
        let width = question
            .options
            .iter()
            .map(|answer| answer.label.chars().count())
            .max()
            .unwrap_or(0);
        let answers = question
            .options
            .iter()
            .map(|answer| 2 + width + answer.note.as_ref().map_or(0, |note| note.chars().count() + 4))
            .max()
            .unwrap_or(0);
        let above = indent + answers > columns;
        let indent = if above { 2 } else { indent };
        let first = if above { None } else { Some(format!("{prompt}  ")) };
        above
            .then_some(prompt)
            .into_iter()
            .chain(question.options.iter().enumerate().map(|(index, answer)| {
                let lead = first
                    .clone()
                    .filter(|_| index == 0)
                    .unwrap_or_else(|| " ".repeat(indent));
                let marker = if index == selected {
                    self.symbol("›", ">")
                } else {
                    " "
                };
                let label = format!("{:width$}", answer.label);
                let label = if index == selected {
                    self.paint(&label, Paint::Name)
                } else {
                    label
                };
                let note = answer
                    .note
                    .as_ref()
                    .map(|note| format!("  {}", self.paint(&format!("({note})"), Paint::Dim)))
                    .unwrap_or_default();
                format!("{lead}{marker} {label}{note}").trim_end().to_string()
            }))
            .collect()
    }

    fn raw_answered(&self, question: &Question, picked: usize) -> String {
        let answer = question.options.get(picked).map_or("", |answer| answer.label.as_str());
        format!(
            "{} {} {} {}\n",
            self.paint("?", Paint::Success),
            self.paint(&question.text, Paint::Bold),
            self.symbol("›", ">"),
            self.paint(answer, Paint::Name)
        )
    }

    fn raw_manifests(&self, list: &ManifestList) -> String {
        let width = list
            .manifests
            .iter()
            .map(|manifest| manifest.name.len())
            .max()
            .unwrap_or(0);
        list.manifests
            .iter()
            .map(|manifest| {
                let mut line = format!(
                    "{}  {}",
                    self.paint(&format!("{:width$}", manifest.name), Paint::Name),
                    self.paint(&manifest.path, Paint::Dim)
                );
                if let Some(source) = &manifest.forked_from {
                    line.push_str("  ");
                    line.push_str(&self.paint(&format!("forked from {source}"), Paint::Dim));
                }
                line.push('\n');
                line
            })
            .collect()
    }

    fn raw_sessions(&self, list: &SessionList) -> String {
        let width = |text: fn(&ListedSession) -> &String| {
            list.sessions
                .iter()
                .map(|session| text(session).chars().count())
                .max()
                .unwrap_or(0)
        };
        let (manifest, directory) = (width(|session| &session.manifest), width(|session| &session.directory));
        list.sessions
            .iter()
            .map(|session| {
                let mut line = format!(
                    "{}  {:manifest$}  {}  {}",
                    self.paint(&session.id, Paint::Name),
                    session.manifest,
                    self.paint(&format!("{:directory$}", session.directory), Paint::Dim),
                    self.paint(&session.last_used_text(), Paint::Dim)
                );
                if session.in_use {
                    line.push_str("  in use");
                }
                line.push('\n');
                line
            })
            .collect()
    }

    fn raw_inspection(&self, report: &Inspection) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{}", self.paint(&report.path, Paint::Name));
        let field = |out: &mut String, label: &str, value: &str| {
            let _ = writeln!(out, "  {:9}  {value}", self.paint(label, Paint::Dim));
        };
        for (label, value) in report.fields() {
            field(&mut out, label, &value);
        }
        if let Some(tools) = report.tools.as_ref().filter(|tools| !tools.is_empty()) {
            let _ = writeln!(out, "  {}", self.paint(Inspection::TOOLS, Paint::Dim));
            let width = tools.iter().map(|tool| tool.name.len()).max().unwrap_or(0);
            for tool in tools {
                let _ = writeln!(
                    out,
                    "    {}  {}",
                    self.paint(&format!("{:width$}", tool.name), Paint::Name),
                    tool.description
                );
            }
        }
        if !report.settings.is_empty() {
            let _ = writeln!(out, "  {}", self.paint(Inspection::SETTINGS, Paint::Dim));
            for setting in &report.settings {
                let _ = writeln!(out, "    {}", setting.line());
            }
        }
        if let Some(config) = report.config.as_ref().filter(|config| !config.is_empty()) {
            let _ = writeln!(out, "  {}", self.paint(Inspection::CONFIG, Paint::Dim));
            for key in config {
                let _ = writeln!(out, "    {}", key.line());
                if let Some(example) = key.example_line() {
                    let _ = writeln!(out, "      {}", self.paint(&example, Paint::Dim));
                }
            }
        }
        let _ = writeln!(out, "  {}", self.paint(Inspection::IMPORTS, Paint::Dim));
        for import in &report.imports {
            let _ = writeln!(out, "    {import}");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use aw_command::ReportLocation;

    use super::*;

    fn painter(color: bool) -> Painter {
        Painter::new(OutputStyle {
            color,
            terminal: color,
            unicode: true,
        })
    }

    fn denial() -> Report {
        Report {
            code: "AW0213",
            message: "hook `anthropic` was denied network access to api.anthropic.com:443".into(),
            location: Some(ReportLocation {
                path: "~/.aw/manifests/default.toml".into(),
                line: 14,
                column: 1,
                excerpt: vec![(14, "[[hook]]".into()), (15, "name = \"anthropic\"".into())],
            }),
            help: Some(
                "grant it in the hook's permissions:\npermissions = { http = [\"api.anthropic.com:443\"] }".into(),
            ),
            causes: vec!["the cause".into()],
        }
    }

    #[test]
    fn text_from_elsewhere_cannot_act_on_the_terminal() {
        let painter = painter(true);
        let text = painter.log(LogLevel::Warn, "hook\u{1b}]0;title\u{7}", "a\u{1b}[2Jb\u{202e}c\rd");
        assert!(!text.contains("\u{1b}]") && !text.contains("\u{1b}[2J"), "{text:?}");
        assert!(text.contains("\\u{1b}]0;title\\u{7}"), "{text:?}");
        assert!(text.contains("a\\u{1b}[2Jb\\u{202e}c\\u{d}d"), "{text:?}");
        // The painter's own colours are still codes.
        assert!(text.starts_with("\x1b[1;33mwarning:\x1b[0m"), "{text:?}");
        let warning = painter.warning("`x\u{1b}[31m` asks");
        assert!(warning.contains("`\x1b[36mx\\u{1b}[31m\x1b[0m`"), "{warning:?}");
    }

    #[test]
    fn errors_render_in_the_cli_md_shape() {
        assert_eq!(
            painter(false).report(&denial(), false),
            "error[AW0213]: hook `anthropic` was denied network access to api.anthropic.com:443
  --> ~/.aw/manifests/default.toml:14:1
   |
14 | [[hook]]
15 | name = \"anthropic\"
   |
help: grant it in the hook's permissions:
      permissions = { http = [\"api.anthropic.com:443\"] }
"
        );
    }

    #[test]
    fn verbose_errors_show_causes() {
        assert!(painter(false).report(&denial(), true).ends_with("  the cause\n"));
    }

    #[test]
    fn colour_marks_errors_and_names() {
        let text = painter(true).report(&denial(), false);
        assert!(text.starts_with("\x1b[1;31merror[AW0213]\x1b[0m"));
        assert!(text.contains("`\x1b[36manthropic\x1b[0m`"));
    }

    #[test]
    fn a_fork_is_one_dim_line() {
        let forked = Status {
            kind: StatusKind::Forked,
            subject: None,
            text: "forked aw.toml as proj-fork-1; this session's changes go there".into(),
            detail: None,
        };
        let line = "forked aw.toml as proj-fork-1; this session's changes go there";
        assert_eq!(painter(true).status(&forked), format!("\x1b[2m⑂ {line}\x1b[0m\n"));
        assert_eq!(painter(false).status(&forked), format!("{line}\n"));
        let ascii = Painter::new(OutputStyle {
            color: false,
            terminal: true,
            unicode: false,
        });
        assert_eq!(ascii.status(&forked), format!("Y {line}\n"));
    }

    #[test]
    fn listed_forks_say_what_they_were_forked_from() {
        let listed = |name: &str, forked_from: Option<&str>| aw_command::ListedManifest {
            name: name.into(),
            path: format!("~/.aw/manifests/{name}.toml"),
            forked_from: forked_from.map(str::to_string),
        };
        let list = ManifestList {
            dir: "~/.aw/manifests".into(),
            manifests: vec![listed("work", None), listed("proj-fork-1", Some("~/src/proj/aw.toml"))],
        };
        assert_eq!(
            painter(false).manifests(&list),
            "work         ~/.aw/manifests/work.toml\n\
             proj-fork-1  ~/.aw/manifests/proj-fork-1.toml  forked from ~/src/proj/aw.toml\n"
        );
        assert!(
            painter(true)
                .manifests(&list)
                .ends_with("  \x1b[2mforked from ~/src/proj/aw.toml\x1b[0m\n")
        );
    }

    #[test]
    fn status_lines() {
        let done = Status {
            kind: StatusKind::Done,
            subject: None,
            text: "Ready  2 compiled".into(),
            detail: Some("2.4s".into()),
        };
        assert_eq!(painter(false).status(&done), "Ready  2 compiled  2.4s\n");
        let terminal = Painter::new(OutputStyle {
            color: false,
            terminal: true,
            unicode: false,
        });
        assert_eq!(terminal.status(&done), "+ Ready  2 compiled  2.4s\n");
        let working = Status {
            kind: StatusKind::Working,
            subject: Some("tools".into()),
            text: "compiling".into(),
            detail: None,
        };
        assert_eq!(painter(false).row(&working, 7, 1, 80), "  tools    compiling ⠙\n");
        assert_eq!(painter(false).row(&working, 7, 1, 12), "  tools    c\n");
        let transfer = Status {
            kind: StatusKind::Transfer {
                received: 2_100_000,
                size: Some(2_400_000),
            },
            subject: Some("aw:model-anthropic@0.2".into()),
            text: "2.1/2.4 MB".into(),
            detail: Some("6.3 MB/s".into()),
        };
        assert_eq!(
            painter(false).row(&transfer, 22, 0, 80),
            "  aw:model-anthropic@0.2  ━━━━━━━━━━━━━━━━━───  2.1/2.4 MB  6.3 MB/s\n"
        );
        let retrying = Status {
            kind: StatusKind::Working,
            subject: Some("aw:tools-fs@0.2".into()),
            text: "fetching".into(),
            detail: Some("retrying (2/3)".into()),
        };
        assert_eq!(
            painter(false).row(&retrying, 15, 0, 80),
            "  aw:tools-fs@0.2  fetching ⠋  retrying (2/3)\n"
        );
        assert_eq!(
            painter(true).row(&retrying, 15, 0, 80),
            "  \x1b[36maw:tools-fs@0.2\x1b[0m  fetching \x1b[2m⠋\x1b[0m  \x1b[2mretrying (2/3)\x1b[0m\n"
        );
        let ascii = Painter::new(OutputStyle {
            color: false,
            terminal: true,
            unicode: false,
        });
        assert_eq!(
            ascii.row(&transfer, 22, 0, 80),
            "  aw:model-anthropic@0.2  #################---  2.1/2.4 MB  6.3 MB/s\n"
        );
    }
}
