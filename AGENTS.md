# mtp-rs

For AI agents (human contributors: `CONTRIBUTING.md`).

Pure-Rust MTP/PTP library with no C dependencies: async Rust on `nusb`, no libmtp, no libusb. Two layers: `mtp::` for
high-level file transfer (backend-neutral: USB everywhere, WPD on Windows), `ptp::` for low-level protocol access
(cameras). A Cargo workspace: the library in `crates/mtp-rs/` (crates.io `mtp-rs`) and a CLI in `crates/mtp-rs-cli/`
(crates.io `mtp-rs-cli`, binary `mtp-rs`). Its biggest consumer is Cmdr, a file manager.

## Quick commands

- `just`: format, lint (also with `unstable-raw` off), test, doc. Run it before committing.
- `just fix`: auto-fix formatting and clippy warnings.
- `just check-all`: adds MSRV, audit, license, and `just semver` (accidental API breaks).
- `just release-dry`: `cargo publish --dry-run` for both crates. `just release-watch`: the last release step, waits until the CLI binaries shipped.
- `just fuzz <target> [seconds]`: fuzz one PTP parser (nightly).

## Project structure

```
crates/
  mtp-rs/
    src/{mtp,ptp,transport}/  # layers, each with a CLAUDE.md (map: docs/architecture.md)
    fuzz/                     # cargo-fuzz targets, own workspace
    tests/                    # integration.rs (real device), stable_api.rs (outside view), conformance.rs
    examples/                 # list_and_download, paced_download, fuji_capture, …
  mtp-rs-cli/                 # CLI; command reference in crates/mtp-rs-cli/docs/cli.md
benchmarks/mtp-rs-vs-libmtp/  # throughput vs libmtp (not published)
docs/                         # cross-cutting docs, specs/, notes/
```

## Docs

- **Before reading or editing code in a dir, read its `CLAUDE.md` and every ancestor `CLAUDE.md`.** Claude Code
  autoloads them; other agents must do it by hand.
- **`CLAUDE.md`** holds only must-knows: gotchas, guardrails, a 2–3 line module map, and a closing pointer to its sibling
  `DETAILS.md`. Aim for 300–400 words; 600 is the alarm. The litmus for a line: would an agent editing here silently
  break something without it?
- **`DETAILS.md`** holds the rest (flows, decisions, evidence), read on demand. New content defaults here. Never
  `@`-import it.
- **This file stays small** (cap 1,200 words, `just docs-budget`, part of `just`): it loads in every session and
  subagent. Add a router line, not a section.
- **Short paths** like `mtp/DETAILS.md` are under `crates/mtp-rs/src/`.
- **Single-source**: a mechanism lives in one doc (the `DETAILS.md` nearest the code, or `docs/` when it spans layers);
  everything else points to it by path. `docs/architecture.md` is a map, never how.
- **Describe current state**; git holds history. Keep the non-obvious why and the pain that justifies a constraint.
- **Evidence-anchor hardware claims**: `(device, host OS/backend, date, method)`. Undated device claims become
  landmines.
- **Keep in sync**: touch code in a dir, update its `CLAUDE.md` / `DETAILS.md`.

## Where to look

- **Planning across layers**: `docs/architecture.md` (the map and the public API at a glance).
- **Anything public** (adding, changing, deprecating): `docs/stability.md`.
- **A device misbehaving, or a fallback that looks removable**: `docs/device-quirks.md`.
- **Uploads**: `docs/uploads.md`. **Downloads, listings, hotplug**: `crates/mtp-rs/src/mtp/DETAILS.md`.
- **Cancels, stalls, resets**: `crates/mtp-rs/src/transport/DETAILS.md`. **Desync, long answers, receiving data**:
  `crates/mtp-rs/src/ptp/session/DETAILS.md`.
- **Tests**: `docs/testing.md`; the virtual device: `crates/mtp-rs/src/transport/virtual_device/CLAUDE.md`.
- **A physical device involved**: `docs/debugging.md` FIRST (`ptpcamerad` blocker, wedge recovery, fail-fast timeouts).
- **An issue or PR**: `docs/notes/community-threads.md` first (every thread so far, recurring contributors).
- **Wire format and strings**: `docs/protocol.md`; zoneless datetimes: `docs/device-quirks.md`. **Camera control via
  `ptp::`**: `docs/ptp-camera-features.md`. **CLI commands**: `crates/mtp-rs-cli/docs/cli.md`.
- **Releasing**: `docs/releasing.md`. **Renovate PRs, MSRV**: `docs/dependency-updates.md`. **Security**: `SECURITY.md`.
- **Wedged Android sessions, the reset kill switch**: `docs/notes/android-wedges-and-the-reset-kill-switch.md`.
- **Research spikes**: `docs/specs/` (`paced-uploads.md`, `wpd-partial-reads.md`).
- **Code style**: `docs/style-guide.md`. **The spec**: [MTP v1.1](https://github.com/vdavid/mtp-v1_1-spec-md).

## Hard rules

Each costs data or a replugged phone when broken. Details live behind the pointer.

- **Never a silent wrong or empty listing**: an all-skipped folder is an error, and an unknown parent is never an empty
  OK (`mtp/CLAUDE.md`).
- **No CLASS_CANCEL on Android, and the SIC device reset is a last resort there**: both can kill MTP until a replug
  (`transport/CLAUDE.md`).
- **`SendObjectInfo` and `SendObject` go out under one lock hold** (`ptp/session/CLAUDE.md`).
- **Never cut a device off while it's working**: no timeout of your own around an upload's answer or a long copy, and
  `NoAnswer*` is never retryable (`docs/uploads.md`).
- **Never send an edit-op window the phone refuses unread**, and every stopped windowed upload truncates and ends its
  edit (`docs/uploads.md`).
- **Never truncate a PTP string on the host**: names over 254 UTF-16 units fail with `Error::NameTooLong`
  (`docs/protocol.md` § Strings).
- **Session failures propagate** (`Timeout`, `Disconnected`, `DeviceReset`): no fallback answers them with more requests
  (`mtp/backend/CLAUDE.md`).
- **No device quirks database**: understand an issue first, then fix it where it lives, with evidence.

## Public surface

The root re-exports are the SemVer promise; every new stable item gets one. Nothing `nusb`-typed in a stable signature,
errors and trait impls included. `ptp::` keeps wire formats `pub(crate)`. `#[non_exhaustive]` on anything the library
produces or a spec can extend. A pure fix ships as a patch. Retire API by deprecating, then remove at 1.0. Full policy
and the 1.0 clock: `docs/stability.md`.

## Testing

- `cargo test --workspace` (mock), `cargo test -p mtp-rs --features virtual-device` (full protocol against a
  directory), `cargo test -p mtp-rs-cli --features virtual-device` (the built binary), `cargo test --workspace
  --all-features` (proptest).
- Real device: `cargo test -p mtp-rs --test integration -- --ignored --nocapture`, after reading `docs/debugging.md`.
- Windows from a Mac: `cargo clippy --target x86_64-pc-windows-msvc -p mtp-rs --all-targets --all-features -- -D warnings`.
- TDD where testable. A new device behavior gets a virtual-device model, so the guard is tested without hardware.
- Full guide: `docs/testing.md`.

## Design principles

- **Pure Rust**: no C, no FFI, no `-sys` crates.
- **Runtime-agnostic**: `futures` traits only, no tokio or async-std.
- **Stream-based**: peak memory per transfer is about one 64 KiB read, whatever the file's size.
- **Safe cancellation**: every transfer can stop and leave the session usable.
- **Type-safe handles**: newtypes prevent ID mixups.
- **Out of scope**: MTPZ, vendor extensions, playlist or metadata sync, pre-Android 5.0 workarounds.

## Workflow

- Run `just` before committing (fmt, clippy `-D warnings`, tests, docs). Public items need doc comments.
- Commits lead with impact (what the change achieves and why), conventional-commits style, no title cap, bodies welcome.
- Pure fixes ship as patches; read `docs/releasing.md` before cutting a release.
