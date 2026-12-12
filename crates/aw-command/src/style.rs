//! How output may be decorated: colour and Unicode symbols.

use std::str::FromStr;

use aw_data::{ProcessEnv, vars};

use crate::catalogue::COLOR_CHOICES;
use crate::usage::UsageError;

/// The `--color` setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColorChoice {
    /// Colour when the stream is a terminal, unless the environment says
    /// otherwise.
    #[default]
    Auto,
    /// Always colour.
    Always,
    /// Never colour.
    Never,
}

impl FromStr for ColorChoice {
    type Err = UsageError;

    fn from_str(value: &str) -> Result<Self, UsageError> {
        match value {
            "auto" => Ok(ColorChoice::Auto),
            "always" => Ok(ColorChoice::Always),
            "never" => Ok(ColorChoice::Never),
            other => Err(UsageError::InvalidChoice {
                what: "--color".to_string(),
                value: other.to_string(),
                choices: COLOR_CHOICES,
            }),
        }
    }
}

/// How to decorate one output stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputStyle {
    /// Whether to use colour.
    pub color: bool,
    /// Whether the stream is a terminal: spinners and live updates are
    /// allowed only then.
    pub terminal: bool,
    /// Whether to use Unicode symbols rather than their ASCII fallbacks.
    pub unicode: bool,
}

impl OutputStyle {
    /// The style of an error shown before the command line could be read:
    /// `--color`'s default.
    pub fn for_errors(env: &ProcessEnv, terminal: bool) -> Self {
        Self::resolve(ColorChoice::default(), env, terminal)
    }

    /// Decides the style of a stream: `--color`, then `NO_COLOR` (disables),
    /// then `CLICOLOR_FORCE` (enables), then whether it is a terminal.
    /// Unicode is used unless the locale says otherwise.
    pub fn resolve(choice: ColorChoice, env: &ProcessEnv, terminal: bool) -> Self {
        let color = match choice {
            ColorChoice::Always => true,
            ColorChoice::Never => false,
            ColorChoice::Auto if env.var(vars::NO_COLOR).is_some() => false,
            ColorChoice::Auto if env.var(vars::CLICOLOR_FORCE).is_some_and(|value| value != "0") => true,
            ColorChoice::Auto => terminal && env.var(vars::TERM) != Some("dumb"),
        };
        Self {
            color,
            terminal,
            unicode: unicode(env),
        }
    }
}

/// Whether the locale allows Unicode: the first of `LC_ALL`, `LC_CTYPE` and
/// `LANG` that is set must not be the plain C/POSIX locale.
fn unicode(env: &ProcessEnv) -> bool {
    let locale = [vars::LC_ALL, vars::LC_CTYPE, vars::LANG]
        .into_iter()
        .find_map(|name| env.var(name));
    match locale {
        Some(locale) => {
            let locale = locale.to_ascii_lowercase();
            locale.contains("utf-8") || locale.contains("utf8") || !(locale == "c" || locale == "posix")
        }
        None => !cfg!(unix),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(vars: &[(&str, &str)]) -> ProcessEnv {
        vars.iter()
            .fold(ProcessEnv::new("/"), |env, (name, value)| env.with_var(*name, *value))
    }

    #[test]
    fn color_precedence() {
        let color = |choice, vars: &[(&str, &str)], terminal| OutputStyle::resolve(choice, &env(vars), terminal).color;
        assert!(color(ColorChoice::Auto, &[], true));
        assert!(!color(ColorChoice::Auto, &[], false));
        assert!(!color(ColorChoice::Auto, &[("NO_COLOR", "1")], true));
        assert!(color(ColorChoice::Auto, &[("CLICOLOR_FORCE", "1")], false));
        assert!(!color(
            ColorChoice::Auto,
            &[("NO_COLOR", "1"), ("CLICOLOR_FORCE", "1")],
            true
        ));
        assert!(!color(ColorChoice::Auto, &[("CLICOLOR_FORCE", "0")], false));
        assert!(!color(ColorChoice::Auto, &[("TERM", "dumb")], true));
        assert!(color(ColorChoice::Always, &[("NO_COLOR", "1")], false));
        assert!(!color(ColorChoice::Never, &[("CLICOLOR_FORCE", "1")], true));
    }

    #[test]
    fn unicode_follows_the_locale() {
        let unicode = |vars: &[(&str, &str)]| OutputStyle::resolve(ColorChoice::Auto, &env(vars), true).unicode;
        assert!(unicode(&[("LANG", "en_US.UTF-8")]));
        assert!(!unicode(&[("LANG", "C")]));
        assert!(!unicode(&[("LC_ALL", "POSIX"), ("LANG", "en_US.UTF-8")]));
        assert!(unicode(&[("LC_ALL", "C.UTF-8")]));
    }

    #[test]
    fn color_values() {
        assert_eq!("never".parse::<ColorChoice>().unwrap(), ColorChoice::Never);
        let error = "sometimes".parse::<ColorChoice>().unwrap_err();
        assert_eq!(crate::AwError::from(error).code(), "AW0500");
    }
}
