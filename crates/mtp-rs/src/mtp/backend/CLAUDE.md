# mtp::backend: the `MtpBackend` seam

`mod.rs` holds the crate-private `MtpBackend` trait, the `Backend` selector, and `ByteRange`. `usb.rs` is `UsbBackend` (PTP over a `Transport`: nusb, virtual, or mock). `wpd/` is `WpdBackend` (Windows, `cfg(windows)`). The virtual device and mock are `Transport`s under `UsbBackend`, not backends.

## Must-knows

- **All device-quirk logic lives in `UsbBackend`**: the root-listing fast path, Android/Samsung/Fuji fallbacks, >4 GB size resolution, recovery, and the upload partial-handle contract. Read `docs/device-quirks.md` before changing a fallback.
- **Root listings ask `parent=0xFFFFFFFF` first and fall back to `parent=0` only when the device declines** (`is_all_handle_rejection`: `Protocol` or `Io`). `DeviceReset`, `Timeout`, and `Disconnected` propagate: retrying hammers a wedged device (#18).
- **Keep `root_filter`'s check that the storage ID isn't itself a listed handle**: without it, a folder that owns that handle gets its children listed at the root.
- **Root writes send parent `0xFFFFFFFF` (`PtpHandle::SEND_ROOT`); `MoveObject` and `CopyObject` send `0`.** The spec is asymmetric. Don't unify them.
- **Non-root listings use `GetObjectPropList`, one property per request, never "all"** (`0xFFFFFFFF`). Capability declines turn it off for the session; any other refusal falls back for that folder only. Session failures propagate. A wrong listing is never silent.
- **`verify_copy` checks the answered handle**: Android answers a copy onto an existing name with OK and copies nothing, or overwrites in place (#59).
- **The answer policy is per device**: `UsbBackend::new` waits out long answers only on Android (`docs/uploads.md`, `ptp/session/DETAILS.md`).

`GetObjectPropList` listing policy, refusal classes, and hardware numbers: `DETAILS.md`. Read it before any non-trivial work here: editing, planning, reorganizing, or advising.
