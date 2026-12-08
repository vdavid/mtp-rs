# Architecture

The map of `crates/mtp-rs`: what lives where, how the layers depend on each other, and the public API at a glance. It
says what and where, then points to the doc that says how. Read it before planning work that crosses layers. Short paths
like `ptp/session/DETAILS.md` are under `crates/mtp-rs/src/`.

## Layers

```
mtp:: (MtpDevice, Storage, FileDownload, FileUpload, ObjectListing)   <-- backend-neutral high-level API
  |  Box<dyn MtpBackend>  (mtp::backend, pub(crate))
  +-- UsbBackend (mtp::backend::usb): PTP over Transport (nusb | virtual | mock)
  +-- WpdBackend (mtp::backend::wpd, cfg(windows)): WPD over COM
ptp:: (PtpDevice, PtpSession)   <-- cameras and protocol work (USB-only by nature)
  |
transport:: (Transport trait)
  |
nusb (USB)  or  VirtualTransport (filesystem, feature = "virtual-device")  or  MockTransport (unit tests)
```

- `MtpDevice` and `Storage` are thin façades over `Box<dyn MtpBackend>`. They speak neutral types and the neutral
  `mtp::Error`. `UsbBackend` holds the `PtpSession` and converts PTP to neutral only at its boundary (`to_ptp` /
  `from_ptp` on the neutral types, `From<PtpError> for mtp::Error`). Details: `crates/mtp-rs/src/mtp/CLAUDE.md`.
- All device-quirk logic lives in `UsbBackend` (`crates/mtp-rs/src/mtp/backend/CLAUDE.md`).
- The virtual device and the mock are `Transport`s under `UsbBackend`, not backends, so every test against them runs the
  real backend path (`crates/mtp-rs/src/transport/virtual_device/CLAUDE.md`).
- `WpdBackend` bypasses `ptp::` and `transport::` entirely (`crates/mtp-rs/src/mtp/backend/wpd/CLAUDE.md`).
- `ptp::PtpDevice` / `PtpSession` stay a separate, USB-only public API for cameras (`docs/ptp-camera-features.md`).

## Where things live

Under `crates/mtp-rs/src/`:

- `lib.rs`: crate root and the public re-exports (the SemVer promise, `docs/stability.md`).
- `error.rs`: `PtpError`, `UsbError` (private module, reached through `ptp::`).
- `cancel.rs`: `CancelToken` (re-exported at the root).
- `virtual_device.rs`: public home of the virtual-device config and hooks (feature `virtual-device`).
- `fuzzing.rs`: parse entry points for `fuzz/` (feature `fuzzing`, doc-hidden).
- `ptp/`: `codes.rs` (operation, response, event, format codes), `container.rs` (USB container format), `pack/`
  (binary encoding, `docs/protocol.md`), `types/` (`DeviceInfo`, `ObjectInfo`, `StorageInfo`, datasets), `session/`
  (transactions, recovery, `ptp/session/CLAUDE.md`), `device.rs` (`PtpDevice`).
- `mtp/`: `device.rs` (`MtpDevice`, `MtpDeviceBuilder`, backend selection), `storage.rs` (`Storage`), `stream.rs`
  (`FileDownload`, `DownloadPacing`, `Pacer`), `upload.rs` (`FileUpload`, `UploadPacing`, date learning), `hotplug.rs`
  (`watch_devices`), `event.rs`, `types.rs` / `object.rs` / `error.rs` (neutral types), `backend/` (the seam).
- `transport/`: `mod.rs` (`Transport` trait), `nusb.rs`, `mock.rs`, `virtual_device/`. Private without
  `unstable-raw` (`transport/CLAUDE.md`).

## Public API at a glance

- **Entry points**: `MtpDevice::open_first()`, `PtpDevice::open_first()`, `MtpDevice::list_devices()` and
  `PtpDevice::list_devices()` / `list_devices_with_known()` (enumerate, then `open_by_serial` / `open_by_location`; the
  PTP ones are USB-only), `PtpDevice::builder()` (timeout, `known_devices`), `watch_devices()` (hotplug stream),
  `MtpDevice::reset_by_serial()` (session-less transport reset), `MtpDeviceBuilder::open_virtual()` (feature-gated),
  `MtpDeviceBuilder::reuse_existing_session(id)` (USB-only, a session that survives across host processes, for the
  TP-7).
- **Key types**: `ObjectHandle`, `StorageId` (opaque `u64` newtypes, session-scoped tokens, not wire values),
  `ObjectFormat` (raw format code plus category helpers), `Capabilities` (`MtpDevice::capabilities()`, plus
  `supports_rename()` / `supports_upload()`), `ByteRange { Full, From(off), Range { offset, len } }`, `DownloadPacing`,
  `UploadPacing`, `UsbSpeed` (on `MtpDeviceInfo::speed` / `UsbDeviceInfo::speed`), `AnswerWait` (how long a copy,
  move, delete, or an upload's last answer may take).
- **Downloads**: streaming `Storage::download(handle, range)` returns a `FileDownload` that reads in windows of about
  two seconds and frees the session between them; `download_with_pacing` picks the pacing. Buffered:
  `download_to_vec`, `read_range`, `thumbnail`. How: `crates/mtp-rs/src/mtp/DETAILS.md`.
- **Uploads**: `Storage::upload` / `upload_with_progress` use the device's default pacing (`UploadPacing::KeepDates`),
  `upload_with_pacing` takes one, and `start_upload` returns a step-by-step `FileUpload`. How: `docs/uploads.md`.
- **Listings**: `list_objects`, `collect_objects` (with skips), the streaming `ObjectListing`, and the `*_with_cancel`
  variants.

## Dependency rules

- `mtp` (including `mtp::backend`) depends on `ptp`, `transport`, and `error`.
- `mtp::backend::usb` drives `ptp` over `transport`; `mtp::backend::wpd` drives Windows WPD COM directly.
- `ptp` depends on `transport` and `error`. `transport` depends on `error` and `nusb`. `error` depends on nothing
  internal.
- Never: `ptp` importing from `mtp`, `transport` importing from `ptp` or `mtp`, or a cycle.

## Design decisions

- **Two levels**: `mtp::` is the safe, media-focused API; `ptp::` is for cameras and protocol work, so users can drop
  down without reimplementing everything.
- **`Transport` is an internal seam**, public only with `unstable-raw`: required-method additions used to break anyone
  who implemented it, and camera users open a device rather than write a transport. It lets the mock and the virtual
  device stand in for USB.
- **Operations are methods on `Storage`**, not on the device with a storage ID, so IDs can't get mixed up.
- **Transfers stream**: peak memory per transfer is about one 64 KiB USB read, whatever the file's size.
- **No runtime dependency**: `futures` traits only, so any async runtime works (`nusb` is runtime-agnostic too).
- **Newtype IDs**: `ptp::ObjectHandle(u32)` / `StorageId(u32)` on the wire, opaque `u64` tokens in `mtp::`.

## Concurrency

- One PTP transaction at a time per device. `PtpSession` serializes them with `OperationLock` (`ptp/session/lock.rs`),
  which also counts waiters and calls in progress (`CallGuard`), so a paced transfer can let other calls in between
  windows (`crates/mtp-rs/src/mtp/DETAILS.md` § Paced downloads).
- `MtpDevice` is `Send + Sync`; `Storage` values share the device; the event stream can be polled from any task.
- `Drop` sends nothing (it can't run async work in a runtime-agnostic crate). A dropped transfer flags the session, and
  the next operation recovers first (`ptp/session/DETAILS.md`). `MtpDevice::close()` sends `CloseSession` best-effort;
  a session left open is closed and reopened at the next open.
- Cancelling a download: `transport/DETAILS.md` § Transfer cancellation. Stopping an upload: `docs/uploads.md`.

## Errors

- Layers: `nusb` error → `PtpError::Usb(UsbError)` (opaque, so `nusb` stays out of the API) → `PtpError::Protocol {
  code, operation }` → neutral `mtp::Error` (`NotFound`, `StaleHandle`, `Busy`, `Cancelled`, `Disconnected`, …).
- Build a `PtpError::Usb` with the crate-private `PtpError::from_nusb`. Don't add a `From<nusb::Error>`: a public trait
  impl would put `nusb` back in the API.
- `is_retryable()` is true for `Busy` and `Timeout` (`DeviceBusy` and `Timeout` on `PtpError`). The two errors'
  predicates must agree, so they classify USB failures by `nusb`'s kind, never by message text.
- `NoAnswerAfterData` (a device took every byte of an upload but never answered) and `NoAnswer` (a copy, move, or
  delete past its `AnswerWait` deadline) are deliberately not retryable: a resend ends the same way, or queues behind
  work still running.
