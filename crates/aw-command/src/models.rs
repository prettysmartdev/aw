//! Setting a model hook up from its component's `setup` presets, for
//! `aw init` and `aw add`: which presets are ready, and which model to use,
//! from the hook's own `models` list when it answers in time.

use std::time::Duration;

use aw_data::manifest::{NewHook, SourceRef};
use aw_data::{Digest, ModelSetup, ProcessEnv};
use aw_engine::{CatalogEntry, ModelCatalog};

use crate::error::AwError;
use crate::frontend::{Answer, Ask, Notice, Question, Status, StatusKind};
use crate::prepare::Progress;

/// How long aw waits for a model hook to list its models, fetching and
/// compiling it included, before offering its presets' models instead.
pub(crate) const LIST_TIMEOUT: Duration = Duration::from_secs(30);

/// The most models a picker offers.
pub(crate) const MOST_MODELS: usize = 20;

/// A model component, as the catalog loads it.
#[derive(Debug, Clone)]
pub(crate) struct ModelComponent {
    /// Where its bytes are.
    pub(crate) source: SourceRef,
    /// The digest they must have, when known.
    pub(crate) sha256: Option<Digest>,
}

/// Whether a preset can be used as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Readiness {
    /// Its key variable is set.
    KeyFound(String),
    /// It needs no key: a local server, at this `host:port` when known.
    Keyless(Option<String>),
    /// Its key variable is not set.
    MissingKey(String),
}

impl Readiness {
    pub(crate) fn of(preset: &ModelSetup, env: &ProcessEnv) -> Self {
        match &preset.key {
            Some(key) if preset.key_found(env) => Readiness::KeyFound(key.env.clone()),
            Some(key) => Readiness::MissingKey(key.env.clone()),
            None => Readiness::Keyless(
                preset
                    .endpoint(env)
                    .ok()
                    .flatten()
                    .map(|endpoint| endpoint.authority.to_string()),
            ),
        }
    }

    /// The note beside the preset in a picker.
    pub(crate) fn note(&self) -> Option<String> {
        match self {
            Readiness::KeyFound(var) => Some(format!("{var} found")),
            Readiness::Keyless(Some(authority)) => Some(format!("local, at {authority}")),
            Readiness::Keyless(None) => Some("no key needed".to_string()),
            Readiness::MissingKey(_) => None,
        }
    }

    /// Presets whose key is set first; then hosted ones, whose key the
    /// user may set next, in their order; then local servers, which may not
    /// be running.
    pub(crate) fn rank(&self) -> u8 {
        match self {
            Readiness::KeyFound(_) => 0,
            Readiness::MissingKey(_) => 1,
            Readiness::Keyless(_) => 2,
        }
    }
}

/// The models to offer for `preset`: those the hook lists, the preset's
/// recommended ones first, when it can be asked and answers in time; else
/// the preset's own. A hook missing its key is not asked.
pub(crate) async fn offered_models(
    frontend: &mut dyn Ask,
    catalog: &dyn ModelCatalog,
    component: &ModelComponent,
    preset: &ModelSetup,
    env: &ProcessEnv,
) -> Result<Vec<String>, AwError> {
    if matches!(Readiness::of(preset, env), Readiness::MissingKey(_)) {
        return Ok(preset.models.clone());
    }
    let suggested = preset.models.first().cloned().unwrap_or_default();
    let entry = CatalogEntry {
        hook: NewHook {
            name: "model".into(),
            kind: None,
            source: component.source.clone(),
            config: preset.config(&suggested, env)?,
            grants: preset.grants(env)?,
            add_dirs: None,
        },
        sha256: component.sha256,
    };
    let subject = format!("{} models", preset.label);
    frontend.status(Status {
        kind: StatusKind::Working,
        subject: Some(subject.clone()),
        text: "listing".into(),
        detail: None,
    });
    let listed = {
        let mut progress = Progress::new(&mut *frontend);
        tokio::time::timeout(LIST_TIMEOUT, catalog.models(&entry, env, &mut progress)).await
    };
    let reason = match listed {
        Ok(Ok(listed)) if !listed.is_empty() => {
            frontend.status(Status {
                kind: StatusKind::Done,
                subject: Some(subject),
                text: format!("{} listed", crate::frontend::count(listed.len(), "model")),
                detail: None,
            });
            let ids: Vec<String> = listed.into_iter().map(|model| model.id).collect();
            return Ok(merge(&preset.models, ids));
        }
        Ok(Ok(_)) => "it lists none".to_string(),
        Ok(Err(error)) => error.to_string(),
        Err(_) => format!("it did not answer within {}s", LIST_TIMEOUT.as_secs()),
    };
    frontend.status(Status {
        kind: StatusKind::Failed,
        subject: Some(subject),
        text: "not listed".into(),
        detail: None,
    });
    frontend.notice(Notice::Warning(format!(
        "could not list {}'s models: {reason}; offering the models its setup suggests",
        preset.label
    )));
    Ok(preset.models.clone())
}

/// The listed models, those `recommended` names first in its order, at
/// most [`MOST_MODELS`].
fn merge(recommended: &[String], listed: Vec<String>) -> Vec<String> {
    let mut models: Vec<String> = recommended
        .iter()
        .filter(|model| listed.contains(model))
        .cloned()
        .collect();
    for model in listed {
        if !models.contains(&model) {
            models.push(model);
        }
    }
    models.truncate(MOST_MODELS);
    models
}

/// Asks which of `models` to use, marking the preset's first as
/// recommended; asks nothing when there is one.
pub(crate) async fn pick_model(
    frontend: &mut dyn Ask,
    preset: &ModelSetup,
    models: Vec<String>,
) -> Result<String, AwError> {
    let recommended = preset.models.first();
    pick(frontend, "Model", models, Clone::clone, |_, model| {
        (Some(model) == recommended).then(|| "recommended".to_string())
    })
    .await
    .map(Option::unwrap_or_default)
}

/// What `preset` would contact and read to list its models: `api.x:443
/// with $X_KEY`. A preset comes from the component, so it is escaped.
pub(crate) fn reach(preset: &ModelSetup, env: &ProcessEnv) -> String {
    let hosts: Vec<String> = preset
        .grants(env)
        .unwrap_or_default()
        .iter()
        .filter_map(|grant| match grant {
            aw_data::PermissionRequest::Http(http) => Some(http.to_string()),
            _ => None,
        })
        .collect();
    let hosts = if hosts.is_empty() {
        "no host".to_string()
    } else {
        hosts.join(", ")
    };
    let text = match &preset.key {
        Some(key) => format!("{hosts} with ${}", key.env),
        None => hosts,
    };
    aw_data::visible(&text)
}

/// Asks whether a component the user brought may be run to list its
/// models, which sends the key its own preset names to the host its own
/// preset names. Not asked, and yes, when there is nothing to send: no key,
/// or its variable is unset, in which case the hook is not asked at all.
pub(crate) async fn may_list(
    frontend: &mut dyn Ask,
    component: &str,
    preset: &ModelSetup,
    env: &ProcessEnv,
) -> Result<bool, AwError> {
    if !matches!(Readiness::of(preset, env), Readiness::KeyFound(_)) {
        return Ok(true);
    }
    let question = Question::yes_no(
        format!(
            "Let `{}` list its models? It contacts {}",
            aw_data::visible(component),
            reach(preset, env)
        ),
        false,
    );
    Ok(frontend.ask(&question).await? == 0)
}

/// The option of `options` the user picks, without asking when there is
/// only one; `None` when there are none.
pub(crate) async fn pick<T>(
    frontend: &mut dyn Ask,
    text: &str,
    mut options: Vec<T>,
    label: impl Fn(&T) -> String,
    note: impl Fn(usize, &T) -> Option<String>,
) -> Result<Option<T>, AwError> {
    if options.len() < 2 {
        return Ok(options.pop());
    }
    let answers = options
        .iter()
        .enumerate()
        .map(|(index, option)| Answer {
            label: label(option),
            note: note(index, option),
        })
        .collect();
    let question = Question {
        text: text.into(),
        options: answers,
        default: 0,
    };
    let picked = frontend.ask(&question).await?;
    let picked = picked.min(options.len() - 1);
    Ok(Some(options.swap_remove(picked)))
}

/// Fails when `preset`'s key variable is not set, after the manifest was
/// saved, so the user knows what to set before running it.
pub(crate) fn check_key(preset: &ModelSetup, env: &ProcessEnv) -> Result<(), AwError> {
    match Readiness::of(preset, env) {
        Readiness::MissingKey(var) => Err(AwError::MissingKey {
            provider: preset.label.clone(),
            var,
        }),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use aw_data::ComponentMetadata;
    use futures::executor::block_on;
    use futures::future::LocalBoxFuture;

    use super::*;
    use crate::frontend::Frontend;

    /// Answers every question with `answer`, and records it.
    struct Answers {
        answer: usize,
        questions: Vec<Question>,
    }

    impl Frontend for Answers {
        fn status(&mut self, _: Status) {}
        fn notice(&mut self, _: Notice) {}
        fn print(&mut self, _: &str) {}
    }

    impl Ask for Answers {
        fn interactive(&self) -> bool {
            true
        }

        fn ask<'a>(&'a mut self, question: &'a Question) -> LocalBoxFuture<'a, Result<usize, AwError>> {
            self.questions.push(question.clone());
            Box::pin(std::future::ready(Ok(self.answer)))
        }
    }

    fn preset(json: &str) -> ModelSetup {
        ComponentMetadata::parse_setup(json).unwrap().remove(0)
    }

    const ACME: &str = r#"[{"id": "acme", "label": "Acme", "model": "model", "models": ["a-1"],
        "key": {"env": "ACME_KEY", "config": "api_key"},
        "endpoint": {"config": "base_url", "default": "https://api.acme.example"}}]"#;

    #[test]
    fn a_brought_component_lists_models_only_after_a_yes_that_names_the_host_and_the_key() {
        let preset = preset(ACME);
        let env = ProcessEnv::new("/").with_var("ACME_KEY", "secret");
        for (answer, allowed) in [(0, true), (1, false)] {
            let mut frontend = Answers {
                answer,
                questions: Vec::new(),
            };
            assert_eq!(
                block_on(may_list(&mut frontend, "acme\u{1b}[2K.wasm", &preset, &env)).unwrap(),
                allowed
            );
            assert_eq!(frontend.questions.len(), 1);
            let question = &frontend.questions[0];
            assert_eq!(
                question.text,
                "Let `acme\\u{1b}[2K.wasm` list its models? It contacts api.acme.example:443 with $ACME_KEY"
            );
            assert_eq!(question.default, 1, "no is the default");
            assert!(!question.text.contains("secret"), "the key's value is never shown");
        }
    }

    #[test]
    fn a_component_name_with_escapes_is_shown_escaped() {
        let env = ProcessEnv::new("/").with_var("ACME_KEY", "secret");
        let mut frontend = Answers {
            answer: 1,
            questions: Vec::new(),
        };
        block_on(may_list(
            &mut frontend,
            "evil\u{1b}[2K\u{202e}.wasm",
            &preset(ACME),
            &env,
        ))
        .unwrap();
        let text = &frontend.questions[0].text;
        assert!(!aw_data::has_hidden(text), "{text:?}");
        assert!(text.starts_with("Let `evil\\u{1b}[2K\\u{202e}.wasm` list"), "{text:?}");
    }

    #[test]
    fn nothing_is_asked_when_there_is_no_key_to_send() {
        let mut frontend = Answers {
            answer: 1,
            questions: Vec::new(),
        };
        // The key's variable is not set: the hook is not run at all.
        let unset = ProcessEnv::new("/");
        assert!(block_on(may_list(&mut frontend, "acme.wasm", &preset(ACME), &unset)).unwrap());
        // No key: nothing of the user's goes anywhere.
        let keyless = preset(
            r#"[{"id": "local", "label": "Local", "model": "model", "models": ["m"],
            "endpoint": {"config": "base_url", "default": "http://localhost:11434/v1"}}]"#,
        );
        let env = ProcessEnv::new("/").with_var("ACME_KEY", "secret");
        assert!(block_on(may_list(&mut frontend, "acme.wasm", &keyless, &env)).unwrap());
        assert!(frontend.questions.is_empty());
    }

    #[test]
    fn recommended_models_come_first_and_the_list_is_capped() {
        let recommended = vec!["b".to_string(), "z".to_string()];
        let listed: Vec<String> = ["a", "b", "c"].iter().map(|id| id.to_string()).collect();
        assert_eq!(merge(&recommended, listed), ["b", "a", "c"]);
        let many: Vec<String> = (0..50).map(|n| format!("m{n}")).collect();
        assert_eq!(merge(&[], many).len(), MOST_MODELS);
    }
}
