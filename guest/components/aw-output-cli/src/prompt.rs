//! Interactive questions, including the local expand key on approvals.

use aw::Question;
use aw::display::{CallView, Limits, escape};
use aw::terminal::{self, Key, TerminalError};

use crate::style::Style;

pub async fn ask(style: Style, interactive: bool, question: &Question) -> aw::Result<String> {
    if is_picker(question) {
        return pick(style, interactive, question).await;
    }
    let mut expand = None;
    if interactive {
        let (text, more) = question_line(style, question);
        terminal::write_status(&text).await?;
        expand = more;
    }
    loop {
        let chosen = match terminal::read_key().await {
            Ok(Key::Char(c)) => {
                let pressed = c.to_lowercase().to_string();
                if pressed == "e"
                    && let Some(view) = expand.take()
                {
                    terminal::write_status(&expanded(style, question, &view)).await?;
                    continue;
                }
                question.choices.iter().find(|choice| choice.key == pressed)
            }
            Ok(Key::Enter | Key::Escape) | Err(TerminalError::Interrupted) => default_choice(question),
            Ok(_) => None,
            Err(error) => return Err(error.into()),
        };
        let Some(choice) = chosen else { continue };
        if question.needs_confirm(&choice.key) {
            // An answer that reaches past this question takes Enter too, so
            // a key typed ahead for something else cannot give it.
            if interactive {
                terminal::write_status(&confirm_line(style, choice)).await?;
            }
            match terminal::read_key().await {
                Ok(Key::Enter) => {
                    terminal::write_status("\n").await?;
                    return Ok(choice.key.clone());
                }
                // Ctrl-C stops the turn: it takes the default, as at the
                // question itself.
                Err(TerminalError::Interrupted) => {
                    if let Some(default) = default_choice(question) {
                        terminal::write_status(&format!(" {}\n", style.dim(&default.label))).await?;
                        return Ok(default.key.clone());
                    }
                }
                Ok(_) => {}
                Err(error) => return Err(error.into()),
            }
            if interactive {
                let mut again = style.dim(" not confirmed\n");
                choices(&mut again, style, question);
                terminal::write_status(&again).await?;
            }
            continue;
        }
        terminal::write_status(&format!(" {}\n", style.dim(&choice.label))).await?;
        return Ok(choice.key.clone());
    }
}

fn default_choice(question: &Question) -> Option<&aw::Choice> {
    question
        .default_key
        .as_ref()
        .and_then(|key| question.choices.iter().find(|choice| &choice.key == key))
}

/// What follows the choices when the user pressed a key that needs Enter.
/// It names the key, not the label: the label is already on the line.
fn confirm_line(style: Style, choice: &aw::Choice) -> String {
    format!(
        " {}{}",
        style.dim(&choice.key),
        style.bold(": press Enter to confirm, any other key to go back")
    )
}

/// A gate includes fallback arguments in its text for other prompt hooks.
/// Render them just once here, with the terminal's own symbol settings.
fn question_line(style: Style, question: &Question) -> (String, Option<CallView>) {
    let mut text = format!("{} ", style.bold(&style.cyan("?")));
    let mut expand = None;
    if let Some(call) = question.tool_call() {
        let view = CallView::new(&call);
        let limits = Limits::PROMPT.unicode(style.unicode);
        text.push_str(question.text.lines().next().unwrap_or_default());
        if let Some(source) = &question.source {
            text.push_str(&style.dim(&format!(" (from {})", escape(source))));
        }
        arguments(&mut text, view.lines(&limits));
        if view.is_cut(&limits)
            && !question
                .choices
                .iter()
                .any(|choice| choice.key.eq_ignore_ascii_case("e"))
        {
            expand = Some(view);
        }
    } else {
        text.push_str(&question.text);
    }
    choices(&mut text, style, question);
    if expand.is_some() {
        text.push_str(&style.dim("  [e] show all"));
    }
    (text, expand)
}

fn expanded(style: Style, question: &Question, view: &CallView) -> String {
    let mut text = String::new();
    arguments(&mut text, view.full());
    choices(&mut text, style, question);
    text
}

fn arguments(text: &mut String, lines: Vec<String>) {
    if !lines.is_empty() {
        for line in lines {
            text.push_str("\n    ");
            text.push_str(&line);
        }
        text.push('\n');
    }
}

fn choices(text: &mut String, style: Style, question: &Question) {
    for choice in &question.choices {
        let label = format!("[{}] {}", choice.key, choice.label);
        let label = if question.default_key.as_ref() == Some(&choice.key) {
            style.bold(&label)
        } else {
            style.dim(&label)
        };
        text.push_str("  ");
        text.push_str(&label);
    }
}

/// Whether the question needs a picker: its answers are not single keys,
/// such as a list of models.
fn is_picker(question: &Question) -> bool {
    question.choices.iter().any(|choice| choice.key.chars().count() != 1)
}

/// Asks with a picker on one line: the arrows and Tab move between the
/// answers, Enter takes one and Escape takes none. It starts on the
/// default, which is the current value when a setting is picked.
async fn pick(style: Style, interactive: bool, question: &Question) -> aw::Result<String> {
    let start = question
        .default_key
        .as_ref()
        .and_then(|key| question.choices.iter().position(|choice| &choice.key == key))
        .unwrap_or(0);
    if !interactive || question.choices.is_empty() {
        return question
            .choices
            .get(start)
            .map(|choice| choice.key.clone())
            .ok_or(aw::Error::Unsupported);
    }
    let mut at = start;
    loop {
        terminal::write_status(&picker_line(style, question, at)).await?;
        let count = question.choices.len();
        match terminal::read_key().await {
            Ok(Key::Down | Key::Right | Key::Tab) => at = (at + 1) % count,
            Ok(Key::Up | Key::Left) => at = (at + count - 1) % count,
            Ok(key) if key.is_named("back-tab") => at = (at + count - 1) % count,
            Ok(Key::Enter) => {
                let choice = &question.choices[at];
                terminal::write_status(&format!(
                    "\r\x1b[2K{} {}  {}\n",
                    style.bold(&style.cyan("?")),
                    question.text,
                    style.dim(&choice.label)
                ))
                .await?;
                return Ok(choice.key.clone());
            }
            Ok(Key::Escape) | Err(TerminalError::Interrupted) => {
                terminal::write_status(&format!(
                    "\r\x1b[2K{} {}  {}\n",
                    style.bold(&style.cyan("?")),
                    question.text,
                    style.dim("cancelled")
                ))
                .await?;
                return Err(aw::Error::InvalidInput("nothing was chosen".to_string()));
            }
            Ok(_) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// `? <question>  ‹ label ›  2/5  ↑↓ enter`, redrawn in place.
fn picker_line(style: Style, question: &Question, at: usize) -> String {
    let choice = &question.choices[at];
    let (left, right, keys) = if style.unicode {
        ("‹", "›", "↑↓ enter")
    } else {
        ("<", ">", "up/down enter")
    };
    format!(
        "\r\x1b[2K{} {}  {} {} {}  {}",
        style.bold(&style.cyan("?")),
        question.text,
        style.dim(left),
        style.bold(&choice.label),
        style.dim(right),
        style.dim(&format!("{}/{}  {keys}", at + 1, question.choices.len()))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_word_answers_get_a_picker() {
        let models = Question::new("The model to use")
            .choice("claude-opus-5-5", "Claude Opus 5.5 (current)")
            .choice("claude-sonnet-5-5", "Claude Sonnet 5.5")
            .default_choice("claude-opus-5-5");
        assert!(is_picker(&models));
        assert!(!is_picker(&Question::new("Allow?").choice("y", "yes")));
        let plain = Style {
            color: false,
            unicode: false,
        };
        assert_eq!(
            picker_line(plain, &models, 1),
            "\r\x1b[2K? The model to use  < Claude Sonnet 5.5 >  2/2  up/down enter"
        );
    }

    #[test]
    fn questions_show_their_choices() {
        let question = Question::new("Allow write_file a.txt?")
            .choice("y", "yes")
            .choice("n", "no")
            .default_choice("n");
        let plain = Style {
            color: false,
            unicode: true,
        };
        assert_eq!(
            question_line(plain, &question).0,
            "? Allow write_file a.txt?  [y] yes  [n] no"
        );
        let rich = Style {
            color: true,
            unicode: true,
        };
        assert!(question_line(rich, &question).0.contains("\x1b[1m[n] no\x1b[0m"));
    }

    #[test]
    fn a_choice_that_needs_enter_says_so() {
        let question = Question::new("Allow shell?")
            .choice("y", "yes")
            .choice("a", "always, every shell call this session")
            .confirm_choice("a");
        assert!(question.needs_confirm("a"));
        assert!(!question.needs_confirm("y"));
        assert_eq!(
            confirm_line(PLAIN, &question.choices[1]),
            " a: press Enter to confirm, any other key to go back"
        );
        assert_eq!(default_choice(&question), None);
        let question = question.choice("n", "no").default_choice("n");
        assert_eq!(default_choice(&question).map(|choice| choice.key.as_str()), Some("n"));
    }

    const PLAIN: Style = Style {
        color: false,
        unicode: true,
    };

    fn approval(name: &str, args: &str) -> Question {
        let call = aw::ToolCall::new("c", name, args);
        Question::new(format!("Allow {name}?\n  fallback"))
            .choice("y", "yes")
            .choice("n", "no")
            .default_choice("n")
            .with_tool_call(&call)
    }

    #[test]
    fn approvals_replace_fallback_text_with_indented_arguments() {
        for (name, args, expected) in [
            ("list", "{}", "? Allow list?  [y] yes  [n] no"),
            (
                "read",
                r#"{"path":"a","start":3}"#,
                "? Allow read?\n    path = \"a\"\n    start = 3\n  [y] yes  [n] no",
            ),
            (
                "gh",
                r#"{"args":["issue","two words",""]}"#,
                "? Allow gh?\n    gh issue 'two words' ''\n  [y] yes  [n] no",
            ),
            (
                "shell",
                r#"{"command":"cargo test"}"#,
                "? Allow shell?\n    cargo test\n  [y] yes  [n] no",
            ),
            (
                "shell",
                r#"{"command":"ls\necho hi"}"#,
                "? Allow shell?\n    | ls\n    | echo hi\n  [y] yes  [n] no",
            ),
        ] {
            let (text, expand) = question_line(PLAIN, &approval(name, args));
            assert_eq!(text, expected);
            assert_eq!(expand, None);
        }
    }

    #[test]
    fn approvals_show_the_origin_and_escape_controls() {
        let question = approval("read", r#"{"path":"\u001b[2K\r\n[y]"}"#).source("ctx\u{1b}[31m");
        let (text, _) = question_line(PLAIN, &question);
        assert_eq!(
            text,
            "? Allow read? (from ctx\\e[31m)\n    path = \"\\e[2K\\r\\n[y]\"\n  [y] yes  [n] no"
        );
    }

    #[test]
    fn expand_repeats_only_arguments_and_original_choices() {
        let body = "x".repeat(500);
        let question = approval("write", &format!(r#"{{"content":"{body}\u001b[2K"}}"#));
        let style = Style {
            unicode: false,
            ..PLAIN
        };
        let (text, view) = question_line(style, &question);
        assert!(text.ends_with("...\" (504 bytes, truncated)\n  [y] yes  [n] no  [e] show all"));
        assert!(!text.contains(&body));
        assert_eq!(
            expanded(style, &question, &view.unwrap()),
            format!("\n    content = \"{body}\\e[2K\"\n  [y] yes  [n] no")
        );
        assert_eq!(question.default_key.as_deref(), Some("n"));
        assert_eq!(question.choices.len(), 2);

        let (text, expand) = question_line(PLAIN, &question.choice("e", "edit"));
        assert_eq!(expand, None);
        assert!(text.ends_with("[e] edit"));
        assert!(!text.contains("show all"));
    }
}
