# Targets are described in aspec/devops/localdev.md.

GUEST_TOOLCHAIN := nightly-2026-12-10
NEXTEST := $(shell command -v cargo-nextest 2>/dev/null)
# Guest crates' unit tests and doctests run natively, on the guest toolchain.
GUEST_HOST := $(shell cd guest && rustc -vV | sed -n 's/^host: //p')
# Dev tools are pinned, so a new upstream release cannot change a build or a
# check unseen. CI installs the same versions (`tool:` in .github/workflows/):
# raise both together (aspec/devops/localdev.md). actionlint is pinned in
# scripts/install-actionlint.sh, which CI runs too.
WASM_TOOLS_VERSION := 1.264.0
NEXTEST_VERSION := 0.9.154
CARGO_DENY_VERSION := 0.22.3

.PHONY: setup build guest test test-host test-extra test-archive test-shard \
        lint lint-static check docs install dev release release-status

setup:
	rustup toolchain install
	cd guest && rustup toolchain install
	cargo install --locked wasm-tools@$(WASM_TOOLS_VERSION) \
		cargo-nextest@$(NEXTEST_VERSION) cargo-deny@$(CARGO_DENY_VERSION)
	scripts/install-actionlint.sh

build:
	cargo build -p aw

guest:
	cd guest && cargo build --release

test: test-host test-extra

test-host: guest
	cargo xtask sync
ifdef NEXTEST
	cargo nextest run --workspace --no-fail-fast
else
	cargo test --workspace --tests
endif

# These tests aren't in the nextest archive. Make runs this prerequisite
# just once when check requests both lint and test.
test-extra:
	python3 -m unittest discover -s scripts -p 'test_*.py'
	cargo test --workspace --doc
	cd guest && cargo test --target $(GUEST_HOST) --workspace

test-archive:
	cargo nextest archive --workspace --archive-file target/tests.tar.zst

# Tests also use compile-time paths. Extract at the original checkout root.
test-shard:
	cargo nextest run --archive-file target/tests.tar.zst \
		--workspace-remap . --extract-to . --extract-overwrite \
		--partition hash:$(SHARD) --no-fail-fast --no-tests=pass

lint: lint-static test-extra

# actionlint runs shellcheck and pyflakes when it finds them. They are off, so
# the result does not depend on what else a machine has installed.
lint-static:
	@command -v actionlint > /dev/null || { echo "actionlint is not installed, run: make setup" >&2; exit 1; }
	actionlint -shellcheck= -pyflakes=
	cargo fmt --all --check
	cd guest && cargo fmt --all --check
	cargo clippy --workspace --all-targets -- -D warnings
	cd guest && cargo clippy --release --all-targets -- -D warnings
	cargo xtask wit-check
	cargo xtask layers
	cargo xtask skills

check: lint test

# Regenerates docs/07-command-reference.md and docs/08-error-reference.md; `make test` fails while they are stale.
docs:
	AW_UPDATE_DOCS=1 cargo test --quiet -p aw-command docs

# Installs a release build of aw from this checkout into ~/.local/bin,
# replacing any aw there, including a dev build. A checkout without
# published digests needs AW_DEV_COMPONENTS (aspec/devops/localdev.md).
install:
	cargo install --locked --force --path crates/aw --root $(HOME)/.local

# Builds the components and installs a dev build of aw into ~/.local/bin,
# replacing any aw there, including a release build. The components go to
# dev-components/ in the aw cache, which the dev build loads by default; it
# also uses manifests/dev.toml and names its manifest when it starts
# (aspec/devops/localdev.md).
dev: guest
	cargo install --locked --force --features dev --path crates/aw --root $(HOME)/.local
	cargo xtask dev-components

# Releases aw from the release/vX.Y.Z branch the release-prep skill prepared
# (.agents/skills/release-prep), through to the published, verified release:
# publishes the components, merges the release pull request, tags it and
# follows the release workflow, then has the publish-crates workflow publish
# the SDK crates to crates.io once the release is verified (aspec/devops/cicd.md). Its preflight checks
# everything first and changes nothing until it passes. Run it again to resume.
release:
	@scripts/release.sh run "$(VERSION)"

# Reports how far a release has got.
release-status:
	@scripts/release.sh status "$(VERSION)"
