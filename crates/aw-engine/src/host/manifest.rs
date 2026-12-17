//! `aw:host/manifest`: the running agent's manifest, for a hook granted
//! `manifest = true` to read and change.
//!
//! The engine checks the grant and passes each call to the session, whose
//! frontend classifies, asks the user and writes. Every batch applied or
//! undone is logged at `info` with its class and diff.

use std::sync::Arc;

use aw_data::LogLevel;
use aw_data::manifest::{Class, Edit, Position};
use wasmtime::component::{Accessor, HasSelf};

use crate::bindings::manifest::{self as wit, Error};
use crate::error::{Denial, DeniedCapability};
use crate::host::LogRecord;
use crate::manifest::{
    AppliesAt, EditSummary, ManifestAnswer, ManifestCall, ManifestMessage, ManifestRefusal, ManifestRequest,
};
use crate::sandbox::{HookCtx, Services};
use crate::session::SessionEvent;

impl wit::Host for HookCtx {}

/// What `key` takes, as the model reads it in `config-key-info.takes`: the
/// type in words and, for a secret or a structured value, where it takes
/// secrets and the key written with a value it takes, so the model can
/// write a nested value without guessing its shape.
fn takes(key: &aw_data::ConfigKeyDecl) -> String {
    use aw_data::{ConfigPath, ConfigType};
    let mut text = key.ty.described();
    let at = ConfigPath::key(&key.key);
    let positions = key.ty.secret_positions(&at);
    if !positions.is_empty() && positions != [at.to_string()] {
        text.push_str(&format!("; secrets at {}", positions.join(", ")));
    }
    if matches!(
        key.ty,
        ConfigType::Secret | ConfigType::List(_) | ConfigType::Map(_) | ConfigType::Table(_) | ConfigType::Any { .. }
    ) {
        text.push_str(&format!("; such as `{at} = {}`", key.example()));
    }
    text
}

impl<T> wit::HostWithStore<T> for HasSelf<HookCtx> {
    async fn current(accessor: &Accessor<T, Self>) -> Result<String, Error> {
        match call(accessor, ManifestCall::Current).await? {
            ManifestAnswer::Current(text) => Ok(text),
            _ => Err(Error::Failed("the session gave no manifest".to_string())),
        }
    }

    async fn available(accessor: &Accessor<T, Self>) -> Result<Vec<wit::ComponentInfo>, Error> {
        match call(accessor, ManifestCall::Available).await? {
            ManifestAnswer::Available(components) => Ok(components
                .into_iter()
                .map(|component| wit::ComponentInfo {
                    source: component.source,
                    entry: component.entry,
                    kinds: component.kinds,
                    description: component.description,
                    grants: component.grants.iter().map(ToString::to_string).collect(),
                    config: component
                        .config
                        .iter()
                        .map(|key| wit::ConfigKeyInfo {
                            key: key.key.clone(),
                            doc: key.doc.clone(),
                            takes: takes(key),
                            default: key.default_text(),
                            required: key.required,
                            secret: key.ty.takes_secrets(),
                        })
                        .collect(),
                })
                .collect()),
            _ => Err(Error::Failed("the session gave no components".to_string())),
        }
    }

    async fn reference(accessor: &Accessor<T, Self>) -> Result<wit::HookReference, Error> {
        // The format is this aw's, not the session's: no need to ask it.
        granted(accessor)?;
        let keys = |keys: Vec<aw_data::manifest::ManifestKey>| {
            keys.into_iter()
                .map(|key| wit::ManifestKey {
                    key: key.key.to_string(),
                    takes: key.takes,
                    default: key.default,
                    example: key.example.to_string(),
                    doc: key.doc.to_string(),
                })
                .collect()
        };
        let reference = aw_data::manifest::reference();
        Ok(wit::HookReference {
            hook: keys(reference.hook),
            permissions: keys(reference.permissions),
            limits: keys(reference.limits),
        })
    }

    async fn preview(accessor: &Accessor<T, Self>, edits: Vec<wit::Edit>) -> Result<wit::Summary, Error> {
        summary(call(accessor, ManifestCall::Preview(edits.into_iter().map(edit).collect())).await?)
    }

    async fn apply(accessor: &Accessor<T, Self>, edits: Vec<wit::Edit>) -> Result<wit::Summary, Error> {
        summary(call(accessor, ManifestCall::Apply(edits.into_iter().map(edit).collect())).await?)
    }

    async fn undo(accessor: &Accessor<T, Self>) -> Result<wit::Summary, Error> {
        summary(call(accessor, ManifestCall::Undo).await?)
    }
}

/// Checks the grant, then asks the session.
async fn call<T>(accessor: &Accessor<T, HasSelf<HookCtx>>, call: ManifestCall) -> Result<ManifestAnswer, Error> {
    let (hook, services) = granted(accessor)?;
    let changes = matches!(call, ManifestCall::Apply(_) | ManifestCall::Undo);
    let name = call.name();
    let (reply, answer) = tokio::sync::oneshot::channel();
    let message = ManifestMessage {
        request: ManifestRequest {
            hook: hook.clone(),
            call,
        },
        reply,
    };
    let unavailable = || Error::Failed("this session cannot change its manifest".to_string());
    services.manifest.send(message).map_err(|_| unavailable())?;
    let answer = answer.await.map_err(|_| unavailable())?.map_err(refusal)?;
    if changes && let ManifestAnswer::Summary(summary) = &answer {
        let mut record = LogRecord::new(
            LogLevel::Info,
            &hook,
            format!("manifest {name}: {} change", summary.class),
        );
        record.fields.insert("class".into(), summary.class.as_str().into());
        record.fields.insert("diff".into(), summary.diff.clone().into());
        record.fields.insert("changes".into(), summary.changes.clone().into());
        services.log.write(record);
    }
    Ok(answer)
}

/// The hook's name and the session's services, when it is granted
/// `manifest`; else the denial, which the user is told about.
fn granted<T>(accessor: &Accessor<T, HasSelf<HookCtx>>) -> Result<(String, Arc<Services>), Error> {
    accessor.with(|mut access| {
        let ctx = access.get();
        if !ctx.manifest {
            let denial = Denial {
                hook: ctx.hook.clone(),
                capability: DeniedCapability::Manifest,
            };
            let message = denial.to_string();
            let _ = ctx.services.events.send(SessionEvent::Denied(denial));
            return Err(Error::Denied(format!(
                "{message}; grant it with `permissions = {{ manifest = true }}`"
            )));
        }
        Ok((ctx.hook.name.clone(), Arc::clone(&ctx.services)))
    })
}

fn summary(answer: ManifestAnswer) -> Result<wit::Summary, Error> {
    match answer {
        ManifestAnswer::Summary(EditSummary {
            class,
            applies,
            diff,
            changes,
        }) => Ok(wit::Summary {
            class: match class {
                Class::Narrowing => wit::Class::Narrowing,
                Class::Neutral => wit::Class::Neutral,
                Class::Widening => wit::Class::Widening,
            },
            applies: match applies {
                AppliesAt::NextStep => wit::AppliesAt::NextStep,
                AppliesAt::NextTurn => wit::AppliesAt::NextTurn,
                AppliesAt::Restart => wit::AppliesAt::Restart,
            },
            diff,
            changes,
        }),
        ManifestAnswer::Current(_) | ManifestAnswer::Available(_) => {
            Err(Error::Failed("the session gave no summary".to_string()))
        }
    }
}

fn refusal(refusal: ManifestRefusal) -> Error {
    match refusal {
        ManifestRefusal::Denied(message) => Error::Denied(message),
        ManifestRefusal::Invalid(message) => Error::Invalid(message),
        ManifestRefusal::Conflict(message) => Error::Conflict(message),
        ManifestRefusal::NeedsApproval(message) => Error::NeedsApproval(message),
        ManifestRefusal::Declined => Error::Declined,
        ManifestRefusal::Failed(message) => Error::Failed(message),
    }
}

fn position(position: wit::Position) -> Position {
    match position {
        wit::Position::First => Position::First,
        wit::Position::Last => Position::Last,
        wit::Position::Before(name) => Position::Before(name),
        wit::Position::After(name) => Position::After(name),
    }
}

fn edit(edit: wit::Edit) -> Edit {
    match edit {
        wit::Edit::AddHook(add) => Edit::AddHook {
            toml: add.toml,
            position: add.position.map(position),
        },
        wit::Edit::RemoveHook(name) => Edit::RemoveHook(name),
        wit::Edit::SetConfig(set) => Edit::SetConfig {
            hook: set.hook,
            key: set.key,
            value: set.value,
        },
        wit::Edit::UnsetConfig(key) => Edit::UnsetConfig {
            hook: key.hook,
            key: key.key,
        },
        wit::Edit::SetPermissions(table) => Edit::SetPermissions {
            hook: table.hook,
            toml: table.toml,
        },
        wit::Edit::SetLimits(table) => Edit::SetLimits {
            hook: table.hook,
            toml: table.toml,
        },
        wit::Edit::MoveHook(moved) => Edit::MoveHook {
            hook: moved.hook,
            position: position(moved.position),
        },
        wit::Edit::SetBinding(table) => Edit::SetBinding {
            hook: table.hook,
            toml: table.toml,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(json: &str) -> aw_data::ConfigKeyDecl {
        let json = format!(r#"{{"aw":2,"config":[{json}]}}"#);
        let metadata = aw_data::ComponentMetadata::parse([json.as_bytes()]).unwrap();
        metadata.config.unwrap().remove(0)
    }

    #[test]
    fn the_model_reads_structured_types_with_secret_positions_and_an_example() {
        assert_eq!(
            takes(&key(
                r#"{"key":"headers","doc":"By host.","type":{"map":{"map":"secret"}},"default":{}}"#
            )),
            "a table of names to a table of names to a string or a secret { env = \"NAME\" }; secrets at headers.*.*; such as `headers = { name = { name = { env = \"NAME\" } } }`"
        );
        assert_eq!(
            takes(&key(r#"{"key":"api_key","doc":"The key.","type":"secret"}"#)),
            "a string or a secret { env = \"NAME\" }; such as `api_key = { env = \"NAME\" }`"
        );
        assert_eq!(
            takes(&key(
                r#"{"key":"timeout_ms","doc":"How long.","type":"int","default":1}"#
            )),
            "a whole number"
        );
        assert_eq!(
            takes(&key(
                r#"{"key":"dirs","doc":"Dirs.","type":{"list":"string"},"default":["skills"]}"#
            )),
            "a list of strings; such as `dirs = [\"skills\"]`"
        );
    }
}
