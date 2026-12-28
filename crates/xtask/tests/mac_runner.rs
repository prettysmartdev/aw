//! Tests of `scripts/mac-runner.sh`, offline and on any Unix: with stand-ins
//! for macOS, GitHub, the image registry and Tart on `PATH`, and a home in a
//! temporary directory. `AW_TEST_BASH` names another bash to run it with, such
//! as a 3.2 on Linux; on macOS `/bin/bash` is one.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

const TOKEN: &str = "github_pat_TESTTOKEN123";
const JIT: &str = "JIT-SECRET-CONFIG";
const REPO: &str = "prettysmartdev/aw";
const IMAGE: &str = "ghcr.io/cirruslabs/macos-tahoe-base";
const RUNNER: &str = "2.340.0";
/// How long anything may take before a test fails.
const PATIENCE: Duration = Duration::from_secs(60);

// --- the stand-ins ---
// They keep their state in files in $FAKE, and log their arguments in
// $FAKE/calls.

const UNAME: &str = r#"#!/bin/sh
case $1 in -s) echo Darwin ;; -m) echo arm64 ;; esac
"#;

const SW_VERS: &str = r#"#!/bin/sh
cat "$FAKE/os"
"#;

const SYSCTL: &str = r#"#!/bin/sh
case $2 in
  hw.memsize) echo $(($(cat "$FAKE/memory") * 1073741824)) ;;
  hw.ncpu) echo 8 ;;
esac
"#;

const DF: &str = r#"#!/bin/sh
echo "Filesystem 1024-blocks Used Available Capacity Mounted on"
echo "/dev/disk3s5 0 0 $((200 * 1048576)) 0% /"
"#;

const CODESIGN: &str = "#!/bin/sh\nexit 0\n";

/// Ends with the process it is given; there is nothing to keep awake here.
const CAFFEINATE: &str = "#!/bin/sh\nexit 0\n";

const SECURITY: &str = r#"#!/bin/sh
printf '%s\n' "security $*" >> "$FAKE/calls"
case $1 in
  find-generic-password) [ -f "$FAKE/token" ] || exit 44; cat "$FAKE/token" ;;
  delete-generic-password) rm -f "$FAKE/token" ;;
esac
"#;

/// An agent is a file in `loaded`, which holds the process a test runs for
/// it, if any: like launchd, `bootout` ends that with a SIGTERM. Nothing here
/// starts the agent's program: the tests do.
const LAUNCHCTL: &str = r#"#!/bin/sh
printf '%s\n' "launchctl $*" >> "$FAKE/calls"
agent=$FAKE/loaded/${2##*/}
case $1 in
  print | kickstart) [ -e "$agent" ] ;;
  bootstrap) : > "$FAKE/loaded/$(basename "$3" .plist)" ;;
  bootout)
    [ -e "$agent" ] || exit 3
    [ ! -s "$agent" ] || kill -TERM "$(cat "$agent")"
    rm -f "$agent" ;;
esac
"#;

/// GitHub, the registry and the download sites. What arrives on standard
/// input goes to `curl.stdin`, apart from the arguments.
const CURL: &str = r#"#!/bin/sh
printf '%s\n' "curl $*" >> "$FAKE/calls"
out='' code='' method=GET
for a in "$@"; do url=$a; done
while [ $# -gt 0 ]; do
  case $1 in
    --config) cat >> "$FAKE/curl.stdin" ;;
    -o) out=$2; shift ;;
    -w) code=1; shift ;;
    -X) method=$2; shift ;;
  esac
  shift
done
status=200 body=''
case "$method $url" in
  "GET https://api.github.com/repos/actions/runner/releases/latest") body=$(cat "$FAKE/release.json") ;;
  "GET https://ghcr.io/token?"*) body='{"token":"anon+token/x="}' ;;
  "GET https://ghcr.io/v2/"*"/manifests/"*) cp "$FAKE/manifest.json" "$out" || exit 22; exit 0 ;;
  "GET https://github.com/"*"/releases/download/"* | "GET https://static.rust-lang.org/"*)
    cp "$FAKE/downloads/${url##*/}" "$out" || exit 22; exit 0 ;;
  "POST "*"/actions/runners/generate-jitconfig")
    if [ -f "$FAKE/register.status" ]; then
      status=$(cat "$FAKE/register.status") body='{"message":"Resource not accessible"}'
    else
      status=201 body='{"runner":{"id":7},"encoded_jit_config":"JIT-SECRET-CONFIG"}'
    fi ;;
  "DELETE "*"/actions/runners/"*)
    status=$(cat "$FAKE/delete.status")
    echo "${url##*/} $status" >> "$FAKE/deleted" ;;
  "GET "*"/actions/runners/"[0-9]*) body="{\"id\":7,\"busy\":$(cat "$FAKE/busy")}" ;;
  "GET "*"/actions/runners?"*) body=$(cat "$FAKE/runners.json") ;;
  "GET "*"/fork-pr-contributor-approval") body="{\"approval_policy\":\"$(cat "$FAKE/policy")\"}" ;;
  *) status=404 body='{"message":"Not Found"}' ;;
esac
printf '%s' "$body"
[ -z "$code" ] || printf '\n%s' "$status"
"#;

/// A VM is a directory in `vms`; one that runs holds `running`. The runner
/// waits for a job while `no-job` exists, and the job lasts while `job-hangs`
/// does. Every loop ends with the directory.
const TART: &str = r#"#!/bin/sh
printf '%s\n' "tart $*" >> "$FAKE/calls"
cmd=$1
shift
for last in "$@"; do :; done
vm=$FAKE/vms/${last:-}
case $cmd in
  clone) mkdir "$vm" ;;
  run)
    touch "$vm/running"
    while [ -e "$vm/running" ]; do sleep 0.1; done ;;
  exec)
    [ "$1" = -i ] || { [ -e "$FAKE/vms/$1/running" ]; exit; }
    vm=$FAKE/vms/$2
    cat > "$FAKE/jit.received"
    echo "Listening for Jobs"
    while [ -e "$FAKE/no-job" ] && [ -e "$vm/running" ]; do sleep 0.1; done
    [ -e "$vm/running" ] || exit 1
    echo "2026-12-28 12:00:05Z: Running job: build (macos-latest)"
    while [ -e "$FAKE/job-hangs" ] && [ -e "$vm/running" ]; do sleep 0.1; done
    [ -e "$vm/running" ] || exit 1
    echo "job completed" >> "$FAKE/calls"
    echo "2026-12-28 12:09:00Z: Job build (macos-latest) completed with result: Succeeded" ;;
  stop) rm "$vm/running" ;;
  delete) [ ! -d "$vm" ] || rm -rf "$vm" ;;
  list)
    printf '[' sep=''
    for d in "$FAKE/vms"/*/; do
      [ -d "$d" ] || continue
      state=stopped
      [ ! -e "$d/running" ] || state=running
      printf '%s{"Name":"%s","State":"%s"}' "$sep" "$(basename "$d")" "$state"
      sep=,
    done
    echo ']' ;;
esac
"#;

/// What the Tart download holds: the stand-in above.
const TART_APP: &str = "#!/bin/sh\nexec \"$FAKE/bin/tart\" \"$@\"\n";

// --- the fixture ---

fn write_executable(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap();
}

fn sha256(path: &Path) -> String {
    let output = Command::new("shasum").args(["-a", "256"]).arg(path).output().unwrap();
    assert!(output.status.success(), "shasum {}", path.display());
    String::from_utf8(output.stdout).unwrap()[..64].to_string()
}

fn tar(archive: &Path, dir: &Path, member: &str) {
    let status = Command::new("tar")
        .arg("-czf")
        .arg(archive)
        .arg("-C")
        .arg(dir)
        .arg(member)
        .status()
        .unwrap();
    assert!(status.success());
}

/// Every file and directory under `dir`, with the contents of the files.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(tree(&path));
            all.insert(path, Vec::new());
        } else if let Ok(contents) = fs::read(&path) {
            // One that is gone by now is a temporary file of a running script.
            all.insert(path, contents);
        }
    }
    all
}

/// Polls until `done`, and fails the test when it takes too long.
#[track_caller]
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A 16 GB Mac on macOS 26 with nothing set up.
struct Mac {
    dir: TempDir,
}

impl Mac {
    fn new() -> Self {
        let mac = Self {
            dir: TempDir::new().unwrap(),
        };
        for dir in ["bin", "downloads", "home", "loaded", "stage", "tmp", "usr", "vms"] {
            fs::create_dir(mac.path(dir)).unwrap();
        }
        for (name, text) in [
            ("uname", UNAME),
            ("sw_vers", SW_VERS),
            ("sysctl", SYSCTL),
            ("df", DF),
            ("codesign", CODESIGN),
            ("caffeinate", CAFFEINATE),
            ("security", SECURITY),
            ("launchctl", LAUNCHCTL),
            ("curl", CURL),
            ("tart", TART),
        ] {
            write_executable(&mac.path("bin").join(name), text);
        }
        mac.set("os", "26.1\n");
        mac.set("memory", "16\n");
        mac.set("calls", "");
        mac.set("busy", "false\n");
        mac.set("delete.status", "204\n");
        mac.set("runners.json", r#"{"runners":[]}"#);
        mac.set("policy", "first_time_contributors\n");
        mac.publish_runner(RUNNER);
        mac.publish_image("2026-12-01");

        let app = mac.path("stage/tart.app/Contents/MacOS");
        fs::create_dir_all(&app).unwrap();
        write_executable(&app.join("tart"), TART_APP);
        tar(&mac.path("downloads/tart.tar.gz"), &mac.path("stage"), "tart.app");
        mac.set("stage/softnet", "softnet\n");
        tar(&mac.path("downloads/softnet.tar.gz"), &mac.path("stage"), "softnet");
        mac.set("downloads/rustup-init", "rustup\n");
        mac.copy_script();
        mac
    }

    /// One that `setup` has set up.
    fn ready() -> Self {
        let mac = Self::new();
        mac.allow();
        let setup = mac.setup();
        assert_eq!(setup.code, Some(0), "{}", setup.text);
        mac.set("calls", "");
        mac
    }

    /// Does what setup leaves to a person: stores the token, and installs
    /// Softnet as root (here as this user).
    fn allow(&self) {
        self.set("token", TOKEN);
        let softnet = self.path("usr/softnet");
        fs::copy(self.path("stage/softnet"), &softnet).unwrap();
        fs::set_permissions(&softnet, Permissions::from_mode(0o4755)).unwrap();
    }

    /// The script, with the pinned checksums replaced by the fixtures'.
    fn copy_script(&self) {
        let mut script = fs::read_to_string(script()).unwrap();
        for (name, file) in [
            ("TART_SHA256", "tart.tar.gz"),
            ("SOFTNET_SHA256", "softnet.tar.gz"),
            ("RUSTUP_SHA256", "rustup-init"),
        ] {
            let sum = sha256(&self.path("downloads").join(file));
            let line = format!("\n{name}={}\n", pin(name));
            assert_eq!(script.matches(&line).count(), 1, "{name}");
            script = script.replace(&line, &format!("\n{name}={sum}\n"));
        }
        write_executable(&self.path("mac-runner.sh"), &script);
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// `name` in the script's own directory.
    fn home(&self, name: &str) -> PathBuf {
        self.path("home/.mac-runner").join(name)
    }

    /// Sets a file of the stand-ins, whole at once: they may be reading it.
    fn set(&self, name: &str, text: &str) {
        let part = self.path("tmp/part");
        fs::write(&part, text).unwrap();
        fs::rename(&part, self.path(name)).unwrap();
    }

    fn unset(&self, name: &str) {
        fs::remove_file(self.path(name)).unwrap();
    }

    fn get(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    fn slot(&self, slot: &str, name: &str) -> String {
        fs::read_to_string(self.home("slots").join(slot).join(name)).unwrap_or_default()
    }

    /// Waits until the loop of `slot` says it is `doing` something.
    #[track_caller]
    fn wait_for_slot(&self, slot: &str, doing: &str) {
        wait_until(&format!("slot {slot} to be {doing}"), || {
            self.slot(slot, "state").starts_with(doing)
        });
    }

    /// The logged calls that start with `prefix`.
    fn calls(&self, prefix: &str) -> Vec<String> {
        self.get("calls")
            .lines()
            .filter(|call| call.starts_with(prefix))
            .map(str::to_string)
            .collect()
    }

    fn vms(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.path("vms"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// Makes `version` the latest runner release.
    fn publish_runner(&self, version: &str) {
        let name = archive(version);
        self.set(&format!("downloads/{name}"), &format!("runner {version}\n"));
        let sum = sha256(&self.path("downloads").join(&name));
        self.publish_release(version, &sum, &sum);
    }

    fn publish_release(&self, version: &str, digest: &str, noted: &str) {
        let release = serde_json::json!({
            "tag_name": format!("v{version}"),
            "body": format!("- <!-- BEGIN SHA osx-arm64 -->{noted}<!-- END SHA osx-arm64 -->"),
            "assets": [{ "name": archive(version), "digest": format!("sha256:{digest}") }],
        });
        self.set("release.json", &release.to_string());
    }

    /// Makes an image built on `day` the latest: its reference by digest.
    fn publish_image(&self, day: &str) -> String {
        let time = format!("{day}T10:00:00Z");
        let manifest = serde_json::json!({ "annotations": { "org.cirruslabs.tart.upload-time": time } });
        self.set("manifest.json", &manifest.to_string());
        format!("{IMAGE}@sha256:{}", sha256(&self.path("manifest.json")))
    }

    fn start(&self, env: &[(&str, &str)], args: &[&str]) -> Running {
        self.spawn("mac-runner.sh", env, args)
    }

    /// The loop of `slot`, from the installed script, as launchd runs it.
    fn serve(&self, slot: &str) -> Running {
        self.spawn("home/.mac-runner/bin/mac-runner.sh", &[], &["serve", slot])
    }

    /// Runs the copy `script` of the script. Its path is relative: the script
    /// looks for itself in `ps`, which may cut a long line.
    fn spawn(&self, script: &str, env: &[(&str, &str)], args: &[&str]) -> Running {
        let (file, log) = tempfile::Builder::new()
            .prefix("output-")
            .tempfile_in(self.path("tmp"))
            .unwrap()
            .keep()
            .unwrap();
        let bash = std::env::var("AW_TEST_BASH").unwrap_or_else(|_| "/bin/bash".to_string());
        let path = format!("{}:{}", self.path("bin").display(), std::env::var("PATH").unwrap());
        let child = Command::new(bash)
            .arg(script)
            .args(args)
            .env_clear()
            .env("PATH", path)
            .env("FAKE", self.dir.path())
            .env("HOME", self.path("home"))
            .env("TMPDIR", self.path("tmp"))
            .env("MAC_RUNNER_HOME", self.path("home/.mac-runner"))
            .env("MAC_RUNNER_SOFTNET_BIN", self.path("usr/softnet"))
            .env("MAC_RUNNER_POLL", "0.1")
            .env("MAC_RUNNER_FAIL_SLEEP", "0.1")
            .env("MAC_RUNNER_MINUTE", "1")
            .env("NO_COLOR", "1")
            .envs(env.iter().copied())
            .current_dir(self.dir.path())
            .stdin(Stdio::null())
            .stdout(file.try_clone().unwrap())
            .stderr(file)
            .process_group(0)
            .spawn()
            .unwrap();
        Running { child, log }
    }

    fn run(&self, args: &[&str]) -> Done {
        self.start(&[], args).finish()
    }

    fn setup(&self) -> Done {
        self.setup_with(&[])
    }

    fn setup_with(&self, env: &[(&str, &str)]) -> Done {
        let mut all = vec![("MAC_RUNNER_REPO", REPO)];
        all.extend(env);
        self.start(&all, &["setup"]).finish()
    }

    /// Fails if the token or the runner's configuration is on a command line
    /// or in a file of the script's.
    #[track_caller]
    fn assert_no_secrets(&self) {
        let calls = self.get("calls");
        let files = tree(&self.home(""));
        assert!(files.len() > 10, "{files:?}");
        for secret in [TOKEN, JIT] {
            assert!(!calls.contains(secret), "{secret} is on a command line: {calls}");
            for (path, contents) in &files {
                let contents = String::from_utf8_lossy(contents);
                assert!(!contents.contains(secret), "{secret} is in {}", path.display());
            }
        }
    }
}

/// The script while it runs, in a process group of its own, which is killed
/// if a test ends first.
struct Running {
    child: Child,
    log: PathBuf,
}

struct Done {
    code: Option<i32>,
    /// Standard output and standard error, as a terminal shows them.
    text: String,
}

impl Running {
    fn text(&self) -> String {
        String::from_utf8_lossy(&fs::read(&self.log).unwrap()).into_owned()
    }

    fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    #[track_caller]
    fn wait_for(&self, text: &str) {
        let deadline = Instant::now() + PATIENCE;
        while !self.text().contains(text) {
            assert!(Instant::now() < deadline, "no {text:?} in: {}", self.text());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[track_caller]
    fn finish(mut self) -> Done {
        let deadline = Instant::now() + PATIENCE;
        while self.is_running() {
            assert!(Instant::now() < deadline, "still running after: {}", self.text());
            std::thread::sleep(Duration::from_millis(20));
        }
        Done {
            code: self.child.wait().unwrap().code(),
            text: self.text(),
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // Once the script is reaped its group may be another's.
        if matches!(self.child.try_wait(), Ok(None)) {
            let group = format!("-{}", self.child.id());
            let _ = Command::new("kill").args(["-KILL", "--", &group]).status();
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Done {
    /// Fails unless the script exited with `code` and said each of `texts`.
    #[track_caller]
    fn assert(&self, code: i32, texts: &[&str]) {
        assert_eq!(self.code, Some(code), "{}", self.text);
        for text in texts {
            assert!(self.text.contains(text), "no {text:?} in: {}", self.text);
        }
    }

    #[track_caller]
    fn assert_silent_on(&self, text: &str) {
        assert!(!self.text.contains(text), "{text:?} in: {}", self.text);
    }
}

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/mac-runner.sh")
}

/// The value the script pins as `name`.
fn pin(name: &str) -> String {
    let script = fs::read_to_string(script()).unwrap();
    let prefix = format!("{name}=");
    script
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap()
        .to_string()
}

fn archive(version: &str) -> String {
    format!("actions-runner-osx-arm64-{version}.tar.gz")
}

// --- setup ---

#[test]
fn setup_without_a_repository_says_how_to_set_one() {
    let mac = Mac::new();
    mac.run(&["setup"]).assert(
        1,
        &[
            "no repository is set",
            "run: MAC_RUNNER_REPO=<owner>/<name> scripts/mac-runner.sh setup",
        ],
    );
    assert!(!mac.home("").exists());
}

#[test]
fn setup_reports_every_problem_at_once_and_a_second_setup_changes_nothing() {
    let mac = Mac::new();
    let staged = mac.home(&format!("tools/softnet-{}/softnet", pin("SOFTNET_VERSION")));
    let sudo = format!(
        "sudo mkdir -p {} && sudo install -o root -m 4755 {} {}\n",
        mac.path("usr").display(),
        staged.display(),
        mac.path("usr/softnet").display()
    );
    mac.setup().assert(
        1,
        &[
            "no GitHub token for prettysmartdev/aw in the keychain",
            "run: scripts/mac-runner.sh token",
            "is not installed as root",
            &sudo,
            "2 problem(s).",
        ],
    );

    mac.allow();
    mac.setup().assert(0, &["can manage the runners of prettysmartdev/aw"]);

    mac.set("calls", "");
    let before = tree(&mac.path("home"));
    mac.setup().assert(0, &["Nothing to change."]);
    let calls = mac.get("calls");
    assert!(calls.contains("curl "), "{calls}");
    for call in [" -o ", "tart ", "launchctl "] {
        assert!(!calls.contains(call), "{call:?} in: {calls}");
    }
    assert!(tree(&mac.path("home")) == before, "the second setup changed a file");
}

#[test]
fn softnet_that_is_not_setuid_or_not_the_pinned_one_is_not_accepted() {
    let mac = Mac::ready();
    let softnet = mac.path("usr/softnet");
    fs::set_permissions(&softnet, Permissions::from_mode(0o755)).unwrap();
    mac.setup().assert(1, &["is not installed as root"]);
    mac.run(&["test-job"]).assert(1, &["Softnet is not installed as root"]);

    fs::write(&softnet, "another\n").unwrap();
    fs::set_permissions(&softnet, Permissions::from_mode(0o4755)).unwrap();
    mac.setup().assert(1, &["is not installed as root"]);
    assert!(mac.calls("tart ").is_empty());
}

#[test]
fn a_tart_download_with_another_checksum_is_refused() {
    let mac = Mac::new();
    mac.allow();
    mac.set("downloads/tart.tar.gz", "tampered\n");
    mac.setup()
        .assert(1, &["checksum mismatch for", "could not install Tart", "1 problem(s)."]);
    let left = tree(&mac.home(""));
    assert!(!left.values().any(|contents| contents == b"tampered\n"), "{left:?}");
    assert!(!mac.home(&format!("tools/tart-{}", pin("TART_VERSION"))).exists());
    assert!(!mac.home("bin/tart").exists());
}

#[test]
fn a_runner_download_with_another_checksum_is_refused() {
    let mac = Mac::new();
    mac.allow();
    mac.set(&format!("downloads/{}", archive(RUNNER)), "tampered\n");
    mac.setup().assert(
        1,
        &[
            "checksum mismatch for",
            "could not download runner 2.340.0",
            "1 problem(s).",
        ],
    );
    let left = tree(&mac.home(""));
    assert!(!left.values().any(|contents| contents == b"tampered\n"), "{left:?}");
    assert!(!mac.home("runner.version").exists());
}

#[test]
fn a_runner_release_with_two_checksums_is_refused() {
    let mac = Mac::new();
    mac.allow();
    let sum = sha256(&mac.path("downloads").join(archive(RUNNER)));
    mac.publish_release(RUNNER, &sum, &"0".repeat(64));
    mac.setup().assert(
        1,
        &["could not read the latest runner release or its checksum from GitHub"],
    );
    let calls = mac.get("calls");
    assert!(!calls.contains(&archive(RUNNER)), "{calls}");
    assert!(!mac.home("runner.version").exists());
}

#[test]
fn memory_picks_how_many_vms_run() {
    for (memory, vms) in [("8", "1"), ("16", "2")] {
        let mac = Mac::new();
        mac.allow();
        mac.set("memory", memory);
        mac.setup().assert(0, &[&format!("{memory} GB, 8 cores: {vms} VM(s)")]);
        let config = mac.get("home/.mac-runner/config");
        assert!(config.contains(&format!("\nVMS={vms}\n")), "{config}");
    }

    let mac = Mac::new();
    mac.set("memory", "8");
    mac.setup_with(&[("MAC_RUNNER_VMS", "2")])
        .assert(1, &["two VMs need 16 GB of memory: this Mac has 8"]);
    assert!(!mac.home("").exists());
}

#[test]
fn a_macos_too_old_for_softnet_is_offered_nat() {
    let mac = Mac::new();
    mac.set("token", TOKEN);
    mac.set("os", "15.5\n");
    mac.setup().assert(
        1,
        &[
            "needs macOS 26 (this is 15.5)",
            "accept that jobs can reach the local network:",
            "MAC_RUNNER_NETWORK=nat scripts/mac-runner.sh setup",
        ],
    );
    assert!(!mac.home("").exists());

    mac.setup_with(&[("MAC_RUNNER_NETWORK", "nat")])
        .assert(0, &["! network: nat. A job can reach this Mac and its local network"]);
    let calls = mac.get("calls");
    assert!(!calls.contains("softnet"), "{calls}");
    mac.run(&["status"])
        .assert(0, &["! network   nat: a job can reach this Mac and its local network"]);
}

// --- test-job ---

#[test]
fn a_test_job_runs_in_a_vm_that_is_then_gone_and_shows_no_secret() {
    let mac = Mac::ready();
    mac.set("job-hangs", "");
    let running = mac.start(&[], &["test-job"]);
    mac.wait_for_slot("test", "running build");
    assert_eq!(mac.vms().len(), 1);
    mac.assert_no_secrets();
    mac.run(&["start"]).assert(1, &["a test-job is running"]);
    mac.unset("job-hangs");
    let done = running.finish();
    done.assert(
        0,
        &[
            "running job: build (macos-latest)",
            "a job ran here: Job build (macos-latest) completed with result: Succeeded",
        ],
    );

    assert!(mac.vms().is_empty(), "{:?}", mac.vms());
    assert_eq!(mac.get("deleted"), "7 204\n");
    let calls = mac.calls("curl ");
    let deletes: Vec<&String> = calls.iter().filter(|call| call.contains(" -X DELETE ")).collect();
    assert!(
        matches!(&deletes[..], [call] if call.ends_with("/repos/prettysmartdev/aw/actions/runners/7")),
        "{deletes:?}"
    );

    // The secrets went where they belong, on standard input, and only there.
    assert_eq!(mac.get("jit.received"), format!("{JIT}\n"));
    assert!(mac.get("curl.stdin").contains(TOKEN));
    mac.assert_no_secrets();
    done.assert_silent_on(TOKEN);
    done.assert_silent_on(JIT);

    let runs = mac.calls("tart run ");
    assert_eq!(runs.len(), 1, "{runs:?}");
    let share = format!(" --dir=share:{}:ro ", mac.home("share").display());
    for option in [
        " --no-graphics ",
        " --net-softnet ",
        " --net-softnet-block=out @host ",
        &share,
    ] {
        assert!(runs[0].contains(option), "no {option:?} in: {}", runs[0]);
    }
    assert_eq!(runs[0].matches("--dir").count(), 1, "{}", runs[0]);
}

#[test]
fn a_test_job_that_gets_no_job_gives_up_after_its_wait() {
    let mac = Mac::ready();
    mac.set("no-job", "");
    mac.run(&["test-job", "--wait", "1"]).assert(
        3,
        &[
            "waiting up to 1 minute(s)",
            "no job arrived in 1 minute(s)",
            "GitHub does not send it here",
            "use a label of your own",
        ],
    );
    assert_eq!(mac.calls("tart exec -i ").len(), 1);
    assert!(mac.vms().is_empty(), "{:?}", mac.vms());
    assert_eq!(mac.get("deleted"), "7 204\n");
}

/// Once the wait is over the runner is removed, unless it has a job by then:
/// GitHub says it is busy, or refuses to remove it.
#[test]
fn a_job_that_arrives_as_the_wait_ends_still_runs() {
    for (busy, delete, deletes, says) in [
        ("true", "204", 0, "has a job by now"),
        ("false", "422", 1, "still waiting"),
    ] {
        let mac = Mac::ready();
        mac.set("no-job", "");
        mac.set("busy", busy);
        mac.set("delete.status", delete);
        let mut running = mac.start(&[], &["test-job", "--wait", "1"]);
        running.wait_for(says);
        // It asks again and again, and leaves the VM alone.
        let asked = || {
            let calls = mac.calls("curl ");
            calls.iter().filter(|call| call.ends_with("/actions/runners/7")).count()
        };
        let before = asked();
        wait_until("another refusal", || asked() >= before + 3);
        assert!(running.is_running());
        assert_eq!(mac.vms().len(), 1);
        assert!(mac.calls("tart stop ").is_empty() && mac.calls("tart delete ").is_empty());
        assert_eq!(mac.get("deleted").lines().count().min(1), deletes);

        mac.set("job-hangs", "");
        mac.unset("no-job");
        mac.wait_for_slot("test", "running build");
        mac.set("delete.status", "204");
        mac.unset("job-hangs");
        running.finish().assert(0, &["a job ran here"]);
        assert!(mac.vms().is_empty(), "{:?}", mac.vms());
        assert!(mac.get("deleted").ends_with("7 204\n"));
    }
}

#[test]
fn a_test_job_whose_vm_dies_during_the_job_fails() {
    let mac = Mac::ready();
    mac.set("job-hangs", "");
    let running = mac.start(&[], &["test-job"]);
    mac.wait_for_slot("test", "running build");
    let vm = mac.vms().remove(0);
    mac.unset(&format!("vms/{vm}/running"));
    let done = running.finish();
    done.assert(
        1,
        &[
            "lost during the job: build (macos-latest)",
            "the VM or the runner failed",
        ],
    );
    done.assert_silent_on("a job ran here");
    assert!(mac.vms().is_empty(), "{:?}", mac.vms());
    assert_eq!(mac.get("deleted"), "7 204\n");
}

#[test]
fn a_test_job_is_refused_beside_the_service_and_with_invalid_options() {
    let mac = Mac::ready();
    for labels in ["two words", "a,,b", "x;y"] {
        mac.run(&["test-job", "--labels", labels])
            .assert(1, &["--labels takes names separated by commas"]);
    }
    for minutes in ["0", "soon", "1.5"] {
        mac.run(&["test-job", "--wait", minutes])
            .assert(1, &["--wait takes a number of minutes"]);
    }
    for option in ["--labels", "--wait", "--other"] {
        mac.run(&["test-job", option])
            .assert(2, &["scripts/mac-runner.sh test-job"]);
    }
    mac.run(&["start"]).assert(0, &["started 2 slot(s)"]);
    mac.run(&["test-job"])
        .assert(1, &["the service is started", "run: scripts/mac-runner.sh stop"]);
    let calls = mac.get("calls");
    assert!(
        !calls.contains("tart clone ") && !calls.contains("generate-jitconfig"),
        "{calls}"
    );
}

#[test]
fn a_refused_registration_leaves_no_vm() {
    let mac = Mac::ready();
    mac.set("register.status", "403\n");
    mac.run(&["test-job"]).assert(
        1,
        &[
            "GitHub did not register the runner (HTTP 403 Resource not accessible)",
            "the VM or the runner failed",
        ],
    );
    assert_eq!(mac.calls("tart clone ").len(), 1);
    assert!(mac.calls("tart exec -i ").is_empty());
    assert!(mac.vms().is_empty(), "{:?}", mac.vms());
    assert_eq!(mac.get("deleted"), "");
    assert_eq!(mac.slot("test", "runner"), "");
}

#[test]
fn what_a_crash_left_in_a_slot_is_removed_and_nothing_else() {
    let mac = Mac::ready();
    for vm in ["mac-runner-test-1", "mac-runner-1-1", "my-own"] {
        fs::create_dir(mac.path("vms").join(vm)).unwrap();
    }
    let runner = |id: u32, name: &str| {
        serde_json::json!({
            "id": id, "name": name, "status": "offline", "busy": false, "labels": []
        })
    };
    let runners = serde_json::json!({ "runners": [
        runner(3, "mac-runner-test-1"),
        runner(4, "mac-runner-1-1"),
        runner(5, "my-own"),
    ] });
    mac.set("runners.json", &runners.to_string());
    mac.run(&["test-job"]).assert(
        0,
        &[
            "deleted the leftover VM mac-runner-test-1",
            "removed the leftover registration mac-runner-test-1",
        ],
    );
    assert_eq!(mac.vms(), ["mac-runner-1-1", "my-own"]);
    assert_eq!(mac.get("deleted"), "3 204\n7 204\n");
}

// --- the service ---

#[test]
fn stop_waits_for_the_running_job() {
    let mac = Mac::ready();
    mac.set("job-hangs", "");
    let mut serve = mac.serve("1");
    mac.wait_for_slot("1", "running build");

    // Interrupted, it leaves the service as it was.
    let stop = mac.start(&[], &["stop"]);
    stop.wait_for("waiting for the VMs to finish");
    assert!(mac.home("stopping").exists());
    let pid = stop.child.id().to_string();
    assert!(Command::new("kill").args(["-TERM", &pid]).status().unwrap().success());
    stop.finish().assert(130, &[]);
    assert!(!mac.home("stopping").exists());
    assert!(serve.is_running());

    let mut stop = mac.start(&[], &["stop"]);
    stop.wait_for("waiting for the VMs to finish");
    assert!(stop.is_running());
    assert_eq!(mac.vms().len(), 1);
    mac.unset("job-hangs");
    serve.finish().assert(0, &["slot 1 stopped"]);
    stop.finish()
        .assert(0, &["stopped: no VM, no registered runner, nothing in launchd"]);

    assert!(mac.vms().is_empty(), "{:?}", mac.vms());
    assert_eq!(mac.get("deleted"), "7 204\n");
    // The VM was left alone until the job was done, and no other followed.
    assert_eq!(mac.calls("tart clone ").len(), 1);
    let calls = mac.get("calls");
    let at = |text: &str| calls.find(text).unwrap_or_else(|| panic!("no {text:?} in: {calls}"));
    assert!(at("job completed") < at("tart stop "), "{calls}");
    assert!(at("job completed") < at("tart delete "), "{calls}");
}

#[test]
fn stop_now_ends_the_running_job() {
    // Whether launchd signals the loop, or it is one launchd does not know.
    for agent in [true, false] {
        let mac = Mac::ready();
        mac.set("job-hangs", "");
        mac.run(&["start"]).assert(0, &["started 2 slot(s)"]);
        let serve = mac.serve("1");
        if agent {
            mac.set("loaded/dev.prettysmart.mac-runner.1", &serve.child.id().to_string());
        }
        mac.wait_for_slot("1", "running build");
        let stop = mac.start(&[], &["stop", "--now"]);
        // Exits 0, or launchd would start it again.
        serve.finish().assert(0, &[]);
        stop.finish()
            .assert(0, &["stopped: no VM, no registered runner, nothing in launchd"]);
        assert!(mac.vms().is_empty(), "{:?}", mac.vms());
        assert!(mac.get("deleted").starts_with("7 204\n"));
        let calls = mac.get("calls");
        assert!(!calls.contains("job completed"), "{calls}");
    }
}

#[test]
fn stop_names_a_registration_it_could_not_remove() {
    let mac = Mac::ready();
    let runners = serde_json::json!({ "runners": [
        { "id": 4, "name": "mac-runner-1-1", "status": "online", "busy": true, "labels": [] },
    ] });
    mac.set("runners.json", &runners.to_string());
    mac.set("delete.status", "422\n");
    let stop = mac.run(&["stop"]);
    stop.assert(0, &["GitHub still lists: mac-runner-1-1"]);
    stop.assert_silent_on("no registered runner");
}

#[test]
fn start_loads_the_installed_script_and_stop_removes_it() {
    let mac = Mac::ready();
    mac.run(&["start"]).assert(0, &["started 2 slot(s)"]);
    let agents = mac.path("home/Library/LaunchAgents");
    let installed = mac.home("bin/mac-runner.sh");
    assert_eq!(
        fs::read(&installed).unwrap(),
        fs::read(mac.path("mac-runner.sh")).unwrap()
    );
    let checkout = format!("<string>{}</string>", mac.path("mac-runner.sh").display());
    for slot in ["1", "2"] {
        let name = format!("dev.prettysmart.mac-runner.{slot}");
        let plist = fs::read_to_string(agents.join(format!("{name}.plist"))).unwrap();
        let command = format!(
            "<string>/bin/bash</string><string>{}</string><string>serve</string><string>{slot}</string>",
            installed.display()
        );
        assert!(plist.contains(&command), "{plist}");
        assert!(!plist.contains(&checkout), "{plist}");
        assert!(mac.path("loaded").join(name).exists());
    }
    assert_eq!(tree(&agents).len(), 2);

    // Agents whose loops run are left as they are.
    mac.set("no-job", "");
    let loops = ["1", "2"].map(|slot| {
        let serve = mac.serve(slot);
        mac.wait_for_slot(slot, "waiting for a job");
        serve
    });
    mac.set("calls", "");
    mac.setup()
        .assert(0, &["slot 2: running under launchd", "Nothing to change."]);
    let launchctl = mac.calls("launchctl ");
    assert!(
        launchctl.iter().all(|call| call.starts_with("launchctl print ")),
        "{launchctl:?}"
    );

    let stop = mac.start(&[], &["stop"]);
    for serve in loops {
        serve.finish().assert(0, &["no job: removed ", " stopped"]);
    }
    stop.finish().assert(0, &["nothing in launchd"]);
    assert!(mac.vms().is_empty(), "{:?}", mac.vms());
    assert!(tree(&agents).is_empty());
    assert!(tree(&mac.path("loaded")).is_empty());
    assert!(!mac.home("enabled").exists() && !mac.home("stopping").exists());
}

#[test]
fn start_restarts_a_loop_that_is_gone() {
    let mac = Mac::ready();
    mac.run(&["start"]).assert(0, &["loaded slot 2 in launchd"]);
    mac.set("calls", "");
    mac.run(&["start"]).assert(0, &["restarted slot 1", "restarted slot 2"]);
    assert_eq!(mac.calls("launchctl kickstart ").len(), 2);
    assert!(mac.calls("launchctl boot").is_empty(), "{}", mac.get("calls"));
}

// --- upgrade ---

#[test]
fn upgrade_raises_the_runner_and_the_image() {
    let mac = Mac::ready();
    let mut old_image = mac.publish_image("2026-12-01");
    let mut old_runner = RUNNER;
    for (version, day) in [("2.341.0", "2027-01-02"), ("2.342.0", "2027-02-02")] {
        mac.publish_runner(version);
        let image = mac.publish_image(day);
        // Setup says so, and changes nothing.
        mac.setup().assert(
            0,
            &[&format!("runner {old_runner}: {version} is out"), "Nothing to change."],
        );
        mac.set("calls", "");
        let upgrade = mac.run(&["upgrade"]);
        upgrade.assert(
            0,
            &[
                &format!("downloaded runner {version} (was {old_runner})"),
                &format!("built {day}"),
                "2 change(s) made.",
            ],
        );
        // The service is not started, and stays so.
        assert!(mac.calls("launchctl ").is_empty(), "{}", mac.get("calls"));
        upgrade.assert_silent_on("a VM that waits for a job restarts");

        assert_eq!(mac.calls("tart pull "), [format!("tart pull {image}")]);
        assert_eq!(mac.calls("tart delete "), [format!("tart delete {old_image}")]);
        let record = mac.get("home/.mac-runner/image");
        assert!(record.contains(&format!("\nref={image}\nbuilt={day}\n")), "{record}");
        assert_eq!(mac.get("home/.mac-runner/runner.version"), format!("{version}\n"));
        // The previous runner stays for a VM that is starting; no older one does.
        let mut archives: Vec<String> = fs::read_dir(mac.home("share"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("actions-runner-"))
            .collect();
        archives.sort();
        assert_eq!(archives, [archive(old_runner), archive(version)]);
        (old_runner, old_image) = (version, image);
    }
    mac.run(&["upgrade"]).assert(0, &["Nothing to change."]);
}

#[test]
fn an_upgrade_replaces_the_vm_that_waits_and_not_the_one_with_a_job() {
    let mac = Mac::ready();
    mac.run(&["start"]).assert(0, &[]);
    mac.set("job-hangs", "");
    let busy = mac.serve("1");
    mac.wait_for_slot("1", "running build");
    let vm = mac.slot("1", "vm");
    mac.set("no-job", "");
    let idle = mac.serve("2");
    mac.wait_for_slot("2", "waiting for a job");

    mac.publish_runner("2.341.0");
    let image = mac.publish_image("2027-01-02");
    mac.run(&["upgrade"]).assert(
        0,
        &["one that runs a job finishes it first", "slot 1: running under launchd"],
    );
    idle.wait_for("runner 2.341.0");
    assert!(idle.text().contains("no job: removed mac-runner-2-"), "{}", idle.text());
    // The image is recorded after the runner: a VM made in between is
    // replaced as well.
    let clone = format!("tart clone {image} mac-runner-2-");
    wait_until("a VM from the new image", || !mac.calls(&clone).is_empty());

    // Slot 1's job went on, and the next VM there has the new runner too.
    assert_eq!(mac.slot("1", "vm"), vm);
    assert!(mac.slot("1", "state").starts_with("running build"));
    assert!(!mac.get("calls").contains("tart stop --timeout 20 mac-runner-1-"));
    assert!(!busy.text().contains("2.341.0"), "{}", busy.text());
    mac.unset("job-hangs");
    busy.wait_for("runner 2.341.0");
    let text = busy.text();
    assert!(text.contains("completed with result: Succeeded"), "{text}");
}

#[test]
fn an_upgraded_script_takes_over_between_two_vms() {
    let mac = Mac::ready();
    mac.run(&["start"]).assert(0, &[]);
    mac.set("no-job", "");
    let serve = mac.serve("1");
    mac.wait_for_slot("1", "waiting for a job");
    let script = mac.get("mac-runner.sh");
    write_executable(&mac.path("mac-runner.sh"), &format!("{script}# A newer one.\n"));
    mac.run(&["upgrade"]).assert(0, &["installed this script to "]);
    serve.wait_for("slot 1 restarts on the upgraded script");
    wait_until("the next VM", || {
        serve.text().matches("registered mac-runner-1-").count() == 2
    });

    let stop = mac.start(&[], &["stop"]);
    serve.finish().assert(0, &["slot 1 stopped"]);
    stop.finish().assert(0, &["stopped: no VM"]);
    assert!(mac.vms().is_empty(), "{:?}", mac.vms());
}

// --- status and uninstall ---

#[test]
fn status_changes_nothing_and_warns_about_the_fork_approval_policy() {
    let mac = Mac::ready();
    let before = tree(&mac.path("home"));
    let status = mac.run(&["status"]);
    status.assert(
        0,
        &[
            "runner    2.340.0, the latest",
            "built 2026-12-01",
            "no runner registered",
            "! forks     approval policy is first_time_contributors: \
             set \"Require approval for all external contributors\"",
        ],
    );
    status.assert_silent_on(TOKEN);

    mac.set("policy", "all_external_contributors\n");
    let status = mac.run(&["status"]);
    status.assert(0, &["pull requests from outside contributors wait for approval"]);
    status.assert_silent_on("! ");
    assert!(tree(&mac.path("home")) == before, "status changed a file");
}

#[test]
fn uninstall_removes_the_home_and_the_token() {
    let mac = Mac::ready();
    mac.run(&["start"]).assert(0, &[]);
    // Without a yes, nothing happens.
    mac.run(&["uninstall"]).assert(1, &["[y/N]"]);
    assert!(mac.home("config").exists() && mac.path("token").exists());

    let sudo = format!("sudo rm {}", mac.path("usr/softnet").display());
    mac.run(&["uninstall", "--yes"])
        .assert(0, &["removed ", " and the token", &sudo]);
    assert!(!mac.home("").exists());
    assert!(!mac.path("token").exists());
    assert!(tree(&mac.path("home/Library/LaunchAgents")).is_empty());
    assert!(tree(&mac.path("loaded")).is_empty());
}

#[test]
fn uninstall_refuses_a_directory_setup_did_not_make() {
    let mac = Mac::new();
    mac.set("token", TOKEN);
    let home = mac.path("home");
    let other = home.join("documents");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("letter"), "dear\n").unwrap();
    // Even with a file of that name: a home may hold one.
    fs::write(home.join("config"), "").unwrap();
    // A home spelled another way is still the home.
    let slashed = format!("{}/", home.display());
    for dir in [other.to_str().unwrap(), home.to_str().unwrap(), &slashed] {
        let env = [("MAC_RUNNER_REPO", REPO), ("MAC_RUNNER_HOME", dir)];
        mac.start(&env, &["uninstall", "--yes"])
            .finish()
            .assert(1, &["is not a directory this script set up: nothing removed"]);
        assert!(other.join("letter").exists());
        assert!(mac.path("token").exists());
    }
}
