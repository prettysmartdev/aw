//! Component tests: loading components against their pins and contracts.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::pin::pin;
use std::time::Duration;

use aw_data::{Digest, Lockfile, ResolvedManifest};
use aw_engine::{ComponentStore, EngineError, FetchObserver, LockPolicy, PinnedBy, Prepared, Runtime};
use aw_test::{MANIFEST_HEADER, TestHome, fixture, hook};
use futures::future::{Either, select};

fn prepare(manifest: &ResolvedManifest, lock: &mut Lockfile, policy: LockPolicy) -> Result<Prepared, EngineError> {
    let runtime = Runtime::new().unwrap();
    let store = ComponentStore::new(&runtime, manifest.paths());
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(store.prepare(&mut manifest.clone(), lock, policy, &mut ()))
}

fn driver_only(home: &TestHome, extra: &str) -> ResolvedManifest {
    home.resolve(&format!(
        "{MANIFEST_HEADER}{}",
        hook("driver", "driver", "driver", extra)
    ))
}

/// A manifest whose driver is the component in `bytes`.
fn driver_from(home: &TestHome, bytes: &[u8]) -> ResolvedManifest {
    std::fs::write(home.work_dir().join("driver.wasm"), bytes).unwrap();
    home.resolve(&format!(
        "{MANIFEST_HEADER}[[hook]]\nname = \"driver\"\nkind = \"driver\"\npath = \"driver.wasm\"\n"
    ))
}

fn digest_of(name: &str) -> Digest {
    Digest::of(&std::fs::read(fixture(name)).unwrap())
}

#[test]
fn the_first_load_pins_every_component_and_compiles_it_once() {
    let home = TestHome::new();
    let manifest = driver_only(&home, "");
    let mut lock = Lockfile::default();
    let prepared = prepare(&manifest, &mut lock, LockPolicy::Verify).unwrap();
    assert!(prepared.lock_changed());
    assert_eq!(prepared.compiled(), 1);
    assert_eq!(lock.pins()["driver"].digest, digest_of("driver"));

    let again = prepare(&manifest, &mut lock, LockPolicy::Verify).unwrap();
    assert!(!again.lock_changed(), "an unchanged lock is not rewritten");
    assert_eq!(again.compiled(), 0, "compiled code comes from the cache");
}

#[cfg(unix)]
#[test]
fn compiled_code_is_the_users_alone_whatever_the_umask() {
    use std::os::unix::fs::PermissionsExt;
    let home = TestHome::new();
    let manifest = driver_only(&home, "");
    prepare(&manifest, &mut Lockfile::default(), LockPolicy::Verify).unwrap();
    let compiled = manifest.paths().compiled_dir();
    let file = std::fs::read_dir(&compiled).unwrap().next().unwrap().unwrap().path();
    // Not what the umask makes of a new file: one that leaves files writable
    // by the group (002) would keep the next start from loading it.
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[cfg(unix)]
#[test]
fn compiled_code_others_could_have_written_is_not_loaded() {
    use std::os::unix::fs::PermissionsExt;
    let home = TestHome::new();
    let manifest = driver_only(&home, "");
    let mut lock = Lockfile::default();
    prepare(&manifest, &mut lock, LockPolicy::Verify).unwrap();
    let compiled = manifest.paths().compiled_dir();
    let file = std::fs::read_dir(&compiled).unwrap().next().unwrap().unwrap().path();

    // Writable by its group: compiled again and replaced, not loaded.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o664)).unwrap();
    let again = prepare(&manifest, &mut lock, LockPolicy::Verify).unwrap();
    assert_eq!(again.compiled(), 1);
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o022, 0, "the replacement is the user's alone");

    // A link in its place: the same.
    let elsewhere = home.root().join("planted.cwasm");
    std::fs::rename(&file, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
    let again = prepare(&manifest, &mut lock, LockPolicy::Verify).unwrap();
    assert_eq!(again.compiled(), 1);
    assert!(!std::fs::symlink_metadata(&file).unwrap().file_type().is_symlink());

    // A compiled directory that is a link is refused outright.
    let moved = home.root().join("compiled-elsewhere");
    std::fs::rename(&compiled, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &compiled).unwrap();
    let result = prepare(&manifest, &mut lock, LockPolicy::Verify);
    assert!(matches!(result, Err(EngineError::Write { .. })));
}

/// Says when a component starts to compile.
struct Compiling(Option<futures::channel::oneshot::Sender<()>>);

impl FetchObserver for Compiling {
    fn fetching(&mut self, _: &str) {}
    fn received(&mut self, _: &str, _: u64, _: Option<u64>) {}
    fn retrying(&mut self, _: &str, _: u32, _: u32) {}
    fn fetched(&mut self, _: &str, _: Option<u64>, _: Duration) {}
    fn compiling(&mut self, _: &str) {
        if let Some(started) = self.0.take() {
            started.send(()).unwrap();
        }
    }
    fn compiled(&mut self, _: &str, _: Duration) {}
}

/// aw waits for its command and for an interrupt on one task, so preparing
/// must let that task go on while a component compiles.
#[tokio::test]
async fn an_interrupt_that_comes_while_a_component_compiles_is_seen_at_once() {
    let home = TestHome::new();
    let mut manifest = driver_only(&home, "");
    let runtime = Runtime::new().unwrap();
    let store = ComponentStore::new(&runtime, manifest.paths());
    let (started, interrupt) = futures::channel::oneshot::channel();
    let mut observer = Compiling(Some(started));
    let mut lock = Lockfile::default();
    let compiled = manifest.paths().compiled_dir();
    {
        let work = pin!(store.prepare(&mut manifest, &mut lock, LockPolicy::Verify, &mut observer));
        assert!(
            matches!(select(work, interrupt).await, Either::Right(_)),
            "the component compiled before the interrupt was seen"
        );
    }
    assert_eq!(
        std::fs::read_dir(&compiled).unwrap().count(),
        0,
        "nothing is left behind"
    );
}

#[test]
fn a_component_that_no_longer_matches_the_lock_is_rejected() {
    let home = TestHome::new();
    let manifest = driver_only(&home, "");
    let mut lock = Lockfile::default();
    let pinned = Digest::of(b"other bytes");
    lock.set("driver", &fixture("driver").display().to_string(), pinned);
    match prepare(&manifest, &mut lock, LockPolicy::Verify) {
        Err(EngineError::DigestMismatch {
            hook,
            expected,
            actual,
            pinned_by: PinnedBy::Lock,
        }) => {
            assert_eq!(hook.name, "driver");
            assert_eq!(expected, pinned);
            assert_eq!(actual, digest_of("driver"));
        }
        other => panic!("unexpected {other:?}", other = other.map(|_| ())),
    }
    assert_eq!(lock.pins()["driver"].digest, pinned, "a failed check changes nothing");

    let prepared = prepare(&manifest, &mut lock, LockPolicy::Repin).unwrap();
    assert!(prepared.lock_changed());
    assert_eq!(lock.pins()["driver"].digest, digest_of("driver"));
}

#[test]
fn a_component_that_does_not_match_its_manifest_digest_is_rejected() {
    let home = TestHome::new();
    let wrong = Digest::of(b"other bytes");
    let manifest = driver_only(&home, &format!("sha256 = \"{wrong}\""));
    match prepare(&manifest, &mut Lockfile::default(), LockPolicy::Repin) {
        Err(EngineError::DigestMismatch {
            pinned_by: PinnedBy::Manifest,
            ..
        }) => {}
        other => panic!("unexpected {other:?}", other = other.map(|_| ())),
    }
    let right = digest_of("driver");
    let manifest = driver_only(&home, &format!("sha256 = \"{right}\""));
    prepare(&manifest, &mut Lockfile::default(), LockPolicy::Verify).unwrap();
}

#[test]
fn a_missing_component_is_not_found() {
    let home = TestHome::new();
    let manifest = home.resolve(&format!(
        "{MANIFEST_HEADER}[[hook]]\nname = \"driver\"\nkind = \"driver\"\npath = \"missing.wasm\"\n"
    ));
    match prepare(&manifest, &mut Lockfile::default(), LockPolicy::Verify) {
        Err(EngineError::ComponentNotFound { hook, path }) => {
            assert_eq!(hook.name, "driver");
            assert_eq!(path, home.work_dir().join("missing.wasm"));
        }
        other => panic!("unexpected {other:?}", other = other.map(|_| ())),
    }
}

#[test]
fn core_modules_and_other_files_are_not_components() {
    for bytes in [wat::parse_str("(module)").unwrap(), b"not wasm at all".to_vec()] {
        let home = TestHome::new();
        let manifest = driver_from(&home, &bytes);
        match prepare(&manifest, &mut Lockfile::default(), LockPolicy::Verify) {
            Err(EngineError::NotAComponent { hook, .. }) => assert_eq!(hook.name, "driver"),
            other => panic!("unexpected {other:?}", other = other.map(|_| ())),
        }
    }
}

#[test]
fn wasi_0_2_components_are_rejected() {
    let home = TestHome::new();
    let bytes = wat::parse_str(
        r#"(component
            (import "wasi:cli/environment@0.2.0" (instance
                (export "get-arguments" (func (result (list string))))))
        )"#,
    )
    .unwrap();
    let manifest = driver_from(&home, &bytes);
    match prepare(&manifest, &mut Lockfile::default(), LockPolicy::Verify) {
        Err(EngineError::Wasi02 { hook, import }) => {
            assert_eq!(hook.name, "driver");
            assert_eq!(import, "wasi:cli/environment@0.2.0");
        }
        other => panic!("unexpected {other:?}", other = other.map(|_| ())),
    }
}

#[test]
fn imports_aw_does_not_provide_are_rejected() {
    let home = TestHome::new();
    let bytes = wat::parse_str(
        r#"(component
            (import "example:thing/api" (instance (export "go" (func))))
        )"#,
    )
    .unwrap();
    let manifest = driver_from(&home, &bytes);
    match prepare(&manifest, &mut Lockfile::default(), LockPolicy::Verify) {
        Err(EngineError::UnsupportedImport { import, .. }) => assert_eq!(import, "example:thing/api"),
        other => panic!("unexpected {other:?}", other = other.map(|_| ())),
    }
}

#[test]
fn components_importing_the_removed_grants_interface_are_rejected() {
    for import in ["aw:host/grants@0.1.0", "aw:host/grants@0.1.1"] {
        let home = TestHome::new();
        let bytes = wat::parse_str(format!(
            r#"(component
                (import "{import}" (instance
                    (export "schemes" (func (result (list string))))))
            )"#
        ))
        .unwrap();
        let manifest = driver_from(&home, &bytes);
        match prepare(&manifest, &mut Lockfile::default(), LockPolicy::Verify) {
            Err(error @ EngineError::RemovedImport { .. }) => {
                let message = error.to_string();
                let EngineError::RemovedImport { hook, import: got, .. } = error else {
                    unreachable!()
                };
                assert_eq!(hook.name, "driver");
                assert_eq!(got, import);
                assert!(message.contains("every grant is now enforced by aw"), "{message}");
            }
            other => panic!("unexpected {other:?}", other = other.map(|_| ())),
        }
    }
}

#[test]
fn a_component_must_export_its_kind() {
    let home = TestHome::new();
    let manifest = home.resolve(&format!("{MANIFEST_HEADER}{}", hook("driver", "driver", "input", "")));
    match prepare(&manifest, &mut Lockfile::default(), LockPolicy::Verify) {
        Err(EngineError::MissingExport { hook, interface, .. }) => {
            assert_eq!(hook.name, "driver");
            assert_eq!(interface, "aw:hooks/driver@0.2.0");
        }
        other => panic!("unexpected {other:?}", other = other.map(|_| ())),
    }
}

#[test]
fn invalid_components_are_rejected() {
    let home = TestHome::new();
    let mut bytes = std::fs::read(fixture("driver")).unwrap();
    bytes.truncate(bytes.len() / 2);
    let manifest = driver_from(&home, &bytes);
    match prepare(&manifest, &mut Lockfile::default(), LockPolicy::Verify) {
        Err(EngineError::InvalidComponent { hook, .. }) => assert_eq!(hook.name, "driver"),
        other => panic!("unexpected {other:?}", other = other.map(|_| ())),
    }
}
