//! Component tests: fetching components from a loopback OCI registry, with
//! digests pinned, tokens, resumed downloads, retries and failures.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::Duration;

use aw_data::{
    Credential, Digest, HookOrigin, Lockfile, ProcessEnv, REGISTRY_AUTH_VAR, RegistryAuth, ResolvedManifest,
};
use aw_engine::{ComponentStore, EngineError, FetchFailure, FetchObserver, LockPolicy, Prepared, Runtime};
use aw_test::{FakeRegistry, Fault, MANIFEST_HEADER, TestHome, fixture};

/// Records what the observer was told, one line per event, without sizes
/// that depend on the build.
#[derive(Default)]
struct Events(Vec<String>);

impl FetchObserver for Events {
    fn fetching(&mut self, subject: &str) {
        self.0.push(format!("fetching {subject}"));
    }
    fn received(&mut self, _subject: &str, _received: u64, _size: Option<u64>) {}
    fn retrying(&mut self, subject: &str, attempt: u32, attempts: u32) {
        self.0.push(format!("retrying {subject} {attempt}/{attempts}"));
    }
    fn fetched(&mut self, subject: &str, downloaded: Option<u64>, _elapsed: Duration) {
        let how = if downloaded.is_some() { "downloaded" } else { "cached" };
        self.0.push(format!("fetched {subject} {how}"));
    }
    fn compiling(&mut self, _subject: &str) {}
    fn compiled(&mut self, _subject: &str, _elapsed: Duration) {}
}

fn driver_bytes() -> Vec<u8> {
    std::fs::read(fixture("driver")).unwrap()
}

/// A manifest whose driver comes from `source`, with `extra` lines.
fn manifest(home: &TestHome, source: &str, extra: &str) -> ResolvedManifest {
    home.resolve(&format!(
        "{MANIFEST_HEADER}[[hook]]\nname = \"driver\"\nkind = \"driver\"\nsource = \"{source}\"\n{extra}"
    ))
}

struct Fetch {
    result: Result<Prepared, EngineError>,
    events: Vec<String>,
}

async fn prepare_with(
    manifest: &ResolvedManifest,
    lock: &mut Lockfile,
    policy: LockPolicy,
    auth: RegistryAuth,
) -> Fetch {
    let runtime = Runtime::new().unwrap();
    let store = ComponentStore::new(&runtime, manifest.paths()).registry_auth(auth);
    let mut events = Events::default();
    let result = store.prepare(&mut manifest.clone(), lock, policy, &mut events).await;
    Fetch {
        result,
        events: events.0,
    }
}

async fn prepare(manifest: &ResolvedManifest, lock: &mut Lockfile) -> Fetch {
    prepare_with(manifest, lock, LockPolicy::Verify, RegistryAuth::default()).await
}

fn failure(fetch: Fetch) -> FetchFailure {
    match fetch.result {
        Err(EngineError::Fetch(error)) => error.failure,
        Err(other) => panic!("expected a fetch error, got {other:?}"),
        Ok(_) => panic!("expected a fetch error, got success"),
    }
}

#[tokio::test]
async fn a_tag_is_fetched_pinned_cached_and_then_used_offline() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    let digest = registry.publish("hooks/driver", "1.0", &driver_bytes());
    let source = registry.source("hooks/driver", "1.0");
    let manifest = manifest(&home, &source, "");
    let mut lock = Lockfile::default();

    let first = prepare(&manifest, &mut lock).await;
    let prepared = first.result.unwrap();
    assert_eq!((prepared.fetched(), prepared.compiled()), (1, 1));
    assert!(prepared.lock_changed());
    assert_eq!(lock.pin("driver", &source), Some(&digest));
    assert_eq!(
        first.events,
        [format!("fetching {source}"), format!("fetched {source} downloaded")]
    );
    assert_eq!(
        registry.paths(),
        [
            "/v2/hooks/driver/manifests/1.0".to_string(),
            format!("/v2/hooks/driver/blobs/{digest:?}")
        ]
    );
    assert!(manifest.paths().blobs_dir().join(digest.to_string()).is_file());

    let again = prepare(&manifest, &mut lock).await;
    let prepared = again.result.unwrap();
    assert_eq!((prepared.fetched(), prepared.compiled()), (0, 0));
    assert!(again.events.is_empty(), "{:?}", again.events);
    assert_eq!(
        registry.requests().len(),
        2,
        "a pinned, cached component needs no registry"
    );
}

#[tokio::test]
async fn the_lock_keeps_its_digest_when_the_tag_moves_until_update() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    let old = registry.publish("hooks/driver", "1", &driver_bytes());
    let source = registry.source("hooks/driver", "1");
    let manifest = manifest(&home, &source, "");
    let mut lock = Lockfile::default();
    prepare(&manifest, &mut lock).await.result.unwrap();

    let mut rebuilt = driver_bytes();
    rebuilt.extend_from_slice(b"\x00\x05\x04test");
    let new = registry.publish("hooks/driver", "1", &rebuilt);
    prepare(&manifest, &mut lock).await.result.unwrap();
    assert_eq!(lock.pin("driver", &source), Some(&old), "verifying never moves a pin");

    let update = prepare_with(&manifest, &mut lock, LockPolicy::Repin, RegistryAuth::default()).await;
    assert!(update.result.unwrap().lock_changed());
    assert_eq!(lock.pin("driver", &source), Some(&new));
}

#[tokio::test]
async fn a_digest_reference_is_verified_against_the_manifest() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    registry.publish("hooks/driver", "1", &driver_bytes());
    let manifest_digest = registry.manifest_digest("hooks/driver", "1");
    let source = format!("oci://{}/hooks/driver@{manifest_digest:?}", registry.address());
    prepare(&manifest(&home, &source, ""), &mut Lockfile::default())
        .await
        .result
        .unwrap();

    let wrong = format!("oci://{}/hooks/driver@{:?}", registry.address(), Digest::of(b"x"));
    assert_eq!(
        failure(prepare(&manifest(&home, &wrong, ""), &mut Lockfile::default()).await),
        FetchFailure::NotFound { pinned: true }
    );
}

#[tokio::test]
async fn tokens_are_fetched_anonymously_or_with_the_registrys_credential() {
    let home = TestHome::new();
    let registry = FakeRegistry::start().with_anonymous_token();
    registry.publish("hooks/driver", "1", &driver_bytes());
    let manifest = manifest(&home, &registry.source("hooks/driver", "1"), "");
    prepare(&manifest, &mut Lockfile::default()).await.result.unwrap();
    assert!(registry.paths().contains(&"/token".to_string()));

    let home = TestHome::new();
    let private = FakeRegistry::start().with_private_token("me", "s3cret");
    private.publish("hooks/driver", "1", &driver_bytes());
    let manifest_text = |home: &TestHome| self::manifest(home, &private.source("hooks/driver", "1"), "");
    assert_eq!(
        failure(prepare(&manifest_text(&home), &mut Lockfile::default()).await),
        FetchFailure::Denied { authenticated: false }
    );
    let auth = |value: &str| RegistryAuth::from_env(&ProcessEnv::new("/").with_var(REGISTRY_AUTH_VAR, value)).unwrap();
    let wrong = auth(&format!("{}=me:wrong", private.address()));
    assert_eq!(
        failure(
            prepare_with(
                &manifest_text(&home),
                &mut Lockfile::default(),
                LockPolicy::Verify,
                wrong
            )
            .await
        ),
        FetchFailure::Denied { authenticated: true }
    );
    let right = auth(&format!("{}=me:s3cret", private.address()));
    prepare_with(
        &manifest_text(&home),
        &mut Lockfile::default(),
        LockPolicy::Verify,
        right,
    )
    .await
    .result
    .unwrap();
    for request in private.requests() {
        if let Some(authorization) = request.header("authorization") {
            let basic = authorization.starts_with("Basic ");
            assert_eq!(
                basic,
                request.path.starts_with("/token"),
                "{} got {authorization}",
                request.path
            );
        }
    }
    let other = RegistryAuth::from_env(&ProcessEnv::new("/").with_var(REGISTRY_AUTH_VAR, "ghcr.io=me:s3cret")).unwrap();
    assert_eq!(other.get(private.address()), None::<&Credential>);
}

#[tokio::test]
async fn credentials_never_go_to_a_token_service_over_plain_http_on_the_network() {
    let home = TestHome::new();
    let registry = FakeRegistry::start()
        .with_private_token("me", "s3cret")
        .with_realm("http://tokens.example/token");
    registry.publish("hooks/driver", "1", &driver_bytes());
    let auth = RegistryAuth::from_env(
        &ProcessEnv::new("/").with_var(REGISTRY_AUTH_VAR, format!("{}=me:s3cret", registry.address())),
    )
    .unwrap();
    let manifest = manifest(&home, &registry.source("hooks/driver", "1"), "");
    let fetch = prepare_with(&manifest, &mut Lockfile::default(), LockPolicy::Verify, auth).await;
    assert_eq!(failure(fetch), FetchFailure::Denied { authenticated: true });
    assert!(
        registry
            .requests()
            .iter()
            .all(|request| request.header("authorization").is_none()),
        "no credential was sent anywhere"
    );
}

#[tokio::test]
async fn redirects_go_to_https_or_loopback_only() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    let digest = registry.publish("hooks/driver", "1", &driver_bytes());
    let source = registry.source("hooks/driver", "1");
    registry.fault(Fault::Redirect {
        path: "/blobs/".into(),
        location: format!("http://{}/v2/hooks/driver/blobs/{digest:?}", registry.address()),
    });
    prepare(&manifest(&home, &source, ""), &mut Lockfile::default())
        .await
        .result
        .unwrap();

    let home = TestHome::new();
    registry.fault(Fault::Redirect {
        path: "/blobs/".into(),
        location: "http://blobs.example/component.wasm".into(),
    });
    let fetch = prepare(&manifest(&home, &source, ""), &mut Lockfile::default()).await;
    assert!(
        !fetch.events.iter().any(|event| event.starts_with("retrying")),
        "a refused redirect is not retried: {:?}",
        fetch.events
    );
    let FetchFailure::Unreachable { cause } = failure(fetch) else {
        panic!("not refused");
    };
    assert!(cause.contains("not HTTPS"), "{cause}");
}

#[tokio::test]
async fn an_interrupted_download_resumes_where_it_stopped() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    let digest = registry.publish("hooks/driver", "1", &driver_bytes());
    registry.fault(Fault::CutBlob { bytes: 1000 });
    let source = registry.source("hooks/driver", "1");
    let fetch = prepare(&manifest(&home, &source, ""), &mut Lockfile::default()).await;
    fetch.result.unwrap();
    assert_eq!(
        fetch.events,
        [
            format!("fetching {source}"),
            format!("retrying {source} 2/3"),
            format!("fetched {source} downloaded")
        ]
    );
    let ranges: Vec<_> = registry
        .requests()
        .iter()
        .filter(|request| request.path.contains("/blobs/"))
        .map(|request| request.header("range").map(str::to_string))
        .collect();
    assert_eq!(ranges, [None, Some("bytes=1000-".to_string())]);
    assert!(
        !home
            .aw_home()
            .join(format!("cache/blobs/sha256/{digest}.partial"))
            .exists()
    );
}

#[tokio::test]
async fn a_download_left_by_an_earlier_run_resumes() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    let bytes = driver_bytes();
    let digest = registry.publish("hooks/driver", "1", &bytes);
    let manifest = manifest(&home, &registry.source("hooks/driver", "1"), "");
    let blobs = manifest.paths().blobs_dir();
    std::fs::create_dir_all(&blobs).unwrap();
    std::fs::write(blobs.join(format!("{digest}.partial")), &bytes[..500]).unwrap();
    prepare(&manifest, &mut Lockfile::default()).await.result.unwrap();
    let blob = registry
        .requests()
        .into_iter()
        .find(|request| request.path.contains("/blobs/"))
        .unwrap();
    assert_eq!(blob.header("range"), Some("bytes=500-"));
}

/// The lock and manifest of a driver pinned by digest, whose size aw does not
/// know before it downloads it, with `partial` left by an earlier run.
fn pinned_with_partial(home: &TestHome, registry: &FakeRegistry, partial: &[u8]) -> (ResolvedManifest, Digest) {
    let digest = registry.publish("hooks/driver", "1", &driver_bytes());
    let manifest = manifest(
        home,
        &registry.source("hooks/driver", "1"),
        &format!("sha256 = \"{digest}\"\n"),
    );
    let blobs = manifest.paths().blobs_dir();
    std::fs::create_dir_all(&blobs).unwrap();
    std::fs::write(blobs.join(format!("{digest}.partial")), partial).unwrap();
    (manifest, digest)
}

/// The `Range` header of each blob request `registry` got.
fn ranges(registry: &FakeRegistry) -> Vec<Option<String>> {
    registry
        .requests()
        .iter()
        .filter(|request| request.path.contains("/blobs/"))
        .map(|request| request.header("range").map(str::to_string))
        .collect()
}

#[tokio::test]
async fn a_download_that_finished_but_was_not_kept_is_used() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    let bytes = driver_bytes();
    let (manifest, digest) = pinned_with_partial(&home, &registry, &bytes);
    // The registry has nothing past the last byte and answers 416.
    prepare(&manifest, &mut Lockfile::default()).await.result.unwrap();
    assert_eq!(ranges(&registry), [Some(format!("bytes={}-", bytes.len()))]);
    let blobs = manifest.paths().blobs_dir();
    assert_eq!(std::fs::read(blobs.join(digest.to_string())).unwrap(), bytes);
    assert!(!blobs.join(format!("{digest}.partial")).exists());
}

#[tokio::test]
async fn a_partial_file_as_long_as_the_component_but_different_is_downloaded_again() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    let bytes = driver_bytes();
    let mut wrong = bytes.clone();
    wrong[100] ^= 0xff;
    wrong.push(0);
    let (manifest, digest) = pinned_with_partial(&home, &registry, &wrong);
    prepare(&manifest, &mut Lockfile::default()).await.result.unwrap();
    assert_eq!(
        ranges(&registry),
        [Some(format!("bytes={}-", wrong.len())), None],
        "started again from the first byte"
    );
    let blobs = manifest.paths().blobs_dir();
    assert_eq!(std::fs::read(blobs.join(digest.to_string())).unwrap(), bytes);
    assert!(!blobs.join(format!("{digest}.partial")).exists());
}

#[tokio::test]
async fn a_416_to_a_download_from_the_start_is_reported() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    registry.publish("hooks/driver", "1", &driver_bytes());
    registry.fault(Fault::Status {
        path: "/blobs/".into(),
        status: 416,
    });
    let manifest = manifest(&home, &registry.source("hooks/driver", "1"), "");
    assert_eq!(
        failure(prepare(&manifest, &mut Lockfile::default()).await),
        FetchFailure::Status { status: 416 }
    );
    assert_eq!(ranges(&registry), [None], "asked once");
}

#[tokio::test]
async fn server_errors_are_retried_then_reported() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    registry.publish("hooks/driver", "1", &driver_bytes());
    let source = registry.source("hooks/driver", "1");
    for _ in 0..2 {
        registry.fault(Fault::Status {
            path: "/manifests/".into(),
            status: 503,
        });
    }
    prepare(&manifest(&home, &source, ""), &mut Lockfile::default())
        .await
        .result
        .unwrap();

    let home = TestHome::new();
    for _ in 0..3 {
        registry.fault(Fault::Status {
            path: "/blobs/".into(),
            status: 502,
        });
    }
    let fetch = prepare(&manifest(&home, &source, ""), &mut Lockfile::default()).await;
    assert_eq!(
        fetch
            .events
            .iter()
            .filter(|event| event.starts_with("retrying"))
            .count(),
        2
    );
    assert_eq!(failure(fetch), FetchFailure::Status { status: 502 });
}

#[tokio::test]
async fn tampered_bytes_are_rejected_and_never_cached() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    let digest = registry.publish("hooks/driver", "1", &driver_bytes());
    registry.fault(Fault::TamperBlob);
    let manifest = manifest(&home, &registry.source("hooks/driver", "1"), "");
    let FetchFailure::Tampered { expected, actual } = failure(prepare(&manifest, &mut Lockfile::default()).await)
    else {
        panic!("not a tampering error");
    };
    assert_eq!(expected, digest);
    assert_ne!(actual, digest);
    let blobs = manifest.paths().blobs_dir();
    assert!(std::fs::read_dir(&blobs).unwrap().next().is_none(), "nothing is kept");
    prepare(&manifest, &mut Lockfile::default()).await.result.unwrap();

    std::fs::write(blobs.join(digest.to_string()), b"tampered in the cache").unwrap();
    let mut lock = Lockfile::default();
    lock.set("driver", manifest.hook("driver").unwrap().source.written(), digest);
    let fetch = prepare(&manifest, &mut lock).await;
    fetch.result.unwrap();
    assert!(
        fetch.events.iter().any(|event| event.ends_with("downloaded")),
        "fetched again"
    );
}

#[tokio::test]
async fn a_manifest_sha256_pins_registry_bytes_too() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    let digest = registry.publish("hooks/driver", "1", &driver_bytes());
    let source = registry.source("hooks/driver", "1");
    prepare(
        &manifest(&home, &source, &format!("sha256 = \"{digest}\"\n")),
        &mut Lockfile::default(),
    )
    .await
    .result
    .unwrap();
    let other = Digest::of(b"other");
    let home = TestHome::new();
    assert_eq!(
        failure(
            prepare(
                &manifest(&home, &source, &format!("sha256 = \"{other}\"\n")),
                &mut Lockfile::default()
            )
            .await
        ),
        FetchFailure::NotFound { pinned: true }
    );
}

#[tokio::test]
async fn missing_and_foreign_artifacts_are_named() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    let digest = registry.publish("hooks/driver", "1", &driver_bytes());
    assert_eq!(
        failure(
            prepare(
                &manifest(&home, &registry.source("hooks/driver", "2"), ""),
                &mut Lockfile::default()
            )
            .await
        ),
        FetchFailure::NotFound { pinned: false }
    );

    let source = registry.source("hooks/driver", "1");
    let mut lock = Lockfile::default();
    lock.set("driver", &source, digest);
    registry.delete_blob(&digest);
    assert_eq!(
        failure(prepare(&manifest(&home, &source, ""), &mut lock).await),
        FetchFailure::NotFound { pinned: true }
    );

    registry.publish_layer("images/app", "1", b"tar", "application/vnd.oci.image.layer.v1.tar");
    let FetchFailure::NotAComponent { detail } = failure(
        prepare(
            &manifest(&home, &registry.source("images/app", "1"), ""),
            &mut Lockfile::default(),
        )
        .await,
    ) else {
        panic!("not a component error");
    };
    assert!(detail.contains("application/vnd.oci.image.layer.v1.tar"), "{detail}");
}

#[tokio::test]
async fn an_unreachable_registry_is_reported_after_retries() {
    let home = TestHome::new();
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let source = format!("oci://{closed}/hooks/driver:1");
    let fetch = prepare(&manifest(&home, &source, ""), &mut Lockfile::default()).await;
    assert_eq!(
        fetch
            .events
            .iter()
            .filter(|event| event.starts_with("retrying"))
            .count(),
        2
    );
    let Err(EngineError::Fetch(error)) = fetch.result else {
        panic!("not a fetch error");
    };
    assert!(matches!(error.failure, FetchFailure::Unreachable { .. }), "{error:?}");
    assert_eq!(error.registry, closed.to_string());
    assert!(error.hook.unwrap().location.is_some(), "points at the manifest entry");
}

#[tokio::test]
async fn hooks_sharing_a_component_fetch_it_once() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    let tools = std::fs::read(fixture("tools")).unwrap();
    registry.publish("hooks/tools", "1", &tools);
    registry.publish("hooks/driver", "1", &driver_bytes());
    let tools_source = registry.source("hooks/tools", "1");
    let text = format!(
        "{MANIFEST_HEADER}[[hook]]\nname = \"driver\"\nkind = \"driver\"\nsource = \"{}\"\n\
         [[hook]]\nname = \"a\"\nkind = \"tools\"\nsource = \"{tools_source}\"\n\
         [[hook]]\nname = \"b\"\nkind = \"tools\"\nsource = \"{tools_source}\"\n",
        registry.source("hooks/driver", "1")
    );
    let manifest = home.resolve(&text);
    let prepared = prepare(&manifest, &mut Lockfile::default()).await.result.unwrap();
    assert_eq!(prepared.fetched(), 2);
    let blob_requests = registry.paths().iter().filter(|path| path.contains("/blobs/")).count();
    assert_eq!(blob_requests, 2);
}

#[tokio::test]
async fn a_registry_default_must_be_pinned_by_the_release() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    let digest = registry.publish("aw-driver", "1", &driver_bytes());
    let source = aw_data::manifest::SourceRef::oci(registry.source("aw-driver", "1")).unwrap();
    let default = |sha256| {
        aw_data::Defaults::new(vec![aw_data::DefaultHook {
            name: "driver".into(),
            source: source.clone(),
            sha256,
            terminal: false,
        }])
    };
    let text = "[aw]\nmanifest = 1\n";
    let unpinned = home.resolve_with(text, default(None), &home.env());
    assert!(matches!(
        prepare(&unpinned, &mut Lockfile::default()).await.result,
        Err(EngineError::UnpinnedDefault { .. })
    ));

    let pinned = home.resolve_with(text, default(Some(digest)), &home.env());
    assert_eq!(pinned.hooks()[0].origin, HookOrigin::Default);
    let mut lock = Lockfile::default();
    let prepared = prepare(&pinned, &mut lock).await.result.unwrap();
    assert!(
        !prepared.lock_changed(),
        "defaults are pinned by the release, not the lock"
    );
    assert!(lock.pins().is_empty());
}

/// Several fetches of one component at once, as two aw processes sharing a
/// cache or a reload during a fetch make them: one downloads, holding the
/// partial file, and the others wait and then use what it fetched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_downloads_of_one_component_do_not_interleave() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    let digest = registry.publish("hooks/driver", "1", &driver_bytes());
    // The first download is cut and resumes after a wait, with the others
    // waiting for it all the while.
    registry.fault(Fault::CutBlob { bytes: 1000 });
    let source = registry.source("hooks/driver", "1");
    let manifest = manifest(&home, &source, "");

    let fetches = futures::future::join_all((0..4).map(|_| {
        let manifest = manifest.clone();
        async move { prepare(&manifest, &mut Lockfile::default()).await }
    }))
    .await;
    let mut downloaded = 0;
    for fetch in fetches {
        let prepared = match fetch.result {
            Ok(prepared) => prepared,
            Err(error) => panic!("a concurrent fetch failed: {error} ({error:?}); {:?}", fetch.events),
        };
        downloaded += prepared.fetched();
    }
    assert_eq!(downloaded, 1, "one fetch downloads; the others find the blob");

    let ranges: Vec<_> = registry
        .requests()
        .iter()
        .filter(|request| request.path.contains("/blobs/"))
        .map(|request| request.header("range").map(str::to_string))
        .collect();
    assert_eq!(
        ranges,
        [None, Some("bytes=1000-".to_string())],
        "one download, resumed once: nobody else wrote the partial file"
    );
    let blobs = home.aw_home().join("cache/blobs/sha256");
    assert_eq!(std::fs::read(blobs.join(digest.to_string())).unwrap(), driver_bytes());
    assert!(!blobs.join(format!("{digest}.partial")).exists());
}
