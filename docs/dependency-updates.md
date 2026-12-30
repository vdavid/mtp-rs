# Dependency updates

Renovate (the Mend-hosted GitHub app) opens every dependency PR, and nobody runs `cargo update` by hand. This doc is
the playbook for triaging those PRs, plus the per-dependency decisions that `renovate.json` can't encode on its own.
Read it before merging or closing a Renovate PR, or before touching `rust-version`.

## MSRV policy

- **Promise**: we support the Rust releases from the last 12 months. `rust-version` in the root `Cargo.toml` is the
  oldest stable released within that window (or older, if nothing needs newer).
- **Raising it** is a minor version bump (0.x: the `x`) with a changelog line under **Changed**. It isn't a SemVer
  break: the 0.35.0 changelog called it "Breaking", and that wording stopped there. Raise it when a dependency or a
  language feature needs it; don't chase the window for its own sake.
- **Scope**: what consumers compile, so `mtp-rs` (every feature) and `mtp-rs-cli`, on each OS. Tests, examples,
  dev-dependencies, and the `mtp-bench` benchmark run on stable only.
- ❌ **Never cap a dependency in `Cargo.toml` (or hold it in `renovate.json`) for the MSRV.** A cap forces every
  consumer's graph onto the old version, even consumers on a new Rust. Consumers on the MSRV get a buildable version
  from Cargo's MSRV-aware resolver instead (`resolver = "3"`, the edition 2024 default, or
  `resolver.incompatible-rust-versions = "fallback"`).

## How CI checks the MSRV

The `msrv` job (and `just msrv`) runs `cargo update` with `CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback` on the
MSRV toolchain before `cargo check`, so it builds the graph a consumer on the MSRV would resolve, never the committed
`Cargo.lock`. `just msrv` puts the committed `Cargo.lock` back afterward and builds into `target/msrv`.

So the committed `Cargo.lock` is free to hold versions that need a newer Rust: it serves our stable-only tests and the
CLI binary we ship. A red `msrv` job means a consumer on the MSRV really can't build us: a dependency raised its MSRV
in a version our `Cargo.toml` floor requires, or it published no version our MSRV can build. Raise our MSRV, or (rarely)
lower our floor.

## Why Renovate can't keep `Cargo.lock` MSRV-compatible

Verified on 2026-10-27 against Renovate `main` (`lib/modules/manager/cargo/artifacts.ts`) and by running Renovate
44.181.0 locally (`--platform=local --dry-run=lookup`) with cargo 1.99.1:

- **In-range updates force the version.** With `rangeStrategy: "update-lockfile"` (cargo's default under `auto`),
  Renovate runs `cargo update --package <crate>@<locked> --precise <new>`, then `cargo update --workspace`. `--precise`
  ignores the MSRV-aware resolver: in a `rust-version = "1.87"` crate it took `sha2` 0.11.0 → 0.11.1 ("requires Rust
  1.88"), and the `--workspace` pass kept it. That's how PR #48 (and smb2's #25) went red on the MSRV jobs while
  touching only `Cargo.lock`.
- **`constraintsFiltering: "strict"` with `constraints.rust` doesn't fix it.** The `crate` datasource does attach each
  release's `rust_version`, but the comparison is unreliable: `"1.87"` let `serial_test` 4.0.1 (`rust_version`
  "1.93.1") through, a range like `"<=1.88.0"` filtered out every release (compatible ones too), and
  `semver-coerced` constraint versioning let 4.0.1 through again. Renovate doesn't read `rust-version` from
  `Cargo.toml` either (renovatebot/renovate#26314, open).
- **`lockFileMaintenance` doesn't either**: it runs a plain `cargo update`, and our workspace is on `resolver = "2"`,
  so the resolve isn't MSRV-aware.

Hence the split above: Renovate keeps `Cargo.lock` current (and inside the three-day window), and the MSRV job checks
the consumer's view independently.

## The three-day window in cargo itself

`.cargo/config.toml` sets `registry.global-min-publish-age = "3 days"`, which cargo reads from any directory in the
repo (`crates/mtp-rs/fuzz/`, `benchmarks/`, and CI included). Resolution refuses a younger version ("is too new
(published 26 hours ago, minimum age 3 days)") or leaves it `Unchanged` in a plain `cargo update`; versions already in
a lock stay accepted, so builds never break (verified on cargo 1.100.1 with a `--precise` dry run, 2026-12-16).

- **Older cargo ignores the key** silently, so the MSRV jobs (Rust 1.90) resolve without the gate (verified with
  `cargo +1.90.0 update --dry-run`, 2026-12-16).
- **Override once**, for an advisory fix, with nothing to undo:
  `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow cargo update -p <crate> --precise <version>`.
- ❗ A full re-resolve (bare `cargo update`, Renovate's lock maintenance) fails outright while any manifest requires a
  version younger than three days, or when upstream yanks every older release. It clears by itself once the release
  turns three days old; Renovate retries the next Monday.

## How Renovate is set up

- **Config**: `renovate.json`. Every package rule has a `description` with its reason, so read those first.
- **Release age**: every update waits three days after release (`minimumReleaseAge`). The `renovate/stability-days`
  check on a PR shows it passed.
- **Cargo range strategy**: `update-lockfile`, pinned by a rule. In-range updates move only `Cargo.lock`; a `Cargo.toml`
  floor is a promise to consumers and moves only on purpose (a fix we need, like `nusb`'s, or a major bump).
- **Non-major updates**: one grouped PR ("all non-major updates"), created weekly before 6am Monday (Europe/Budapest)
  and automerged once CI is green.
- **"CI is green"** means the `CI OK` job in `ci.yml`: it asks the API about every other job in the run and passes only
  if each concluded success or skipped, so a matrix leg cancelled because no hosted runner came (a 15-minute macOS queue,
  seen 2026-12-17) turns it red instead of slipping through. Fix that with `gh run rerun <id> --failed`.
- **Lock file maintenance**: one weekly PR (before 6am Monday) that re-resolves `Cargo.lock` (the workspace,
  `mtp-bench` included) and `crates/mtp-rs/fuzz/Cargo.lock`, so transitive deps that no manifest names move too.
  `minimumReleaseAgePackageManagerSync` passes the three-day window to cargo as `CARGO_REGISTRY_GLOBAL_MIN_PUBLISH_AGE`;
  without it the branch has no release timestamp and waits forever. CI builds the fuzz targets `--locked` too, via
  `fuzz-build.yml`.
  - ❌ **Never automerged; the weekly pass merges it by hand.** The re-resolve moves every crate its manifest
    range allows, `nusb` included, and `nusb`'s own no-automerge rule matches only its own PR. With automerge on, a
    new `nusb` would land on green CI without its real-device test (nearly happened with 0.2.10 in #102, 2026-12-29).
    `windows` and `windows-core` are pinned with `=`, so they can't move here.
  - **Before merging**, run `gh pr diff <n>` and look for a changed `nusb` version. If it moved, it needs its real-device
    test first (see "Per-dependency notes"). If it didn't, green CI is enough. Skim for a crate that
    jumped a lot, too: the PR is age-gated, not reviewed.
- **Major updates**: one grouped PR ("all major updates"), created monthly on the 1st, never automerged. Closing it
  doesn't stick: Renovate recreates it. To drop one package from it, add a rule (`allowedVersions` to hold a version,
  or `enabled: false`) and Renovate rebuilds the branch without it on its next run.
- **Security fixes**: immediate PRs, automerged.
- **Own PR, never automerged, labeled `needs-hardware-test`**: `nusb` and `windows`. CI can't observe how they behave
  against a real device.
- **Not managed at all**: `windows-core` (moves with `windows`), the Rust toolchain in workflows (moves with the
  MSRV), the libmtp benchmark crate (CI never builds it), and `dist`'s generated `mtp-rs-cli-release.yml` (its
  actions and runners move with `cargo-dist-version` and `dist generate`, and a newer Ubuntu runner would raise the
  glibc the Linux CLI binaries need). The hand-written `publish-homebrew-formula.yml` stays managed.
- **0.x "minor" bumps are breaking, but Renovate files them as minor.** Cargo treats `0.62` → `0.100` as incompatible,
  yet Renovate puts it in the automerge group, and CI is then the only gate. Any 0.x crate whose behavior CI can't
  observe needs its own no-automerge rule, like `nusb` and `windows` have.
- **Dependency Dashboard**: issue #19 lists open PRs, held and pending updates, and every detected dependency. It also
  has a checkbox that triggers a Renovate run.
- **Merging by hand**: squash-merge (`gh pr merge <n> --squash --delete-branch`), which matches what automerge
  produces (`Update … (#28)`).

## Triage a Renovate PR

1. Run `gh pr view <n>` (the body carries the release notes) and `gh pr checks <n>`.
2. For each red job, run `gh run view <run-id> --job <job-id> --log-failed` and look for the `error` lines.
3. Match the failure against the signatures below.
4. If it's green, still check the per-dependency notes: green CI doesn't cover device behavior.

## Failure signatures

- **`<crate>@X requires rustc Y`, only on the `Verify MSRV` jobs**: a consumer on our MSRV can't build us anymore (see
  "How CI checks the MSRV"). Raise our MSRV if Y is inside the 12-month window (see "Raising the MSRV"); otherwise
  look for why our floor needs that version. Never add an `allowedVersions` hold or a `Cargo.toml` cap for it.
- **Trait bounds not satisfied, with two versions of one crate in the paths** (for example
  `IPortableDeviceEventCallback: Interface`, with both `windows-core-0.62.2` and `windows-core-0.100.0` in the notes):
  Renovate bumped one crate of a family that must move together. See "Crates that move together".
- **Only the Windows jobs fail**: the `windows` family, or code under `cfg(windows)`.

## Crates that move together

- **`windows` and `windows-core`**: pinned to the same exact version (`=`) in `crates/mtp-rs/Cargo.toml`.
  `windows-core` is a direct dependency only so the `#[implement]` macro's generated `::windows_core` paths resolve
  (the WPD event callback in `mtp::backend::wpd::events`). Renovate ignores `windows-core`, so when a `windows` PR
  arrives, bump `windows-core` to the same version in that PR.

## Per-dependency notes

- **`nusb`**: the whole USB layer. Green CI proves only the mock and virtual transports. Before merging, run the
  integration suite against a real device (docs/testing.md, and `docs/debugging.md` for device setup). A `nusb` bump
  is no longer a potential mtp-rs major, even across a 0.x: no stable signature names a `nusb` type (`PtpError::Usb`
  holds an opaque `UsbError`), and what does is behind `unstable-raw`, which is exempt from SemVer. It still ships as a
  normal release with a changelog line for `unstable-raw` users.
- **`cargo-semver-checks`**: not a Cargo dependency. Pinned by hand in `.github/workflows/ci.yml` (`semver` job) and
  `justfile` (`install-tools`), so keep the two in sync, and check the new version is at least three days old. One lint
  is allowed in `crates/mtp-rs/Cargo.toml`: `enum_repr_variant_discriminant_changed`. Adding a code to a `ptp::` code
  enum moves the implicit discriminant of its catch-all `Unknown(u16)`, which that lint reports as a major break,
  though only an unsafe pointer cast can see it (the wire value comes from `u16::from`). It fired when #62 added
  0x95C2–0x95C5. A new code is additive, so don't count it as a `ptp::` break for the 1.0 decision (`docs/stability.md`).
- **`windows` and `windows-core`**: the WPD backend. CI on `windows-latest` compiles and runs the conformance harness
  but has no device, so verify against a phone on Windows before merging.
  - **0.62 → 0.101 needed no code change**: only `windows-core` moving with it (verified with `cargo check` and the
    CI clippy lanes cross-targeting `x86_64-pc-windows-msvc`, 2026-12-07). windows-rs skipped a `windows` 0.100 (only
    `windows-core` 0.100.0 shipped, with MSRV 1.95); 0.101 is back to MSRV 1.85, under ours. Its bindings come from
    the Windows SDK headers now, so a later bump can still move features, imports, signatures, and module grouping.
  - **Worth weighing**: windows-rs recommends that libraries skip the `windows` umbrella crate and generate only the
    APIs they use with `windows-bindgen`. That means fewer dependencies and less version churn for downstream
    consumers such as Cmdr.
- **`notify`** (optional, `virtual-device` only): a range across majors, `>=8, <10`, since no public type names it and
  our code builds unchanged against both. 9 needs Rust 1.91, so MSRV consumers resolve 8 and the committed `Cargo.lock`
  holds 9 (verified with `just msrv` on 1.90 and the `fs_watcher` tests on stable against 8.2.2 and 9.0.0, 2026-12-02).
  When 10 arrives, widen the range the same way if the code still builds against all of them, rather than bumping
  the floor.
- **`actions/checkout`**: majors are safe here. The v7 breaking change blocks checking out fork PR code under
  `pull_request_target` and `workflow_run`, and our workflows use neither trigger. Re-check if one gets added.
- **Rust toolchain in workflows**: Renovate's `github-actions` manager reads `toolchain:` inputs as a `rust`
  dependency. Unmanaged, it bumped the `msrv` job to 1.98 (PR #28, automerged), so a job named "Verify MSRV (1.85)"
  checked 1.98 while nothing looked wrong. The rule keeps Renovate away from it.

## Raising the MSRV

A deliberate, consumer-visible change. Touch every one of these in the same commit:

- `Cargo.toml`: workspace `rust-version`.
- `.github/workflows/ci.yml`: the `msrv` job's name and `toolchain`.
- `justfile`: the `msrv` recipe (its comments, the `rustup run` probe, and `cargo +1.xx.0`) and the header lines.
- `README.md` and `crates/mtp-rs/README.md`: the MSRV badge and the MSRV paragraph.
- `CONTRIBUTING.md`: the MSRV section and the "Submitting changes" step.
- `CHANGELOG.md`: a **Changed** entry ("The MSRV is now Rust B (was A)"), and a minor version bump at release.
