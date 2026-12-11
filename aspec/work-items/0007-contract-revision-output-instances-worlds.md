# Work Item: Task

Title: Contract revision before 0.1: output, instances, worlds and the SDK
Issue: https://github.com/prettysmartdev/aw/issues/29

## Summary
- The second of three pull requests for #29, covering items 3, 4, 6, 7 and 13. Output only observes, and session events reach it through `notify`. A manifest entry is one instance that joins every kind its component exports. There is one `hook` world, and the reserved `commands` and `settings` interfaces are gone. The SDK owns its types, and the provider clients are now separate crates.
- Items 1, 2, 5, 8 and 9 are in work item 0006. Items 10, 11, 12 and 14 come in the third pull request.

## User stories

### User story 1
As a: hook author

I want to:
write an output hook that only shows things, and a hook that logs every turn without a separate `lifecycle` kind

So I can:
change how the session looks without reassembling messages or keeping a thinking signature intact.

### User story 2
As a: user

I want to:
run one component as both the output and the prompt hook

So I can:
see questions and replies in one terminal view whose parts never write over each other.

### User story 3
As a: hook author

I want to:
build against SDK types that are `#[non_exhaustive]`, with builders

So I can:
keep my hook compiling when a later WIT version adds a field or a case.

## Implementation details
- **WIT (item 3, 7).** `aw:hooks/output` is `render(stream<model-event>) -> result<_, hook-error>` plus `notify(event) -> result<_, hook-error>`. `event` covers `session-start`, `session-end`, `turn-start`, `turn-end`, `tool(tool-activity)`, `error(hook-error)` and `custom`. The `lifecycle` interface, `rendered`, `lifecycle-event`, the reserved `aw:hooks/commands` and `aw:hooks/settings`, and the empty `aw:host/commands` are deleted.
- **Worlds (item 6).** `aw:worlds/hook` imports everything a hook may import: the `wasi:cli` imports, `wasi:http/client`, `wasi:config/store`, every `aw:host` interface and every kind but `driver`. Each kind gets `world <kind> { include hook; export aw:hooks/<kind>; }`. The SDK generates its import bindings from `hook` and one export module per kind world. The fixtures use the kind worlds directly.
- **Kinds from exports (item 4), L0.** `[[hook]] kind` is optional and takes a string or a list. `HookEntry.kinds` is empty when `kind` is left out. `ResolvedManifest::bind_kinds` binds each hook's kinds once its component is loaded. It checks that every hook declaring a kind exports it, that there is exactly one driver, that no driver has a stack, and every `uses`. `ResolvedHook::joins(kind)` routes stacks.
- **Kinds from exports, L1.** `ComponentStore::prepare(&mut ResolvedManifest)` reads each component's exported kinds. A component that exports no `aw:hooks` interface is `EngineError::NoHookExport`. A declared kind the component does not export is `MissingExport`. Binding errors surface as `EngineError::Manifest`. The graph links one instance into every stack it joins. The end of the output stack accepts `render` and `notify` and shows nothing, so a session runs without an output hook.
- **Harness, L1.** A case joins every exported kind unless its `kind` narrows it. A case without `[[call]]` needs exactly one kind (AW0503). The `notify` and `notify-tool` calls replace `show-tool`.
- **Commands, L2.** `aw add` writes `kind` only with `--kind`, and says which kinds the hook was added as ("added as an output and prompt hook"). `aw check` lists every kind a hook joins. `aw new` scaffolds against `aw:worlds/<kind>`. The output templates implement `render` and `notify`, and the driver template uses `aw::driver::render`.
- **Defaults (item 4).** `ui` (`aw-output-cli`, output and prompt in one instance) replaces the `output` and `prompt` defaults.
- **SDK (item 3, 13).** `aw::driver::render(events) -> Completion` shows the events with the output stack while `aw::driver::Assembler` builds the message. It stops at an interrupt, dropping the rest of the stream. `Completion` holds the message, the calls, the stop reason, the usage and `interrupted`. `aw::Output` has `render` and `notify`, and both default to passing the call down. `aw::Lifecycle` is gone. Every exchanged type, plus `Error`, `terminal::Info`, `terminal::StreamInfo` and `terminal::Key`, is SDK-owned, `#[non_exhaustive]` and built with constructors and `with_` methods. `convert.rs` converts these types at the boundary. The SDK re-exports no generated type.
- **Providers (item 13).** `guest/aw-provider-anthropic` and `guest/aw-provider-openai` hold the clients that were `aw::anthropic` and `aw::openai`. `aw::provider` (`Mapper`, `stream`, `base64`) is public for them and for other providers.
- **Components.** `aw-driver-default` notifies turn starts and ends, tool activity, and a failure that ended a turn. It does not repeat a completion's own failure, which the output saw in its stream. `aw-output-cli` shows tool activity and errors from `notify`. It treats a stream that ends without `stop` or `error` as interrupted.

## UX
- AW0310 (`NoHookExport`): "component of hook `x` exports no aw:hooks@0.1.0 interface, so it is no hook". Fix: build it with aw-sdk and `#[aw::hook]` or `#[aw::tools]`.
- `MissingExport` now suggests narrowing `kind` to the kinds the component exports, or leaving `kind` out.
- An empty `kind = []` is a manifest error that says what to do instead.
- `MultipleDrivers` and `DriverStack` are reported once kinds are bound, at the location of `kind` or `stack`.

## Security
- No capability changes. Imports in the `hook` world grant nothing: the linker still offers only what the manifest grants. One instance joining several stacks gets that entry's grants once. Kinds come from the component's exports, and `kind` can only narrow them.

## Edge cases
- A component exporting `driver` and other kinds joins as the driver only if it is the only driver. Narrow `kind` to leave the driver out.
- An interrupt ends the output's stream without a stop event. An output hook that stops reading early does not stop the turn.
- An output stack failure is returned only after the message is assembled, and the completion's error wins.

## Tests
- aw-data: kinds parse as a string or a list, `kind = []` is rejected, one hook joins several kinds, and a driver may not have a stack.
- aw-engine and aw-command: error table entries for `NoHookExport`, `Manifest(NoDriver)` and `SeveralKinds`.
- SDK unit tests: the assembler's part order, interrupts and errors, plus conversion round trips. The provider crates keep their mapping tests.
- Golden cases: the `aw-driver-default` turn and error, and `aw-output-cli` render with `notify-tool`. The goldens were re-recorded and reviewed.

## Documentation
- `docs/wit.md`, `docs/manifest.md`, `docs/writing-hooks.md`, `docs/commands.md`, `docs/errors.md`, README. Skills: the output skill absorbs lifecycle, and `aw-lifecycle-hooks` is removed. The driver, model, manifest and testing skills are updated.
