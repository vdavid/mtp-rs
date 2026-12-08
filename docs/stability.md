# Public surface and stability

The SemVer policy and the road to 1.0. Read this before adding, changing, or removing anything public. The README's "Stability" section says the same to users.

The release that shaped this is 0.37.0 (#34). The goal: a 1.0 that's only a matter of waiting.

- **Stable core**: what the crate root re-exports (the backend-neutral `mtp::` API, `CancelToken`, `UsbSpeed`,
  `MtpMatchReason`, `MtpDeviceInfo`), plus `ptp::` in its first-class shape. **The root path is the promise**; nested
  `mtp::` paths work too. Every new stable item gets a root re-export.
- **Exempt from SemVer**: the `unstable-raw` feature (`transport::`, `MtpDeviceBuilder::open_nusb_device`,
  `PtpSession::open`, `PtpSession::open_reusing_existing`), the `virtual-device` feature (`mtp_rs::virtual_device`,
  `open_virtual`), the `fuzzing` feature (`mtp_rs::fuzzing`, doc-hidden, for `fuzz/` only), the `tracing` feature's
  event names and fields, and log output.
- **Nothing `nusb`-typed in a stable signature**, including errors and trait impls. `nusb` is 0.x, and its next release
  must not be able to force an mtp-rs major. Nothing in this repo needs `unstable-raw`: if a test, example, or the CLI
  starts to, or a consumer does, that's a gap in the stable core, so widen the core.
- **`ptp::` keeps wire formats private.** `pack`, `CommandContainer`, `DataContainer`, and dataset `from_bytes`/`to_bytes`
  are `pub(crate)`. Public only where a signature needs them: `ResponseContainer` and `EventContainer` as readable
  values, `PropertyValue::{to_bytes,from_bytes}` (the raw-bytes property calls), and
  `ObjectPropListElement::list_from_bytes` (`get_object_prop_list` returns a raw dataset). `mtp::` names no `ptp::` type
  in a signature except the `From` conversions, and `UtcOffset`, which is shared.
- **`#[non_exhaustive]` on anything the library produces or a spec can extend.** Caller-built types need a way in:
  constructors or `Default` plus field assignment. `tests/stable_api.rs` pins that from outside the crate, the only place
  the attribute bites. Deliberate exceptions: `VirtualDeviceConfig` (see CONTRIBUTING.md), `HotplugEvent` (no third state),
  `ListingItem` (a new kind must be a compile error, or it could vanish from a listing), and the ID newtypes.
- **Promoting `ptp::` at 1.0 is decided by data, not now.** During the quiet period, track whether `cargo-semver-checks`
  or the changelog shows a `ptp::` break. If `ptp::` stayed quiet, it's stable in 1.0. If not, 1.0 ships with `ptp::`
  behind a feature, and a later 1.x promotes it. Feature-gated to stable is additive; the other direction is breaking.
- **When to call it 1.0**: the clock restarted with 0.38.0 (2026-11-06, the `mtp::` download API, #60), the last breaking release so far; a later break restarts it. `ptp::` has had no break since 0.37.0 (2026-10-31). Track weeks since the last breaking change, per layer (`mtp::` and `ptp::`). At about 8–12
  weeks, release 1.0, possibly through a `1.0.0-rc.1`.
- **Retire API by deprecating, then remove at 1.0.** Removing it before 1.0 is a break and restarts the clock. To
  remove in 1.0: `PtpDevice::open_{first,by_location,by_serial}_with_timeout` (deprecated in 0.41.0; the builder
  replaces them, as on `MtpDevice`).

Policies (the README's "Stability" section says the same to users):

- **Patch for pure fixes**: a fix that changes no API ships as a patch, so `^0.38` users get it through `cargo update`.
  This matters for data safety: fixes that only land in a minor strand people on the old bug. Minors are for features
  and, before 1.0, breaking changes.
- **Changing a default** (timeouts, window sizes) isn't breaking. Put it in the changelog.
- **MSRV**: Rust releases from the last 12 months. A raise is a minor bump with a changelog line, not a SemVer break. See
  [docs/dependency-updates.md](docs/dependency-updates.md).
- **Security fixes** may change behavior in a minor. Latest release only, no backports. See [SECURITY.md](SECURITY.md).
  Data-safety bugs don't go to RustSec.

`just semver` compares the default-feature surface against the latest crates.io release, so the exempt features stay out
of it. It reads the version in `Cargo.toml`: a deliberate break passes once the version says so, and fails otherwise.

