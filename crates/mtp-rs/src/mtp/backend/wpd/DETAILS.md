# Windows WPD backend: details

Read this before any non-trivial work here: editing, planning, reorganizing, or advising. Partial-read research: `docs/specs/wpd-partial-reads.md`.

The `mtp::backend::wpd` backend implements `MtpBackend` over the Windows Portable Devices COM API
(`windows` crate, `cfg(windows)`), as a sibling to `UsbBackend` — *not* a `Transport`, because WPD
speaks MTP itself and blocks the raw opcodes. Quirks and
semantics that differ from the USB/PTP backend, all hardware-verified on a Pixel 9 Pro XL:

- **Threading**: one dedicated `std::thread` per open device owns *all* COM pointers (they're
  apartment-affine / `!Send`), `CoInitializeEx(MTA)`, and serves one request at a time off a channel.
  `WpdBackend` holds only channel senders → `Send + Sync` with zero `unsafe` in the public path. A
  streaming download reads `IStream` chunks into a bounded channel; dropping/cancelling the receiver
  fails the worker's next send, which stops the read and releases the `IStream` — WPD "cancel" is
  just stop-reading + `Release` (no SIC class-cancel).
- **Streaming upload, transactional commit (partial-handle differs from USB)**: upload is
  `CreateObjectWithPropertiesAndData` → write chunks → `Commit`. The source is **streamed** straight to
  the worker over a bounded channel (`DATA_BOUND`), written chunk-by-chunk as it arrives — nothing
  buffers the whole file (peak memory ≈ a few in-flight chunks, ~1 MiB; verified ~13 MiB peak working
  set streaming a 300 MiB upload). The consumer drives the source, reports progress, and honors a
  `ControlFlow::Break` by closing the channel early. The object is created *before* all bytes arrive,
  so on a short close the worker releases the stream **without** `Commit` and probes the parent for any
  leftover partial. **Hardware finding (Pixel 9 Pro XL)**: `Release`-without-`Commit` discards the
  object entirely — both a cancel-before-any-data *and* a cancel after several MiB were written leave
  **no** partial object. So `UploadError::partial` is `None` on WPD (unlike the USB two-phase
  `SendObjectInfo`/`SendObject`, where the data phase can leave a partial the caller must clean up).
  The probe stays in the path defensively: a device that *did* keep a partial would surface its handle.
- **Upload dates go out as `WPD_OBJECT_DATE_MODIFIED`** (`props::write_date`, a `VT_DATE`), which the driver should
  send as the `SendObjectInfo`'s `DateModified`. A `VT_DATE` has no zone, and the reading side shows the driver passes
  the phone's wall-clock time through unconverted, so we write the wall-clock time the phone should show: a zoneless
  `NewObjectInfo::modified` as is, one with an offset (like the `Z` values `with_modified` recommends) converted to the
  PC's zone at that date (`SystemTimeToTzSpecificLocalTime`), standing in for Android's own `Z`→phone-local
  conversion over USB. Microsoft's property docs name no zone. The OLE conversion is in `ole_date.rs`, which
  `backend/mod.rs` also builds into non-Windows test builds so its tests run on any host. A date at or before
  1899-12-30 can't go out (the reading side treats it as "no date") and fails the upload with `InvalidData`, like an
  invalid date over USB. **Hardware-verified on a Pixel 9 Pro XL** (Windows 10 22H2, `f6b548a`, 2026-11-12, #67):
  `mtp-rs put` of files dated 2019-06-14 10:23 (CEST) and 2019-01-15 10:23 (CET), PC and phone both on Central
  European time, landed on the phone's own file system (`stat` over ssh) at exactly 08:23Z and 09:23Z, read back the
  same through `ls --json`, and `get` restored both mtimes; no upload failed. With the PC switched to Pacific time,
  the same 08:23Z file landed at 01:23 *phone* time: the driver converts neither way, so when PC and phone zones
  differ the phone gets the PC's wall clock, off by the zone difference, and a `get` on that PC still restores the
  instant it sent. Nothing over WPD tells us the phone's zone; over USB a `Z` date avoids this. Same result on Windows
  11 Pro 25H2 (Dell Latitude 3420, `d3d2e97`, 2026-11-12): both dates landed at 08:23Z and 09:23Z, listed as 10:23,
  and `get` (file and folder) restored them.
- **Forward-only resource streams**: `IStream::Seek` returns `E_NOTIMPL` on the Pixel. `stream_seek`
  falls back to read-and-discard, so ranged/resumed `download` (`ByteRange::From`/`Range`) and
  `read_range` stay correct (at the cost of reading the skipped prefix). Verified-seekable streams
  take the fast path. **Caveat**: because the skipped prefix is re-read, a resume from offset is
  O(offset) on such devices, and the usual "release the session and resume later" win shrinks — the
  device re-streams every byte before the offset on each resume. Resuming near the *end* of a large
  file re-reads almost the whole file. Prefer a single in-order pass (`ByteRange::Full` or windowed
  download) over many small offset resumes when the device's `Seek` is `E_NOTIMPL`.
- **Windows and `read_range` are real MTP partial reads where the driver allows** (`passthrough.rs`,
  research and probe numbers in `docs/specs/wpd-partial-reads.md`). WpdMtpDr runs raw MTP
  operations through `SendCommand` (`WPD_COMMAND_MTP_EXT_*`), so a window is one
  `GetPartialObject64` (0x95C1), or `GetPartialObject` (0x101B) for offsets that fit 32 bits on
  devices without the 64-bit op: execute, `READ_DATA` until the data is in, `END_DATA_TRANSFER`.
  No stream is kept, so a call between windows costs nothing.
  - **When**: the driver lists the three `MTP_EXT` commands (checked at open), the device's
    `DeviceInfo` has the op (one passthrough `GetDeviceInfo` on the first read, then cached), and the
    WPD object id is `o<hex>`, an undocumented WpdMtpDr detail. The parsed handle is checked once
    per object with a passthrough `GetObjectInfo` against WPD's name and size, since a wrong mapping
    would read another file's bytes. Anything else, and `read_range` with no length, takes the kept
    stream below. `can_read_partially_at` stays `true` at any offset either way: the stream path
    serves any offset too.
  - **Refusals**: a failed start (execute error, or no data and a non-OK response) sends that read to
    the stream. `Unsupported` or `AccessDenied` also turn the passthrough off for the session;
    `Disconnected` propagates.
  - **Never end a data phase early.** A consumer that stops mid-window (a cancel, a dropped
    download) gets no more chunks, but the worker reads the rest of the window and drops it, then
    ends normally. The driver's early `END_DATA_TRANSFER` is its own cancel (the probe saw
    `ERROR_CANCELLED` and a healthy session after one), and on Android that may hit the `io_cancel`
    race #54 removed `CLASS_CANCEL` for. Costs the rest of one window. A loop of early ENDs with no
    wedge is what it would take to change this.
  - **Never send `OpenSession`/`CloseSession` or a write through it**: the driver owns the session and
    caches object properties.
  - **Hardware** (Pixel 9 Pro XL, Windows 10 22H2, 2026-11-08, `examples/paced_with_calls.rs`, 1 GiB
    file, `MaxCancelDelay(500 ms)`): held open 28.9 s; paced with no calls 31.8 s; a folder listing, a
    4 MB photo, and a thumbnail between every 8th window 33.8 s, against 138 s before (each window
    after the calls re-read the prefix: 4.6 s at 128 MiB up to 27.5 s at 896 MiB); the same between
    every window 60–70 s, of which the calls themselves took 20–35 s, against a download that fell to
    2 MB/s and then failed with `ERROR_SEM_TIMEOUT` (0x80070079) before. Every result's SHA-256
    matched. 20 cancels mid-window, each followed by a listing: no wedge, the listing waited
    ~370 ms (the rest of the 8 MiB window, then the listing). **Reporter-confirmed on a POCO X6 Pro**
    (Windows 11, rev `0528271` = 0.38.1's Windows code, #61, 2026-11-11): a 4 MB passthrough read took
    0.15–0.16 s at any offset, against 16.6 s at 50% and 30.7 s at 99.6% for a stream reopen; a 1 GB
    copy while browsing took 43.9 s with thumbnails to make and 33.3 s cached (calls waited at most
    1.1 s), against 146 s and a 0.7 MB/s stall on 0.38.0 and 61 s on 0.37.3. Details in the spec.
  - **After that `ERROR_SEM_TIMEOUT`, the Pixel served no data** (`0x80070141`, device not available)
    while listings still answered, until `pnputil /restart-device` on its USB composite device. Seen
    twice, both on the old stream path. Worth knowing when a Windows report says reads fail but
    browsing works.
- **Otherwise, windowed reads continue on one stream**: the worker keeps the stream of the last `read_range` or
  `DownloadWindow` that stopped before EOF, with its position, and either request for the same object
  starting exactly there reads on from it. `DownloadWindow` (a window of a paced download) streams its
  chunks over a channel and keeps the stream only when it sent the whole window; EOF, an error, or a
  consumer that stopped reading releases it. A held-open `Download` keeps the worker for the whole
  transfer, which is why paced downloads use windows here too. Without this every window reopened the stream and, on forward-only devices,
  re-read the whole prefix: a 194 MB video on a Xiaomi POCO X7 Pro (Windows 11) fell below 1 MB/s by
  128 MB. **An open stream keeps the device busy** (any other request fails with "device busy"), so
  the worker releases it before serving any other request, and after `IDLE_READ_STREAM_RELEASE` (1 s)
  with no request, so a paused copy doesn't hold the phone. A window that follows other work or a
  pause reopens the stream and pays the prefix once. The worker drops the kept stream before
  `CoUninitialize`, also when the request channel closes without a `Shutdown`.
- **Any call can stall for minutes after changes on the phone** (#52): 301–377 s on a POCO X7 Pro under
  Windows 11, in a long-lived app, then normal service. `list`, a stale-handle `object_info`, and `delete` all
  did it, and File Explorer stalled the same way with no mtp-rs running (3–4 min), so nothing in this backend
  causes it. Linux never stalled on the same phone. Likely the same wait as the slow open after a first write
  (#43, ~37 s–5 min, five phones). No fix here, but apps can wrap calls in a timeout and report it: dropping the
  future is safe (the worker ignores the unread reply), though later calls queue behind the stuck one and a
  `delete` can still finish after the app gave up. **Phone logcat can't tell you the driver sent nothing**:
  AOSP logs commands with `ALOGV` and responses only when they aren't OK.
- **Diagnostics** (the `tracing` feature, `debug` level, targets under `mtp_rs::mtp::backend::wpd`): the worker
  logs every request served (`served List in 412ms (queued 3.1s)`; for `Download`/`DownloadWindow`/`Upload`
  that's the whole transfer), every release of the kept read stream with its object, offset, reason (`before
  <request>`, `not continued by <request>`, `idle for 1 s`, `worker shutdown`) and how long the `Release`
  took, and for `Download`/`DownloadWindow`/`ReadRange` whether the kept stream continued or a new one was
  opened, the `GetStream` time, the positioning (`Seek` worked, or failed with its HRESULT and the prefix was
  read and discarded, with bytes and time), and the bytes and time streamed (a window's time includes waiting
  for the consumer). `Thumbnail` logs its open and read times. Timing goes through `trace::DiagTimer`,
  zero-sized without the feature. Added for #61 (a paced download on a POCO X6 Pro under Windows 11 spent
  ~8 s per window once other calls ran between windows). To capture: enable `mtp-rs/tracing`, install a
  subscriber with the filter `mtp_rs::mtp::backend::wpd=debug` (`tracing-subscriber` with `env-filter`:
  `tracing_subscriber::fmt().with_env_filter(EnvFilter::new("mtp_rs::mtp::backend::wpd=debug")).init()`). The
  CLI has both built in: `RUST_LOG=mtp_rs::mtp::backend::wpd=debug mtp-rs get …` (`--trace` gives all of
  `mtp_rs=debug`), though one CLI command can't put other calls between windows.
- **`object_info` is strict; listing is lenient**: a single `object_info` lookup must *fail* for a
  deleted/missing object (it errors `NotFound` when no property resolves), whereas the per-child
  listing reader is lenient (an unreadable child degrades to a default record rather than failing the
  whole listing — mirroring the Lumix datetime leniency).
- **Opaque handles**: `ObjectHandle`/`StorageId` tokens are a *deterministic* hash of the WPD
  object-id string (`ids.rs`), so a `StorageId` the CLI prints stays valid across its
  one-process-per-command invocations. A `bimap` resolves tokens back to WPD id strings; a deleted
  object keeps its bimap entry (so its handle still resolves to a string) but resolves no properties.
- **Capabilities** are derived from `IPortableDeviceCapabilities::GetSupportedCommands` (sensible MTP
  defaults if the probe yields nothing). `supports_thumbnails` is `true`: `thumbnail()` reads the
  `WPD_RESOURCE_THUMBNAIL` resource on the worker (verified non-empty for a real JPEG on the Pixel);
  whether a *given* object has one is resolved at call time (objects without a thumbnail fail at
  `GetStream` → `Unsupported`/`NotFound`).
- **Events**: an `IPortableDeviceEventCallback` (`events.rs`), registered with `Advise` on the worker
  thread that owns the device, feeds a channel that `next_event` reads. It waits indefinitely, and a
  closed channel means the session ended (`Error::Disconnected`).
- **Selection**: on Windows, `open_first`/`open_by_serial` default to WPD (`Backend::Auto`), falling
  back to USB when no WPD device is present; `Backend::Usb` forces PTP-over-USB (e.g. a Zadig-bound
  camera), `Backend::Wpd` forces WPD.
- **WPD lists mounted volumes too, so enumeration drops them** (`com::enumerate`, #93). WPD's
  file-system driver (WpdFs, service `WUDFWpdFs`) serves every volume as a portable device, and
  `GetDevices` can return one first: mami-laptop's build SSD (`D:\`) came before the Pixel, so
  `open_first` opened the drive and the integration tests listed its root as the phone's. A device is
  left out when `GetDeviceProperty(pnp_id, "PortableDeviceIsMassStorage")` is a nonzero `REG_DWORD`:
  WpdFs sets it to 1 in the device's registry `Device Parameters`, the MTP driver doesn't set it, and
  reading it opens nothing, so a locked drive can't fail an open (verified on Windows 10 22H2 with a
  Pixel 9 Pro XL and a BitLocker SSD, `Get-PnpDevice -Class WPD` and the registry, 2026-12-08). Every
  open path goes through it. Over raw PTP a WPD-bound phone fails to open with `Unsupported` (nusb
  can't claim an interface another driver owns).
- **Toolchain**: build on Windows with the MSVC toolchain. The GNU one (`x86_64-pc-windows-gnu`)
  breaks on a non-ASCII user profile path (MinGW's ANSI `ld` failed on `C:\Users\Felhasználó`);
  MSVC's `link.exe` is Unicode-safe. `raw-dylib` means no Windows SDK import libs are needed either
  way.

