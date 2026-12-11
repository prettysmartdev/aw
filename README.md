# aw
agent-wasm - a composable agent harness comprised entirely of WASI components

Every step of the agent loop (input, context, model, tools, gate, output and the loop itself) is a WASI 0.3 component, loaded, linked and sandboxed by a small Rust host.

```sh
make setup   # toolchains, the wasm32-wasip3 target, dev tools
make build   # the aw binary
make guest   # the guest components
make check   # lint and every offline test
```

- [Manifests](docs/manifest.md)
- [Commands, files and locations](docs/commands.md)
- [Errors](docs/errors.md)
