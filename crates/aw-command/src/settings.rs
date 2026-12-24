//! Component settings on the command line: the flags a manifest's hooks
//! add to `aw` and `aw run`, and the values given with them.

use std::collections::BTreeMap;

use aw_data::{Defaults, Lockfile, ProcessEnv, Reserved, ResolvedManifest, SettingType, Settings};
use aw_engine::{Builtin, Prepared};

use crate::catalogue::{CommandCatalogue, CommandId, FlagId, Invocation};
use crate::error::AwError;
use crate::target::ManifestTarget;
use crate::usage::UsageError;

/// A flag a hook of the selected manifest adds to `aw` and `aw run`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentFlag {
    /// The long name, without `--`.
    pub long: String,
    /// The placeholder for its value, as `<MODEL>`; none for a switch,
    /// which may still be given `=true` or `=false`.
    pub value_name: Option<String>,
    /// The values it takes, when they are a fixed set.
    pub choices: Vec<String>,
    /// One line of help: what the setting is.
    pub help: String,
    /// The hook that declares it.
    pub hook: String,
}

impl ComponentFlag {
    /// Whether it is a switch: `--flag` alone means `true`.
    pub fn is_switch(&self) -> bool {
        self.value_name.is_none()
    }
}

/// The flags and commands aw keeps for itself, which no setting may take:
/// every flag `aw` and `aw run` take, and the host's own slash commands.
pub(crate) fn reserved() -> Reserved {
    let catalogue = CommandCatalogue::get();
    let run = catalogue.command(CommandId::Run).map_or(&[][..], |spec| spec.flags);
    Reserved {
        flags: catalogue
            .global_flags
            .iter()
            .chain(run)
            .map(|flag| flag.long.to_string())
            .collect(),
        commands: Builtin::ALL.iter().map(|builtin| builtin.name().to_string()).collect(),
    }
}

/// The flags the hooks of the manifest `invocation` selects add, for
/// `aw` and `aw run`; none for other commands. Reads what it can without
/// fetching or compiling: see [`aw_engine::cached_metadata`].
pub fn component_flags(invocation: &Invocation, env: &ProcessEnv) -> Result<Vec<ComponentFlag>, AwError> {
    if invocation.command != CommandId::Run {
        return Ok(Vec::new());
    }
    let mut target = ManifestTarget::from_invocation(invocation, env)?;
    if let Some(wanted) = invocation.text(FlagId::Resume) {
        // A resumed session's manifest is its own.
        (_, target) = crate::resume::find(wanted, &target, env, &Defaults::builtin(env))?;
    }
    let manifest = target.resolve(env)?;
    flags_of(&manifest)
}

/// The flags the hooks of `manifest` add.
pub(crate) fn flags_of(manifest: &ResolvedManifest) -> Result<Vec<ComponentFlag>, AwError> {
    let lock = Lockfile::load(&manifest.lock_path())?;
    let metadata = aw_engine::cached_metadata(manifest, &lock);
    let settings = Settings::build(manifest, |hook| metadata.get(hook), &reserved())?;
    Ok(settings
        .flags()
        .map(|(long, setting)| ComponentFlag {
            long: long.to_string(),
            value_name: match &setting.decl.ty {
                SettingType::Bool => None,
                SettingType::Int | SettingType::Float => Some("N".to_string()),
                _ => Some(long.to_ascii_uppercase()),
            },
            choices: setting.static_choices(),
            help: setting.decl.doc.trim_end_matches('.').to_string(),
            hook: setting.hook.clone(),
        })
        .collect())
}

/// The settings of `manifest`, whose kinds `prepared` bound, with the
/// values `flags` gives, by flag name. A flag no hook takes is the usage
/// error an unknown flag is; a value of the wrong type, or a reference
/// such as `{ env = "NAME" }`, is refused.
pub(crate) fn settings_of(
    manifest: &ResolvedManifest,
    prepared: &Prepared,
    flags: &BTreeMap<String, String>,
) -> Result<Settings, AwError> {
    let mut settings = Settings::build(manifest, |hook| prepared.metadata(hook), &reserved())?;
    for (flag, value) in flags {
        if settings.by_flag(flag).is_none() {
            return Err(UsageError::UnknownFlag {
                flag: format!("--{flag}"),
                command: Some(CommandId::Run),
            }
            .into());
        }
        settings.set_flag(flag, value)?;
    }
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use aw_test::{MANIFEST_HEADER, TestHome, component};

    use super::*;

    #[test]
    fn aw_keeps_its_own_flags_and_commands() {
        let reserved = reserved();
        for flag in ["manifest", "prompt", "help", "verbose", "color"] {
            assert!(reserved.flags.iter().any(|known| known == flag), "{flag}");
        }
        assert!(!reserved.flags.iter().any(|known| known == "model"));
        assert_eq!(reserved.commands, ["reload", "set"]);
    }

    /// aw's default hooks, with `extra` in the manifest.
    fn defaults(home: &TestHome, extra: &str) -> ResolvedManifest {
        let text = format!("{}{extra}", MANIFEST_HEADER.replace("defaults = false\n", ""));
        home.resolve_with_builtin(&text, &home.env())
    }

    /// The default gate in its own entry, with `extra` lines.
    fn gate(extra: &str) -> String {
        format!(
            "\n[[hook]]\nname = \"gate\"\nreplace = true\nkind = \"gate\"\npath = '{}'\n{extra}\n",
            component("aw-gate-ask").display()
        )
    }

    fn names(flags: &[ComponentFlag]) -> Vec<&str> {
        flags.iter().map(|flag| flag.long.as_str()).collect()
    }

    #[test]
    fn the_default_gate_and_context_hooks_offer_their_flags() {
        let home = TestHome::new();
        let flags = flags_of(&defaults(&home, "")).unwrap();
        assert_eq!(names(&flags), ["append-system", "approval"]);
        let [append, approval] = &flags[..] else {
            panic!("{flags:?}")
        };
        assert_eq!(append.hook, "context");
        assert_eq!(append.value_name.as_deref(), Some("APPEND-SYSTEM"));
        assert_eq!(append.help, "Text to add after the system prompt");
        assert!(append.choices.is_empty());
        assert_eq!(approval.hook, "gate");
        assert_eq!(approval.choices, ["ask", "allowlist", "allow-all"]);
        assert_eq!(approval.help, "How tool calls are approved");
    }

    #[test]
    fn a_manifest_can_hide_the_approval_flag_or_drop_the_hooks_that_offer_the_flags() {
        let home = TestHome::new();
        let hidden = defaults(&home, &gate("settings.mode = { flag = false }"));
        assert_eq!(names(&flags_of(&hidden).unwrap()), ["append-system"]);
        let home = TestHome::new();
        let removed = defaults(&home, "remove = [\"gate\", \"context\"]\n");
        assert_eq!(names(&flags_of(&removed).unwrap()), Vec::<&str>::new());
    }

    #[test]
    fn a_second_default_gate_or_context_hook_needs_an_alias_for_the_flag() {
        for (kind, name, flag, target) in [
            ("gate", "aw-gate-ask", "approval", "gate.mode"),
            ("context", "aw-context-basic", "append-system", "context.append_system"),
        ] {
            let second = format!(
                "\n[[hook]]\nname = \"second\"\nkind = \"{kind}\"\npath = '{}'\n",
                component(name).display()
            );
            let home = TestHome::new();
            let error = flags_of(&defaults(&home, &second)).unwrap_err();
            assert_eq!(error.code(), "AW0134", "{flag}");
            let home = TestHome::new();
            let aliased = defaults(&home, &format!("\n[aw.aliases]\n{flag} = \"{target}\"\n{second}"));
            let flags = flags_of(&aliased).unwrap();
            assert_eq!(names(&flags), ["append-system", "approval"]);
            let owner = flags.iter().find(|known| known.long == flag).unwrap();
            assert_eq!(owner.hook, kind, "{flag}");
        }
    }

    /// A hook granted `terminal` can run slash commands, so a mode that
    /// changed at run time could turn approvals off without a question.
    #[test]
    fn the_approval_mode_and_the_appended_text_cannot_change_during_a_session() {
        let home = TestHome::new();
        let manifest = defaults(&home, "");
        let metadata = aw_engine::cached_metadata(&manifest, &Lockfile::load(&manifest.lock_path()).unwrap());
        let mut settings = Settings::build(&manifest, |hook| metadata.get(hook), &reserved()).unwrap();
        for (name, value) in [("gate.mode", "allow-all"), ("context.append_system", "Be brief.")] {
            let (hook, key) = name.split_once('.').unwrap();
            let before = settings.config_for(hook).unwrap().get(key).map(str::to_string);
            let error = AwError::from(settings.set_runtime(name, value).unwrap_err());
            assert_eq!(error.code(), "AW0141", "{name}");
            assert_eq!(
                error.to_string(),
                format!("setting `{name}` cannot change while the session runs: its component does not allow it")
            );
            assert_eq!(settings.config_for(hook).unwrap().get(key), before.as_deref(), "{name}");
        }
        assert!(settings.by_command("mode").is_none());
        assert!(settings.by_command("approval").is_none());
        // Nor can the manifest unlock it (AW0137).
        let home = TestHome::new();
        let unlocked = defaults(&home, &gate("settings.mode = { runtime = true }"));
        assert_eq!(flags_of(&unlocked).unwrap_err().code(), "AW0137");
    }
}
