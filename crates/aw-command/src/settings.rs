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
    let mut target = ManifestTarget::from_invocation(invocation, env);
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
}
