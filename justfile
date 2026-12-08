# mtp-rs Development Commands
# ============================
#
# This is a Cargo workspace with two published crates:
#   - mtp-rs       (the library)        crates/mtp-rs/
#   - mtp-rs-cli   (the CLI binary)     crates/mtp-rs-cli/
# Plus a non-published benchmark crate at benchmarks/mtp-rs-vs-libmtp/.
#
# All checks below run across the whole workspace unless noted otherwise.
#
# Available commands (run `just --list` for details):
#
#   Individual checks:
#     fmt          - Format code with cargo fmt
#     fmt-check    - Check formatting (CI mode)
#     clippy       - Run clippy with -D warnings
#     clippy-stable - Run clippy with the `unstable-raw` feature off, so nothing stable needs it
#     test         - Run tests (default features)
#     test-all     - Run tests with all features
#     doc          - Build documentation
#     msrv         - Check MSRV (1.90) compatibility
#     audit        - Security audit (requires cargo-audit)
#     deny         - License/dependency check (requires cargo-deny)
#     udeps        - Find unused dependencies (requires nightly + cargo-udeps)
#     semver       - Catch accidental API breaks against the latest crates.io release
#                    (requires cargo-semver-checks)
#     docs-budget  - Keep AGENTS.md and every CLAUDE.md under their word caps
#
#   Composite commands:
#     check        - Run fast checks: fmt-check, clippy, clippy-stable, test, test-all, doc, docs-budget (default)
#     check-all    - Run all checks including MSRV, audit, deny, and semver
#     fix          - Auto-fix formatting and clippy warnings
#
#   Release:
#     release-dry  - cargo publish --dry-run for both published crates
#     release-watch - Wait until the CLI binaries shipped (Release run, retries, Homebrew formula)
#
#   Utility commands:
#     fuzz          - Fuzz one parse entry point (nightly + cargo-fuzz)
#     fuzz-seeds    - Regenerate the committed fuzz seed corpus
#     clean         - Remove build artifacts
#     install-tools - Install required development tools
#
# MSRV: 1.90

set shell := ["bash", "-uc"]

# Default recipe - run fast checks
default: check

# ==============================================================================
# Individual Checks
# ==============================================================================

# Format code with cargo fmt
fmt:
    @echo "[*] Formatting..."
    @cargo fmt --all
    @echo "[+] Formatted"

# Check formatting without modifying files (for CI)
fmt-check:
    @echo "[*] Checking formatting..."
    @cargo fmt --all --check
    @echo "[+] Formatting OK"

# Run clippy with strict warnings.
# Scoped to `default-members` (lib + CLI) via workspace Cargo.toml. The
# benchmark crate `mtp-bench` depends on libmtp via pkg-config and is
# tested manually with `cargo clippy -p mtp-bench` when libmtp is installed.
clippy:
    @echo "[*] Running clippy..."
    @cargo clippy --all-targets --all-features --quiet -- -D warnings
    @echo "[+] Clippy passed"

# Run clippy with `unstable-raw` off. `clippy` above turns on every feature, so on its own it can't
# notice stable code that leans on the feature, or items that only the feature's API keeps alive.
# Lints the lib with no features and with the other two, then the CLI, which must not need it.
clippy-stable:
    @echo "[*] Running clippy without unstable-raw..."
    @cargo clippy -p mtp-rs --all-targets --quiet -- -D warnings
    @cargo clippy -p mtp-rs --all-targets --features virtual-device,tracing --quiet -- -D warnings
    @cargo clippy -p mtp-rs-cli --all-targets --quiet -- -D warnings
    @echo "[+] Clippy without unstable-raw passed"

# Run tests
#
# The `fs_watcher_*` tests run in their own pass, not in the main parallel pool.
# They wait on real OS filesystem-event delivery, and inside a ~400-test parallel
# run a loaded machine starves them past their poll budget: they fail as a group
# while passing every time on their own. That reads like a watcher bug and isn't
# one, so it costs an afternoon every time someone rediscovers it. Keep them
# separate rather than inflating their timeouts, which only makes the suite
# slower before it still fails.
test:
    @echo "[*] Running tests..."
    @cargo test --quiet -- --skip fs_watcher
    @echo "[*] Running filesystem-watcher tests (own pass, serialized)..."
    @cargo test --quiet fs_watcher -- --test-threads=1
    @echo "[+] Tests passed"

# Run tests with all features enabled (same fs_watcher split as `test`)
test-all:
    @echo "[*] Running tests with all features..."
    @cargo test --all-features --quiet -- --skip fs_watcher
    @echo "[*] Running filesystem-watcher tests (own pass, serialized)..."
    @cargo test --all-features --quiet fs_watcher -- --test-threads=1
    @echo "[+] All feature tests passed"

# Build documentation, with and without the optional features. Warnings fail it: with `transport::`
# private by default, a public doc comment can easily link to something readers can't see.
doc:
    @echo "[*] Building docs..."
    @RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --quiet
    @RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features --quiet
    @echo "[+] Docs built"

# Check MSRV compatibility for published crates (lib + CLI). Skips the
# `mtp-bench` benchmark crate, which depends on libmtp-rs and comfy-table
# that require newer Rust. MSRV is a contract for downstream consumers of
# the published crates, not for internal benchmarks or tests. Same steps as
# CI's `msrv` job: it resolves dependencies afresh like a consumer on 1.90
# would, then puts the committed Cargo.lock back.
msrv:
    #!/usr/bin/env bash
    set -euo pipefail
    echo "[*] Checking MSRV (1.90) compatibility..."
    if ! rustup run 1.90.0 rustc --version &> /dev/null; then
        echo "[!] Rust 1.90 not found. Install with: rustup toolchain install 1.90.0"
        exit 1
    fi
    mkdir -p target
    cp Cargo.lock target/Cargo.lock.msrv-backup
    trap 'mv target/Cargo.lock.msrv-backup Cargo.lock' EXIT
    CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback cargo +1.90.0 update --quiet
    RUSTFLAGS="-D warnings" CARGO_TARGET_DIR=target/msrv cargo +1.90.0 check -p mtp-rs -p mtp-rs-cli --all-features --quiet
    echo "[+] MSRV check passed"

# Run security audit (requires cargo-audit)
audit:
    @echo "[*] Running security audit..."
    @if ! command -v cargo-audit &> /dev/null; then \
        echo "[!] cargo-audit not found. Install with: just install-tools"; \
        exit 1; \
    fi
    @cargo audit --deny warnings
    @echo "[+] Security audit passed"

# Run cargo-deny checks (requires cargo-deny)
deny:
    @echo "[*] Running cargo-deny..."
    @if ! command -v cargo-deny &> /dev/null; then \
        echo "[!] cargo-deny not found. Install with: just install-tools"; \
        exit 1; \
    fi
    @cargo deny --log-level error check
    @echo "[+] Cargo deny passed"

# Find unused dependencies (requires nightly + cargo-udeps)
udeps:
    @echo "[*] Checking for unused dependencies..."
    @if ! command -v cargo-udeps &> /dev/null; then \
        echo "[!] cargo-udeps not found. Install with: just install-tools"; \
        exit 1; \
    fi
    @if ! rustup run nightly rustc --version &> /dev/null; then \
        echo "[!] Nightly toolchain not found. Install with: rustup install nightly"; \
        exit 1; \
    fi
    cargo +nightly udeps --all-features --all-targets
    @echo "[+] No unused dependencies found"

# Catch accidental API breaks against the latest `mtp-rs` on crates.io (requires
# cargo-semver-checks).
#
# Checks the default-feature surface only: SemVer covers the stable core, and the
# `unstable-raw`, `virtual-device`, and `tracing` features are exempt (see the
# README's "Stability" section). The tool reads the version in Cargo.toml, so a
# deliberate break passes once the version says so (0.36.x to 0.37.0 is allowed to
# break), and the same break on an unbumped version fails.
semver:
    @echo "[*] Checking for accidental API breaks..."
    @if ! command -v cargo-semver-checks &> /dev/null; then \
        echo "[!] cargo-semver-checks not found. Install with: just install-tools"; \
        exit 1; \
    fi
    @cargo semver-checks --package mtp-rs --default-features
    @echo "[+] Semver check passed"

# Keep AGENTS.md and every CLAUDE.md under their word caps (scripts/docs-budget.sh, also run by CI)
docs-budget:
    @bash scripts/docs-budget.sh

# ==============================================================================
# Composite Commands
# ==============================================================================

# Run fast checks: fmt-check, clippy (with and without unstable-raw), test (default and all features), doc, docs-budget
check: fmt-check clippy clippy-stable test test-all doc docs-budget
    @echo ""
    @echo "[+] All fast checks passed!"

# Run all checks including slow ones: check + msrv + audit + deny + semver
check-all: check msrv audit deny semver
    @echo ""
    @echo "[+] All checks passed!"

# Auto-fix formatting and clippy warnings
fix: fmt
    @echo "[*] Running clippy --fix..."
    @cargo clippy --all-targets --all-features --fix --allow-dirty --allow-staged --quiet -- -D warnings
    @echo "[+] Fixed"

# ==============================================================================
# Release
# ==============================================================================

# Pre-publish validation for both published crates.
#
# Library: full `cargo publish --dry-run`. Builds the .crate file, verifies
# packaging, and compiles the packaged source. This is the real check.
#
# CLI: `cargo package --list` only, because the CLI depends on the lib via
# `version = "X.Y.Z", path = "../mtp-rs"`. `publish --dry-run` resolves that
# version against crates.io and fails when the new lib version isn't there
# yet. After the lib is actually published, run `cargo publish --dry-run
# -p mtp-rs-cli` separately (or `just release-dry-cli` below) to fully
# verify the CLI before publishing it.
release-dry:
    @echo "[*] Dry-run publishing mtp-rs (library)..."
    @cargo publish --dry-run -p mtp-rs
    @echo ""
    @echo "[*] Listing files mtp-rs-cli would publish (full dry-run needs the lib on crates.io first)..."
    @cargo package -p mtp-rs-cli --list --allow-dirty
    @echo ""
    @echo "[+] Lib dry-run passed and CLI file list looks sane. See docs/releasing.md for the publish flow."

# Full `cargo publish --dry-run` for the CLI. Only works AFTER the lib's
# new version is on crates.io.
release-dry-cli:
    @echo "[*] Dry-run publishing mtp-rs-cli (binary)..."
    @cargo publish --dry-run -p mtp-rs-cli
    @echo "[+] CLI dry-run passed."

# The last release step: wait until the CLI binaries actually shipped. Watches the
# tag's `Release` run (and, if it failed, the retry workflow's reruns), then checks
# that the Homebrew tap's formula names the new version. Fails loudly otherwise.
# Defaults to the CLI version in crates/mtp-rs-cli/Cargo.toml.
release-watch version="":
    #!/usr/bin/env bash
    set -euo pipefail
    version="{{version}}"
    [ -n "$version" ] || version=$(sed -n 's/^version = "\(.*\)"/\1/p' crates/mtp-rs-cli/Cargo.toml | head -1)
    tag="mtp-rs-cli-v$version"
    echo "[*] Finding the Release run for $tag..."
    run_id=""
    for _ in $(seq 1 30); do
        run_id=$(gh run list --workflow mtp-rs-cli-release.yml --branch "$tag" --event push --limit 1 --json databaseId --jq '.[0].databaseId // empty')
        [ -n "$run_id" ] && break
        sleep 10
    done
    [ -n "$run_id" ] || { echo "[!] No Release run for $tag after 5 min. Did the tag get pushed?"; exit 1; }
    echo "[*] Watching run $run_id (a macOS runner can take ~15 min to show up)..."
    if ! gh run watch "$run_id" --exit-status --interval 30 > /dev/null; then
        echo "[!] The first attempt failed. Waiting for the retry workflow's reruns..."
        retry_id=""
        for _ in $(seq 1 30); do
            retry_id=$(gh run list --workflow mtp-rs-cli-release-retry.yml --limit 10 --json databaseId,displayTitle \
                --jq "[.[] | select(.displayTitle == \"Retry $tag\")][0].databaseId // empty")
            [ -n "$retry_id" ] && break
            sleep 10
        done
        [ -n "$retry_id" ] || { echo "[!] The retry workflow didn't start. Rerun by hand: gh run rerun $run_id --failed"; exit 1; }
        gh run watch "$retry_id" --exit-status --interval 30 > /dev/null \
            || { echo "[!] $tag didn't ship after the reruns. The retry workflow opened an issue; see docs/releasing.md."; exit 1; }
    fi
    formula_version=$(gh api repos/vdavid/homebrew-tap/contents/Formula/mtp-rs.rb --jq .content | base64 -d | sed -n 's/^ *version "\(.*\)"/\1/p')
    [ "$formula_version" = "$version" ] \
        || { echo "[!] Release run passed, but the tap's formula says $formula_version, not $version."; exit 1; }
    echo "[+] $tag shipped: GitHub Release, installers, and Homebrew formula $formula_version."

# ==============================================================================
# Utility Commands
# ==============================================================================

# Fuzz one parse entry point for a short sweep (default: 5 minutes). See `crates/mtp-rs/fuzz/CLAUDE.md`.
# Example: `just fuzz fuzz_container_parse` or `just fuzz fuzz_object_info_parse 1800`.
# Requires the nightly toolchain and `cargo-fuzz` (`cargo install cargo-fuzz`).
fuzz target duration="300":
    @if ! rustup run nightly rustc --version &> /dev/null; then \
        echo "[!] Nightly toolchain not found. Install with: rustup toolchain install nightly"; \
        exit 1; \
    fi
    @if ! command -v cargo-fuzz &> /dev/null; then \
        echo "[!] cargo-fuzz not found. Install with: cargo install cargo-fuzz"; \
        exit 1; \
    fi
    @echo "[*] Fuzzing {{target}} for {{duration}}s..."
    # cargo-fuzz looks for `fuzz/` beside the package it targets, so run from the library crate.
    cd crates/mtp-rs && cargo +nightly fuzz run {{target}} -- -max_total_time={{duration}} -print_final_stats=1

# Regenerate the committed seed corpus under `crates/mtp-rs/fuzz/corpus/` (from `src/fuzzing.rs`).
fuzz-seeds:
    @echo "[*] Regenerating fuzz seed corpus..."
    @cargo test -p mtp-rs --lib --features fuzzing write_seed_corpus -- --ignored --quiet
    @echo "[+] Seed corpus updated"

# Remove build artifacts
clean:
    @echo "[*] Cleaning build artifacts..."
    cargo clean
    @echo "[+] Clean complete"

# Install required development tools
install-tools:
    @echo "[*] Installing development tools..."
    @echo ""
    @echo "Installing cargo-audit..."
    cargo install cargo-audit
    @echo ""
    @echo "Installing cargo-deny..."
    cargo install cargo-deny
    @echo ""
    @echo "Installing cargo-semver-checks..."
    cargo install cargo-semver-checks --version 0.51.0 --locked
    @echo ""
    @echo "Installing cargo-udeps (requires nightly)..."
    rustup install nightly
    cargo install cargo-udeps
    @echo ""
    @echo "[+] All tools installed"
