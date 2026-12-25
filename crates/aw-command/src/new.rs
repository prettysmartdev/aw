//! `aw new`: create a hook crate with a hook, a test case and the manifest
//! entry that runs it.

use std::path::PathBuf;

use aw_data::manifest::{NewHook, SourceRef};
use aw_data::{FileAction, HookKind, ProcessEnv};

use crate::error::{AwError, display_path};
use crate::frontend::{Frontend, Status, StatusKind};

/// The kinds `aw new` scaffolds: every kind.
pub const SCAFFOLD_KINDS: [HookKind; 8] = HookKind::ALL;

/// The toolchain channel hook crates build with: the one aw's own components
/// use. `cargo xtask sync` checks it against `guest/rust-toolchain.toml`.
pub const TOOLCHAIN_CHANNEL: &str = "nightly-2026-12-10";

/// The aw-sdk version a new crate depends on: the one released with aw.
const SDK_VERSION: &str = env!("CARGO_PKG_VERSION");

/// `aw new`, ready to run.
#[derive(Debug)]
pub struct NewCommand {
    env: ProcessEnv,
    name: String,
    dir: PathBuf,
    kind: HookKind,
    middleware: bool,
    sdk: Option<PathBuf>,
}

/// Builds a [`NewCommand`].
#[derive(Debug)]
pub struct NewCommandBuilder {
    env: ProcessEnv,
    name: String,
    kind: HookKind,
    middleware: bool,
    sdk: Option<PathBuf>,
}

/// The crate `aw new` created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    /// Its directory.
    pub dir: PathBuf,
    /// The files written, relative to it.
    pub files: Vec<PathBuf>,
}

impl NewCommand {
    /// Starts building `aw new --kind <kind> <name>` in `env`.
    pub fn builder(env: ProcessEnv, name: &str, kind: HookKind) -> NewCommandBuilder {
        NewCommandBuilder {
            env,
            name: name.to_string(),
            kind,
            middleware: false,
            sdk: None,
        }
    }

    /// Writes the crate and prints the manifest entry that runs its hook.
    pub fn run_with_frontend(self, frontend: &mut dyn Frontend) -> Result<Created, AwError> {
        if self.dir.exists() {
            return Err(AwError::CrateExists { path: self.dir });
        }
        let files = self.files();
        for (path, text) in &files {
            let path = self.dir.join(path);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(AwError::io(FileAction::Create, parent))?;
            }
            std::fs::write(&path, text).map_err(AwError::io(FileAction::Write, &path))?;
        }
        let role = if self.middleware { "middleware" } else { "hook" };
        let world = format!("aw:worlds/{}", self.kind);
        frontend.status(Status {
            kind: StatusKind::Done,
            subject: Some(display_path(&self.dir, &self.env)),
            text: format!("a new {} {role}", self.kind),
            detail: Some(world),
        });
        frontend.status(Status {
            kind: StatusKind::Info,
            subject: None,
            text: format!(
                "test it with `cd {} && aw test`, then add the entry below to a manifest",
                display_path(&self.dir, &self.env)
            ),
            detail: None,
        });
        frontend.print(self.entry().to_toml().trim_start());
        Ok(Created {
            dir: self.dir,
            files: files.into_iter().map(|(path, _)| PathBuf::from(path)).collect(),
        })
    }

    /// The manifest entry that runs the hook once it is built.
    fn entry(&self) -> NewHook {
        let wasm = self
            .dir
            .join("target/wasm32-wasip3/release")
            .join(format!("{}.wasm", self.name.replace('-', "_")));
        NewHook {
            name: self.name.clone(),
            kind: Some(self.kind),
            source: SourceRef::path(wasm.to_string_lossy(), &self.dir),
            config: toml::Table::new(),
            grants: Vec::new(),
            add_dirs: None,
        }
    }

    /// Every file, by path relative to the crate.
    fn files(&self) -> Vec<(String, String)> {
        let sdk = match &self.sdk {
            Some(dir) => {
                let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
                format!("{{ path = {} }}", toml::Value::from(dir.to_string_lossy().into_owned()))
            }
            None => toml::Value::from(SDK_VERSION).to_string(),
        };
        let schemars = if self.kind == HookKind::Tools && !self.middleware {
            "schemars = \"1\"\n"
        } else {
            ""
        };
        let cargo = format!(
            r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"
publish = false

[lib]
crate-type = ["cdylib"]

[dependencies]
aw-sdk = {sdk}
serde = {{ version = "1", features = ["derive"] }}
{schemars}
[lints.rust]
unsafe_code = "deny"

[profile.release]
opt-level = "s"
lto = true
codegen-units = 1
strip = true

[workspace]
"#,
            name = self.name,
        );
        let source = template(self.kind, self.middleware)
            .replace("__TYPE__", &type_name(&self.name))
            .replace("__NAME__", &self.name);
        vec![
            ("Cargo.toml".into(), cargo),
            ("rust-toolchain.toml".into(), toolchain()),
            (
                ".cargo/config.toml".into(),
                "[build]\ntarget = \"wasm32-wasip3\"\n".into(),
            ),
            (".gitignore".into(), "/target\n".into()),
            ("src/lib.rs".into(), source),
            ("tests/hello.toml".into(), case(self.kind, self.middleware)),
        ]
    }
}

/// The crate's `rust-toolchain.toml`.
fn toolchain() -> String {
    format!(
        "[toolchain]\nchannel = \"{TOOLCHAIN_CHANNEL}\"\ncomponents = [\"rustfmt\", \"clippy\", \"rust-src\"]\ntargets = [\"wasm32-wasip3\"]\n"
    )
}

/// `no-rm` as a Rust type: `NoRm`.
fn type_name(name: &str) -> String {
    name.split(['-', '_'])
        .map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
                .unwrap_or_default()
        })
        .collect()
}

/// The generated test case: the kind's default call, with what it needs.
fn case(kind: HookKind, middleware: bool) -> String {
    let body = match (kind, middleware) {
        (HookKind::Model, false) => "# The default call: model.complete with the prompt \"Hello\".\n",
        (HookKind::Model, true) => {
            "# The default call: model.complete with the prompt \"Hello\".\n# The next model hook replies with:\nreplies = [\"Hi! How can I help?\"]\n"
        }
        (HookKind::Tools, false) => {
            "# Lists the tools, then calls one.\n\n[[call]]\nlist = true\n\n[[call]]\ncall = { name = \"greet\", arguments = '{\"name\":\"Ada\"}' }\n"
        }
        (HookKind::Tools, true) => {
            "# Lists the tools, then calls one of the next hook's.\n\n[[tools]]\nname = \"read_file\"\nresult = \"# README\"\n\n[[call]]\nlist = true\n\n[[call]]\ncall = { name = \"read_file\", arguments = '{\"path\":\"README.md\"}' }\n"
        }
        (HookKind::Gate, _) => "# The default call: gate.check of read_file.\n",
        (HookKind::Output, false) => {
            "# The default call: output.render of the text \"Hello\", on a terminal\n# the hook is granted.\npermissions = { terminal = true }\n"
        }
        (HookKind::Output, true) => "# The default call: output.render of the text \"Hello\".\n",
        (HookKind::Context, _) => "# The default call: context.prepare of the prompt \"Hello\".\n",
        (HookKind::Input, false) => "# The default call: input.next.\n",
        (HookKind::Input, true) => {
            "# The default call: input.next. The next input hook reads these lines:\ninput = [\"Hello\"]\n"
        }
        (HookKind::Prompt, _) => "# The default call: prompt.ask of \"Continue?\", answered yes or no.\n",
        (HookKind::Driver, _) => {
            "# The default call: driver.run, reading these lines as input.\ninput = [\"Hello\"]\nreplies = [\"Hi! How can I help?\"]\n"
        }
    };
    format!(
        "# A test case: `aw test` runs it and compares the calls with hello.golden,\n# which it writes the first time. See docs/05-writing-hooks.md#testing.\n{body}"
    )
}

/// The hook source for `kind`.
fn template(kind: HookKind, middleware: bool) -> &'static str {
    match (kind, middleware) {
        (HookKind::Model, false) => {
            r#"//! __NAME__: a model hook.

use aw::prelude::*;

/// Replies with the last user message. Its fields are the hook's `config`.
#[derive(serde::Deserialize)]
struct __TYPE__ {}

#[aw::hook]
impl aw::Model for __TYPE__ {
    async fn complete(&self, req: Request) -> aw::Result<Events> {
        let text = req.messages.last().map(Message::text).unwrap_or_default();
        Ok(Events::new([
            ModelEvent::TextDelta(text),
            ModelEvent::Stop(StopReason::EndTurn),
        ]))
    }
}
"#
        }
        (HookKind::Model, true) => {
            r#"//! __NAME__: a model middleware.

use aw::prelude::*;

/// Asks for short answers, then passes the request to the next model hook.
/// Its fields are the hook's `config`.
#[derive(serde::Deserialize)]
struct __TYPE__ {}

#[aw::hook]
impl aw::Model for __TYPE__ {
    async fn complete(&self, mut req: Request, next: &Next<Self>) -> aw::Result<Events> {
        req.system.push("Answer in one sentence.".into());
        Ok(next.complete(req).await)
    }
}
"#
        }
        (HookKind::Tools, false) => {
            r#"//! __NAME__: a tools hook. Each method is a tool, its doc comment the
//! tool's description and its argument type the input schema.

use std::convert::Infallible;

/// Its fields are the hook's `config`.
#[derive(serde::Deserialize)]
struct __TYPE__ {}

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct Name {
    /// Who to greet.
    name: String,
}

#[aw::tools]
impl __TYPE__ {
    /// Greets someone by name.
    async fn greet(&self, args: Name) -> Result<String, Infallible> {
        Ok(format!("Hello, {}!", args.name))
    }
}
"#
        }
        (HookKind::Tools, true) => {
            r#"//! __NAME__: a tools middleware.

use aw::prelude::*;

/// Hides the tools named in `hidden` from the model and refuses calls to
/// them; passes everything else to the next tools hook.
#[derive(serde::Deserialize)]
struct __TYPE__ {
    #[serde(default)]
    hidden: Vec<String>,
}

#[aw::hook]
impl aw::Tools for __TYPE__ {
    async fn list(&self, next: &Next<Self>) -> aw::Result<Vec<ToolSpec>> {
        let mut tools = next.list().await?;
        tools.retain(|tool| !self.hidden.contains(&tool.name));
        Ok(tools)
    }

    async fn call(&self, call: ToolCall, next: &Next<Self>) -> aw::Result<ToolResult> {
        if self.hidden.contains(&call.name) {
            return Ok(ToolResult::error(&call.id, format!("there is no tool named `{}`", call.name)));
        }
        next.call(call).await
    }
}
"#
        }
        (HookKind::Gate, false) => {
            r#"//! __NAME__: a gate hook.

use aw::prelude::*;

/// Allows tools whose name starts with `read` and denies the rest.
/// Its fields are the hook's `config`.
#[derive(serde::Deserialize)]
struct __TYPE__ {}

#[aw::hook]
impl aw::Gate for __TYPE__ {
    async fn check(&self, request: CheckRequest) -> aw::Result<Decision> {
        if request.call.name.starts_with("read") {
            Ok(Decision::Allow(request.call))
        } else {
            Ok(Decision::Deny(format!("{} may only read", "__NAME__")))
        }
    }
}
"#
        }
        (HookKind::Gate, true) => {
            r#"//! __NAME__: a gate middleware.

use aw::prelude::*;

/// Denies tools whose name starts with `delete` and asks the gates below
/// about the rest. Its fields are the hook's `config`.
#[derive(serde::Deserialize)]
struct __TYPE__ {}

#[aw::hook]
impl aw::Gate for __TYPE__ {
    async fn check(&self, request: CheckRequest, next: &Next<Self>) -> aw::Result<Decision> {
        if request.call.name.starts_with("delete") {
            return Ok(Decision::Deny("deleting is not allowed".into()));
        }
        next.check(request).await
    }
}
"#
        }
        (HookKind::Output, false) => {
            r#"//! __NAME__: an output hook.

use aw::prelude::*;

/// Writes the reply's text to the terminal, and a line for each tool call.
/// Its fields are the hook's `config`. Writing to the terminal needs
/// `permissions = { terminal = true }` in the hook's manifest entry, which
/// `aw add` offers.
#[derive(serde::Deserialize)]
struct __TYPE__ {}

#[aw::hook(permissions(terminal))]
impl aw::Output for __TYPE__ {
    async fn render(&self, mut events: Events) -> aw::Result<()> {
        while let Some(event) = events.next().await {
            if let ModelEvent::TextDelta(text) = &event {
                aw::terminal::write(text).await?;
            }
        }
        aw::terminal::write("\n").await?;
        Ok(())
    }

    async fn notify(&self, event: Event) -> aw::Result<()> {
        // The host reports a call `started` once the gates allow it. Show
        // calls through `aw::display`, which escapes what the model wrote.
        if let Event::Tool(ToolActivity::Started(call)) = &event {
            let shown = aw::display::CallView::new(call).headline(&aw::display::Limits::LINE);
            aw::terminal::write_status(&format!("running {shown}\n")).await?;
        }
        Ok(())
    }
}
"#
        }
        (HookKind::Output, true) => {
            r#"//! __NAME__: an output middleware.

use aw::prelude::*;

/// Logs each reply and each turn's end, and lets the next output hook show
/// them. Its fields are the hook's `config`.
#[derive(serde::Deserialize)]
struct __TYPE__ {}

#[aw::hook]
impl aw::Output for __TYPE__ {
    async fn render(&self, events: Events, next: &Next<Self>) -> aw::Result<()> {
        next.render(events).await?;
        aw::log!(info, "rendered a reply");
        Ok(())
    }

    async fn notify(&self, event: Event, next: &Next<Self>) -> aw::Result<()> {
        if matches!(event, Event::TurnEnd) {
            aw::log!(info, "turn ended");
        }
        next.notify(event).await
    }
}
"#
        }
        (HookKind::Context, false) => {
            r#"//! __NAME__: a context hook.

use aw::prelude::*;

/// Adds a line to the system prompt. Its fields are the hook's `config`.
#[derive(serde::Deserialize)]
struct __TYPE__ {}

#[aw::hook]
impl aw::Context for __TYPE__ {
    async fn prepare(&self, mut req: Request) -> aw::Result<Request> {
        req.system.push("You are a helpful assistant.".into());
        Ok(req)
    }
}
"#
        }
        (HookKind::Context, true) => {
            r#"//! __NAME__: a context middleware.

use aw::prelude::*;

/// Lets the context hooks below prepare the request, then adds a line to
/// the system prompt. Its fields are the hook's `config`.
#[derive(serde::Deserialize)]
struct __TYPE__ {}

#[aw::hook]
impl aw::Context for __TYPE__ {
    async fn prepare(&self, req: Request, next: &Next<Self>) -> aw::Result<Request> {
        let mut req = next.prepare(req).await?;
        req.system.push("Answer in one sentence.".into());
        Ok(req)
    }
}
"#
        }
        (HookKind::Input, false) => {
            r#"//! __NAME__: an input hook.

use std::cell::Cell;

use aw::prelude::*;

/// Says "Hello" once, then ends the session. Its fields are the hook's
/// `config`.
#[derive(serde::Deserialize)]
struct __TYPE__ {
    #[serde(skip)]
    said: Cell<bool>,
}

#[aw::hook]
impl aw::Input for __TYPE__ {
    async fn next(&self) -> aw::Result<Option<Message>> {
        if self.said.replace(true) {
            return Ok(None);
        }
        Ok(Some(Message::user("Hello")))
    }
}
"#
        }
        (HookKind::Input, true) => {
            r#"//! __NAME__: an input middleware.

use aw::prelude::*;

/// Passes on the next input hook's messages, and ends the session when the
/// user says "bye". Its fields are the hook's `config`.
#[derive(serde::Deserialize)]
struct __TYPE__ {}

#[aw::hook]
impl aw::Input for __TYPE__ {
    async fn next(&self, next: &Next<Self>) -> aw::Result<Option<Message>> {
        let message = next.next().await?;
        if message.as_ref().is_some_and(|message| message.text().trim() == "bye") {
            return Ok(None);
        }
        Ok(message)
    }
}
"#
        }
        (HookKind::Prompt, false) => {
            r#"//! __NAME__: a prompt hook.

use aw::prelude::*;

/// Answers every question with its default, or its first answer, for runs
/// with nobody to ask. Its fields are the hook's `config`.
#[derive(serde::Deserialize)]
struct __TYPE__ {}

#[aw::hook]
impl aw::Prompt for __TYPE__ {
    async fn ask(&self, question: Question) -> aw::Result<String> {
        question
            .default_key
            .or_else(|| question.choices.first().map(|choice| choice.key.clone()))
            .ok_or(aw::Error::Unsupported)
    }
}
"#
        }
        (HookKind::Prompt, true) => {
            r#"//! __NAME__: a prompt middleware.

use aw::prelude::*;

/// Says who asks before the next prompt hook shows the question. Its fields
/// are the hook's `config`.
#[derive(serde::Deserialize)]
struct __TYPE__ {}

#[aw::hook]
impl aw::Prompt for __TYPE__ {
    async fn ask(&self, mut question: Question, next: &Next<Self>) -> aw::Result<String> {
        question.text = format!("[__NAME__] {}", question.text);
        next.ask(question).await
    }
}
"#
        }
        (HookKind::Driver, _) => {
            r#"//! __NAME__: a driver hook.

use aw::prelude::*;

/// Answers each message of input until it ends.
/// Its fields are the hook's `config`.
#[derive(serde::Deserialize)]
struct __TYPE__ {}

#[aw::hook]
impl aw::Driver for __TYPE__ {
    async fn run(&self) -> aw::Result<()> {
        while let Some(message) = aw::input::next().await? {
            aw::Conversation::append(&message)?;
            let messages = aw::Conversation::load().into_messages();
            let req = aw::context::prepare(Request::new(messages)).await?;
            let events = aw::model::complete(req).await;
            let completion = aw::driver::render(events).await?;
            aw::Conversation::append(&completion.message)?;
        }
        Ok(())
    }
}
"#
        }
    }
}

impl NewCommandBuilder {
    /// Wraps the next hook of the stack instead of ending it.
    pub fn middleware(mut self, middleware: bool) -> Self {
        self.middleware = middleware;
        self
    }

    /// Builds against the aw-sdk crate in `dir` instead of the released
    /// version, for aw's own tests and development.
    pub fn sdk(mut self, dir: PathBuf) -> Self {
        self.sdk = Some(dir);
        self
    }

    /// Checks the name and kind.
    pub fn build(self) -> Result<NewCommand, AwError> {
        let starts_with_letter = self.name.starts_with(|c: char| c.is_ascii_lowercase());
        if !starts_with_letter || aw_data::manifest::validate_name(&self.name).is_err() {
            return Err(AwError::InvalidCrateName { name: self.name });
        }
        if !SCAFFOLD_KINDS.contains(&self.kind) || (self.middleware && self.kind == HookKind::Driver) {
            return Err(AwError::CannotScaffold {
                kind: self.kind,
                middleware: self.middleware,
            });
        }
        Ok(NewCommand {
            dir: self.env.absolute(&self.name),
            env: self.env,
            name: self.name,
            kind: self.kind,
            middleware: self.middleware,
            sdk: self.sdk,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn names_become_types() {
        assert_eq!(type_name("no-rm"), "NoRm");
        assert_eq!(type_name("cache_v2"), "CacheV2");
    }

    #[test]
    fn names_and_kinds_are_checked() {
        let env = ProcessEnv::new("/w");
        let build = |name: &str, kind, middleware| {
            NewCommand::builder(env.clone(), name, kind)
                .middleware(middleware)
                .build()
        };
        assert!(matches!(
            build("1st", HookKind::Gate, false),
            Err(AwError::InvalidCrateName { .. })
        ));
        assert!(matches!(
            build("Gate", HookKind::Gate, false),
            Err(AwError::InvalidCrateName { .. })
        ));
        assert!(matches!(
            build("d", HookKind::Driver, true),
            Err(AwError::CannotScaffold { .. })
        ));
        let command = build("no-rm", HookKind::Gate, true).unwrap();
        assert_eq!(command.dir, Path::new("/w/no-rm"));
        assert!(
            command
                .entry()
                .source
                .written()
                .ends_with("no-rm/target/wasm32-wasip3/release/no_rm.wasm")
        );
    }

    #[test]
    fn every_kind_has_a_hook_and_a_case() {
        for kind in SCAFFOLD_KINDS {
            for middleware in [false, true] {
                let source = template(kind, middleware);
                assert!(source.contains("__TYPE__"), "{kind} {middleware}");
                assert!(case(kind, middleware).contains("hello.golden"));
            }
        }
    }

    #[test]
    fn crates_depend_on_the_released_sdk_unless_told_otherwise() {
        let env = ProcessEnv::new("/w");
        let released = NewCommand::builder(env.clone(), "h", HookKind::Gate).build().unwrap();
        let cargo = &released.files()[0].1;
        assert!(cargo.contains(&format!("aw-sdk = \"{SDK_VERSION}\"")), "{cargo}");
        let local = NewCommand::builder(env, "h", HookKind::Gate)
            .sdk(PathBuf::from("/sdk"))
            .build()
            .unwrap();
        assert!(local.files()[0].1.contains("aw-sdk = { path = \"/sdk\" }"));
        assert!(released.files()[1].1.contains(TOOLCHAIN_CHANNEL));
    }
}
