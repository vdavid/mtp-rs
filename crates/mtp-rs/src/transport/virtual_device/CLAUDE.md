# Virtual device transport

A `Transport` backed by local directories instead of USB (feature `virtual-device`, exempt from SemVer). It runs the full PTP binary protocol under the real `UsbBackend`, so every test against it exercises the real backend path. Consumers reach it through `mtp_rs::virtual_device` (`src/virtual_device.rs`, re-exports only): a new public hook needs a line there.

Module map: `config.rs` (public config), `state.rs` (object tree, handles), `handlers.rs` (one handler per opcode), `prop_list.rs` (`GetObjectPropList`), `builders.rs` (datasets), `registry.rs` (discovery, rescan, watcher pause, fault injection), `watcher.rs` (backing-dir watcher), `mod.rs` (`VirtualTransport` and tests).

## Must-knows

- **It models AOSP, on purpose.** `android: true` (default) behaves like Android's `MtpServer`, including its bugs (the `CopyObject` overwrite, forgetting a pending `SendObjectInfo`, edit-op refusals that wedge the device). Don't "fix" a modeled bug here: the host's guard is what the test proves. `android: false` models a PTP camera.
- **New config fields land with a default**, so `..Default::default()` keeps consumers compiling (`CONTRIBUTING.md`). `VirtualStorageConfig` deliberately has no `Default`.
- **Never answer an unknown parent with an empty OK list**: `GetObjectHandles` answers `InvalidObjectHandle`, as AOSP does. An empty list reads as an empty folder.
- **Device-sent strings go through `pack_device_string`** (truncates at 254 units like AOSP), never the host's fallible `pack_string` (`docs/protocol.md` § Strings).
- **`receive_bulk` honors `max_size`** like a USB read, so big containers arrive in 64 KiB pieces. A window of 64 KiB or less arrives whole, so a mid-window test forces a short read with `force_partial_read_caps`.
- **Dates live on the backing file's mtime**, not in state: fixtures seed one with `File::set_modified`.
- **`GetPartialObject64` (0x95C1) takes four params, `GetPartialObject` (0x101B) three.** They share `read_partial()` but parse separately.
- **The registries are process-wide**: tests use unique serials and clean up with `unregister_virtual_device()`.
- **Filesystem-watcher tests run in their own single-threaded pass** (`docs/testing.md`); don't fold them back in or inflate their timeouts.

Config knobs, fault injection, the AOSP models, watcher dedup and drain, and stale-handle simulation: `DETAILS.md`. Read it before any non-trivial work here: editing, planning, reorganizing, or advising.
