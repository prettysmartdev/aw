//! `EngineCatalog`: asking one model hook, alone and sandboxed, which
//! models it offers, as `aw init` and `aw add` do.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_data::PermissionRequest;
use aw_data::manifest::{NewHook, SourceRef};
use aw_engine::{CatalogEntry, CatalogError, EngineCatalog, ListedModel, ModelCatalog};
use aw_test::{FakeAnthropic, FakeOpenAi, Reply, TestHome, component, fixture};

fn entry(path: std::path::PathBuf, config: &str, http: &[&str]) -> CatalogEntry {
    let written = path.to_string_lossy().into_owned();
    CatalogEntry {
        hook: NewHook {
            name: "model".into(),
            kind: None,
            source: SourceRef::Path {
                written,
                resolved: path,
            },
            config: toml::from_str(config).unwrap(),
            // The fakes speak plain HTTP.
            grants: http
                .iter()
                .map(|grant| PermissionRequest::Http(grant.parse().unwrap()))
                .chain([PermissionRequest::Scheme("http".into())])
                .collect(),
            add_dirs: None,
        },
        sha256: None,
    }
}

async fn list(
    home: &TestHome,
    entry: &CatalogEntry,
    env: &aw_data::ProcessEnv,
) -> Result<Vec<ListedModel>, CatalogError> {
    EngineCatalog::new(home.root().join("cache"))
        .models(entry, env, &mut ())
        .await
}

#[test]
fn a_model_hook_lists_its_models() {
    block(async {
        let home = TestHome::new();
        let models = list(&home, &entry(fixture("model"), "", &[]), &home.env())
            .await
            .unwrap();
        assert_eq!(
            models,
            [
                ListedModel {
                    id: "fixture-large".into(),
                    label: Some("Fixture large".into()),
                },
                ListedModel {
                    id: "fixture-small".into(),
                    label: None,
                },
            ]
        );
    })
}

#[test]
fn a_hook_that_does_not_list_says_so() {
    block(async {
        let home = TestHome::new();
        let error = list(&home, &entry(fixture("model"), "models = \"none\"", &[]), &home.env())
            .await
            .unwrap_err();
        assert!(matches!(error, CatalogError::Unsupported), "{error}");
    })
}

#[test]
fn anthropic_lists_the_models_its_key_may_use() {
    block(async {
        let home = TestHome::new();
        let fake = FakeAnthropic::start([]).with_models(Reply::Status(
            200,
            r#"{"data":[{"type":"model","id":"claude-x","display_name":"Claude X","max_input_tokens":200000}],"has_more":false}"#.into(),
        ));
        let config = format!(
            "model = \"claude-x\"\napi_key = {{ env = \"ANTHROPIC_API_KEY\" }}\nbase_url = \"{}\"",
            fake.url()
        );
        let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test");
        let models = list(
            &home,
            &entry(component("aw-model-anthropic"), &config, &[fake.address()]),
            &env,
        )
        .await
        .unwrap();
        assert_eq!(models[0].id, "claude-x");
        assert_eq!(models[0].label.as_deref(), Some("Claude X"));
        let requests = fake.model_requests();
        assert!(requests[0].path.starts_with("/v1/models"), "{}", requests[0].path);
        assert_eq!(requests[0].header("x-api-key"), Some("sk-test"));
    })
}

#[test]
fn the_hook_gets_only_the_grants_it_would_be_written_with() {
    block(async {
        let home = TestHome::new();
        let fake = FakeOpenAi::start([]);
        let config = format!("model = \"m\"\nbase_url = \"{}\"", fake.url());
        let error = list(&home, &entry(component("aw-model-openai"), &config, &[]), &home.env())
            .await
            .unwrap_err();
        assert!(matches!(error, CatalogError::Answered(_)), "{error}");
        assert!(
            fake.requests().is_empty() && fake.model_requests().is_empty(),
            "the request never left the sandbox"
        );
    })
}

#[test]
fn an_openai_compatible_server_lists_its_models() {
    block(async {
        let home = TestHome::new();
        let fake = FakeOpenAi::start([]).with_models(Reply::Status(
            200,
            r#"{"object":"list","data":[{"id":"qwen3:8b","object":"model","created":2},{"id":"llama3.1:8b","object":"model","created":1}]}"#.into(),
        ));
        let config = format!("model = \"qwen3:8b\"\nbase_url = \"{}\"", fake.url());
        let models = list(
            &home,
            &entry(component("aw-model-openai"), &config, &[fake.address()]),
            &home.env(),
        )
        .await
        .unwrap();
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids, ["qwen3:8b", "llama3.1:8b"]);
        assert_eq!(fake.model_requests()[0].path, "/v1/models");
    })
}

fn block<F: Future>(test: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test)
}
