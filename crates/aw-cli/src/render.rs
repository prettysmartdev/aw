//! Laying out and styling what commands report.

use std::fmt::Write as _;

use aw_command::{CheckReport, LogLevel, OutputStyle, Report, Status, StatusKind};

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
        format!("\x1b[{code}m{text}\x1b[0m")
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

    fn symbol(&self, unicode: &'static str, ascii: &'static str) -> &'static str {
        if self.style.unicode { unicode } else { ascii }
    }

    /// An error in the standard shape.
    pub(crate) fn report(&self, report: &Report, verbose: bool) -> String {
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

    /// A progress or summary line.
    pub(crate) fn status(&self, status: &Status) -> String {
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
            StatusKind::Working | StatusKind::Progress => format!("  {line}\n"),
            StatusKind::Done if self.style.terminal => {
                format!("{} {line}\n", self.paint(self.symbol("✓", "+"), Paint::Success))
            }
            StatusKind::Done => format!("{line}\n"),
            StatusKind::Info => {
                let plain: Vec<_> = [Some(status.text.as_str()), status.detail.as_deref()]
                    .into_iter()
                    .flatten()
                    .collect();
                format!("{}\n", self.paint(&plain.join(" "), Paint::Dim))
            }
        }
    }

    /// A row of the live block: a [`StatusKind::Working`] line with a
    /// spinner frame for `tick`.
    pub(crate) fn working(&self, status: &Status, tick: usize) -> String {
        const UNICODE: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        const ASCII: [&str; 4] = ["|", "/", "-", "\\"];
        let frame = if self.style.unicode {
            UNICODE[tick % UNICODE.len()]
        } else {
            ASCII[tick % ASCII.len()]
        };
        let subject = status
            .subject
            .as_deref()
            .map(|subject| self.paint(subject, Paint::Name));
        let parts: Vec<String> = subject
            .into_iter()
            .chain([status.text.clone(), self.paint(frame, Paint::Dim)])
            .collect();
        format!("  {}\n", parts.join("  "))
    }

    /// A log record from a hook.
    pub(crate) fn log(&self, level: LogLevel, source: &str, message: &str) -> String {
        let label = match level {
            LogLevel::Error => self.paint("error:", Paint::Error),
            LogLevel::Warn => self.paint("warning:", Paint::Warning),
            other => self.paint(&format!("{}:", other.as_str()), Paint::Dim),
        };
        format!("{label} {}: {message}\n", self.paint(source, Paint::Name))
    }

    /// The hooks of a checked manifest and their grants.
    pub(crate) fn check(&self, report: &CheckReport) -> String {
        let name_width = report.hooks.iter().map(|hook| hook.name.len()).max().unwrap_or(0);
        let kind_width = report.hooks.iter().map(|hook| hook.kind.len()).max().unwrap_or(0);
        let mut out = String::new();
        for hook in &report.hooks {
            let name = self.paint(&format!("{:name_width$}", hook.name), Paint::Name);
            let _ = writeln!(
                out,
                "{name}  {:kind_width$}  {}",
                hook.kind,
                self.paint(&format!("sha256:{}", hook.digest), Paint::Dim)
            );
            for grant in &hook.grants {
                let _ = writeln!(out, "{:width$}  {grant}", "", width = name_width + kind_width + 2);
            }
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
        assert_eq!(painter(false).working(&working, 1), "  tools  compiling  ⠙\n");
    }
}
