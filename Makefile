# Targets are described in aspec/devops/localdev.md.

GUEST_TOOLCHAIN := nightly-2026-12-10
NEXTEST := $(shell command -v cargo-nextest 2>/dev/null)
# Guest crates' unit tests and doctests run natively, on the guest toolchain.
GUEST_HOST := $(shell cd guest && rustc -vV | sed -n 's/^host: //p')

.PHONY: setup build guest test lint check docs install release

setup:
	rustup toolchain install
	cd guest && rustup toolchain install
	cargo install --locked wasm-tools cargo-nextest

build:
	cargo build -p aw

guest:
	cd guest && cargo build --release

test: guest
ifdef NEXTEST
	cargo nextest run --workspace --no-fail-fast
	cargo test --workspace --doc
else
	cargo test --workspace
endif
	cd guest && cargo test --target $(GUEST_HOST) --workspace

lint:
	cargo fmt --all --check
	cd guest && cargo fmt --all --check
	cargo clippy --workspace --all-targets -- -D warnings
	cd guest && cargo clippy --release --all-targets -- -D warnings
	cargo run --quiet -p xtask -- wit-check
	cargo run --quiet -p xtask -- layers
	cargo run --quiet -p xtask -- skills

check: lint test

# Regenerates docs/commands.md and docs/errors.md; `make test` fails while they are stale.
docs:
	AW_UPDATE_DOCS=1 cargo test --quiet -p aw-command docs

install:
	cargo install --locked --path crates/aw --root $(HOME)/.local

release:
	@echo "make release arrives with OCI distribution in v0 phase 5 (#6); see aspec/devops/cicd.md." >&2
	@exit 1
