# Windows WPD backend (`cfg(windows)`)

`WpdBackend` implements `MtpBackend` over the Windows Portable Devices COM API. It's a sibling of `UsbBackend`, not a `Transport`: WPD speaks MTP itself and blocks raw opcodes, except through the driver's `MTP_EXT` passthrough.

Module map: `actor.rs` (the worker thread and its requests), `com.rs` (COM calls, enumeration), `passthrough.rs` (raw MTP partial reads), `props.rs` (properties, dates), `ids.rs` (opaque handles), `events.rs`, `ole_date.rs` (also built on non-Windows test hosts).

## Must-knows

- **One worker thread per device owns every COM pointer** (apartment-affine, `!Send`) and serves one request at a time. `WpdBackend` holds only channel senders, so it's `Send + Sync` with no `unsafe` in the public path.
- **An open read stream keeps the device busy**: the worker releases it before any other request and after 1 s idle.
- **Never end a passthrough data phase early**: a stopped window is read to its end and dropped. An early `END_DATA_TRANSFER` is the driver's cancel and may hit Android's `io_cancel` race (#54).
- **Never send `OpenSession`, `CloseSession`, or a write through the passthrough**: the driver owns the session and caches properties.
- **Check the parsed `o<hex>` handle against WPD's name and size once per object** before a passthrough read; a wrong mapping reads another file's bytes.
- **`IStream::Seek` can be `E_NOTIMPL`**: the fallback reads and discards the prefix, so a resume is O(offset).
- **Upload `partial` is `None` here**: `Release` without `Commit` discards the object.
- **Enumeration drops mass-storage volumes** (`PortableDeviceIsMassStorage`), or `open_first` can open a drive (#93).
- **`object_info` is strict, listing is lenient** (an unreadable child becomes a default record, so WPD never produces skips).
- **Build with MSVC**; the GNU toolchain breaks on a non-ASCII profile path. From a Mac: `cargo clippy --target x86_64-pc-windows-msvc -p mtp-rs --all-targets --all-features -- -D warnings`.

Threading, streams, passthrough, dates, the stall after phone changes, diagnostics, and hardware numbers: `DETAILS.md`. Read it before any non-trivial work here: editing, planning, reorganizing, or advising.
