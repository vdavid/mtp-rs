# mtp: high-level API details

Read this before any non-trivial work here: editing, planning, reorganizing, or advising. Uploads have their own doc: `docs/uploads.md`.

## Paced downloads (windows that free the session)

`Storage::download(handle, range)` reads a file as a series of streamed partial reads (windows), each
a bounded `GetPartialObject64` transaction, and frees the one-per-device PTP session between them.
`Storage::download_with_pacing(handle, range, pacing)` picks the `DownloadPacing`:

- `MaxCancelDelay(d)`, the default at `DEFAULT_MAX_CANCEL_DELAY` (2 s): windows sized from the measured
  speed to take about `d`. First window 8 MiB, then smoothed speed (device time only, half weight on
  the newest window) × `d`, rounded down to whole MiB, at least 1 MiB, at most `u32::MAX` (the
  partial read's `max_bytes`).
  **The speed is measured from the moment `download_window` returns**, so it counts only the time
  spent waiting for chunks: the yield before a window and the window's start aren't in it. On WPD
  that start is a stream reopen and seek whenever another call ran in between, and on a forward-only
  stream the seek re-reads the whole prefix, seconds deep into a big file. Counting it read as a slow
  link, shrank the next window toward 1 MiB, let in more calls, and so caused more reopens: a 1 GB
  copy fell to 0.7 MB/s on a POCO X6 Pro under Windows 11 (#61). Keep the start out of the clock. On
  USB it leaves out the window's first round trip (a few ms), so a window runs slightly over `d`.
  **A body that reads ahead reports the device time itself** (`DownloadBody::device_time`), and
  `FileDownload` believes it over its own waits. WPD's worker reads into a bounded channel while the
  consumer handles earlier chunks, so the consumer's waits leave out whatever the device did during
  the consumer's work: with a consumer writing each chunk to disk, 500 ms windows grew to 5.7 s
  (186 MiB) in seven windows (Pixel 9 Pro XL, Windows 10, 2026-11-08). USB reads on demand, so its
  body reports nothing and the waits are right.
- `FixedWindow(bytes)`: windows of that size (0 counts as 1).
- `HeldOpen`: one transfer for the whole range (`GetObject` for `Full`), the old `download`.

The policy lives in `FileDownload` (`mtp/stream.rs`, the `Pacer`); backends only provide
`download` (held-open, size passed in), `download_window` (one streamed partial read, no
`GetObjectInfo`), and `can_read_partially_at(offset)`.

Why (#60, Pixel 9 Pro XL, macOS/nusb, 2026-11-06, `mtp-bench` and a per-window probe):

- A held-open read owns the session for the whole file, and since #54 a cancel on Android drains the
  rest of it, with no cap: a 5 GB file cancelled at 1% over 2 MB/s held the device ~41 minutes.
- **Each window costs ~15–20 ms on top of its data, flat across the file.** A 4 KiB partial read takes
  ~5 ms (round trip plus Android opening the file), a 1 MiB one ~12 ms against ~3.5 ms of stream time,
  so each read also restarts the phone's send pipeline slowly. Cutting host-side copies changed
  nothing, so it's the phone. Hence 8 MiB windows ran at ~139 MB/s and 32 MiB at ~229, against
  268 MB/s held open, and a window sized to take ~2 s costs ~1% at any link speed.

Contract:

- **Windows start lazily** (first `next_chunk`); a held-open read starts at the call, and so does the
  fallback below, so a refusal surfaces from `download`, not the first chunk.
- **Fallback**: where `can_read_partially_at(offset)` is false (no partial-read op, like libhaze; or
  32-bit-only and past 4 GiB), the rest of the range is one held-open read.
- **A window closes in the call that returns its last bytes**: `FileDownload` reads the closing
  response right away, so `holds_session()` is `false` between calls at a window boundary and a
  listing runs at once. A short window (fewer bytes than asked) closes on the next call, which then
  starts the next window from where the bytes stopped. A window that sends more than asked is
  `InvalidData`.
- **Before each window after the first, the download lets queued calls in**
  (`MtpBackend::let_queued_calls_in`). On USB that's `OperationLock::let_waiting_calls_in`
  (`ptp/session/lock.rs`): with the session quiet, one yield; otherwise wait until it's been quiet
  (no holder, nobody waiting) for 3 ms, at most 500 ms. **A bare yield isn't enough on a
  multi-thread runtime**, two ways: the woken caller sits behind the transfer in tokio's LIFO slot,
  and a call made of several requests (an Android listing asks `GetObjectPropList` once per
  property) loses the lock between its requests to the transfer, woken on another worker. On a
  Pixel 9 Pro XL a listing waited out two or three 2 s upload windows that way (2026-11-11); with the
  quiet wait, one. Don't go back to a yield. WPD keeps the default yield: its worker serves
  requests in order. Tests: the `*_on_a_multi_thread_runtime` tests and `ptp::session::lock`'s.
- **"Quiet" also means no call between its requests** (`OperationLock::begin_call`, a drop-safe
  `CallGuard`, reached as `MtpBackend::begin_call`). The 3 ms settle covers a caller that sends its
  next request within it; a starved host's thread can be off the CPU longer, and on the virtual
  device at a load of 60–100 a root listing let 14 windows in between its two requests. On hardware
  that's one extra window (~2 s) per gap. So calls that finish inside one API call hold a guard for
  their whole length: `Storage::collect_in` (so `list_objects`, `collect_objects`, the recursive
  walk's per-folder step, and `copy_object`'s name check), `copy_object` itself, and in
  `UsbBackend` `list`'s own requests (prop-list properties, root fallbacks), `object_info` (the
  size lookup past 4 GiB), `storages`, `copy_object` with its verification, and
  `begin_windowed_upload`. **The streaming `ObjectListing` takes none**: it makes one request per
  `next()` with the consumer's work in between, and a slow consumer would hold every window of a
  transfer to the 500 ms cap. So a streamed listing keeps the settle-only behavior. A transfer never
  holds a guard (it would wait on itself). Tests that don't
  depend on the host's load: `a_call_paused_between_its_requests_still_finishes_first` for the guard,
  `the_transfer_waits_out_the_settle_time_after_the_last_request` for the 3 ms.
- `holds_session()` is for consumers with their own device lock (Cmdr): hold it while `true`, let
  other work in while `false`. Never block the download on a lock while waiting on the device.
- Edge cases: empty file or `offset == size` ⇒ `None`, no read issued; `offset > size` ⇒
  `InvalidData` before any I/O; a 0-byte read while bytes remain ⇒ `InvalidData` (a stall, not EOF);
  a short read advances by what arrived; `Range` past the end stops at the end. `size()` is the whole
  object, `offset()` the next byte (resume from there), `progress()` counts from the start of the
  file. `modified()`/`created()` come from the `ObjectInfo` fetched to start, at no extra cost.
- Stopping: `cancel()` between windows sends nothing; mid-window it cancels that window (on Android:
  drains it, ≤ the pacing target). Dropping is safe: between windows nothing is held; mid-window the
  `ReceiveStream` flags recovery and the next op drains.
- **WPD**: windows go through the worker's `DownloadWindow` request: one MTP partial read through
  the driver's passthrough where it can, else a continuation of the kept read stream like
  `read_range` (`crates/mtp-rs/src/mtp/backend/wpd/DETAILS.md`). Either way other requests run between windows; only the
  passthrough makes them free.

Tested against the virtual device in `transport/virtual_device/mod.rs` (the "Paced downloads"
block: reassembly, every pacing, ranges, 32-bit-only, no-partial fallback, short/stall reads via
`force_partial_read_caps`, the session free between windows, a queued listing getting in, cancel and
drop mid-window), plus `Pacer` unit tests in `mtp/stream.rs`. The virtual device's bulk reads
return at most the 64 KiB asked for, like USB (#63), so a window over 64 KiB arrives in several
chunks and is mid-window after the first. A smaller window (the tests use 512–4,000 bytes) arrives as
one chunk, so a test there needs a forced short read to be mid-window.
`examples/paced_download.rs` demonstrates it with no hardware. Real-device coverage:
`test_paced_download_matches_held_open_and_frees_session` in `tests/integration.rs` (`#[ignore]`),
and `mtp-bench --operations stream,paced,windowed` (cost) plus `list_during` (a listing's wait halfway through a
download, the benefit; see `benchmarks/mtp-rs-vs-libmtp/README.md`).

## Resumable (offset) streaming downloads

`Storage::download(handle, ByteRange::From(offset))` is a streaming download
that starts at a byte offset and streams `[offset, size)` to EOF. It reuses the
exact `ByteRange::Full` machinery (the `execute_with_receive_stream` →
`ReceiveStream` → `FileDownload` path, SIC class-cancel, multi-transfer data
container accumulation, `TransactionScope`/recovery), just driven by
`GetPartialObject64(handle, offset, max_bytes)` instead of `GetObject`.

The use case is **releasing the one-per-device PTP session**. An in-flight
`GetObject` owns the session until it finishes or aborts, so a host can't list
folders while a download is open (even a "paused" one that parked in place). With
this API a consumer can `cancel()` the in-flight download (drains the pipe via
the validated CLASS_CANCEL path, frees the session so navigation works again),
remember the bytes it kept, and reopen from exactly that offset to fetch the rest:
a true suspend/resume.

Contract:

- `offset == 0` is equivalent to `ByteRange::Full` (whole file), routed through
  `GetPartialObject64`.
- `offset == size` yields an empty stream that ends at a clean EOF (zero chunks).
  Resuming an already-complete file is a no-op, not an error.
- `offset > size` returns `Error::InvalidData` immediately, before any USB I/O,
  so it never hangs waiting for bytes the device can't supply.
- The returned `FileDownload` reports the **full** object `size()` (not the
  segment length), so a resumed download's progress/ETA stays anchored to the
  whole file.
- `GetPartialObject64`'s `max_bytes` is a u32, so a single call requests at most
  `u32::MAX` (~4 GiB) bytes from the offset; a larger tail is fetched across
  multiple resumes. The 64-bit *offset* is what lets a resume start past 4 GB.
- Cancellation mid-partial-stream drains/recovers exactly like the full streaming
  download (`crates/mtp-rs/src/transport/DETAILS.md` § Transfer cancellation and
  `crates/mtp-rs/src/ptp/session/DETAILS.md` § In-session desync self-healing):
  a follow-up operation on the same session works.
- Prefers `GetPartialObject64` (`0x95C1`, 64-bit offset), but falls back to the
  32-bit `GetPartialObject` (`0x101B`) when the device advertises only that (many
  PTP cameras, e.g. the Panasonic Lumix DMC-TZ61, issue #12). The fallback covers
  any offset that fits in `u32` (files up to 4 GiB); a resume past 4 GiB still
  needs the 64-bit op, else `Error::InvalidData`. A device with neither op returns
  `Error::Unsupported`. The op choice lives in `plan_partial_read` in
  `mtp::backend::usb` (unit-tested); `Capabilities::supports_partial_download`
  conflates the two ops into one flag, so it can't tell them apart, use it only as
  a coarse "some partial read exists" hint.

Tested against the virtual device in `transport/virtual_device/mod.rs`
(`download_stream_from_offset_*`, `cancel_mid_partial_stream_leaves_session_usable`).
`examples/resume_download.rs` demonstrates the full half-download → pause → list →
resume → verify cycle with no hardware.

## Partially-readable folders (tolerant listing)

A device can hand back a folder's handle list and then refuse to describe one of them. Sphaira
(Nintendo Switch homebrew) does this for one handle out of 50 (#22). One rejected `GetObjectInfo`
must not hide the other 49.

**What may be skipped.** All three have to hold, and the rule lives on `Storage::collect_objects`:

1. The handle list is already in hand, so the folder's membership isn't in doubt, only one entry's
   metadata.
2. The failing operation is read-only, so nothing on the device changed.
3. The device answered with a protocol response code, which closes that transaction cleanly and
   leaves the session usable for the next handle.

Exactly one case qualifies today: `GeneralError` on `GetObjectInfo`. **Don't add codes
speculatively** (`AccessDenied` would satisfy the rule, but no device has been observed doing it).
Adding one is a one-line change in `UsbBackend::list` once a device justifies it.

**Everything else stays fatal**: transport and session failures, malformed responses, cancellation,
stale handles, and any failure to enumerate the handles in the first place.

**All-skipped is a failure, not an empty folder.** If a non-empty handle list yields zero successes,
`collect_objects` returns the first error rather than `Ok(vec![])`. Don't "simplify" this away: an
empty Vec renders as an empty folder in a file manager and reads as "everything was deleted" to
anything syncing, so it turns a read failure into data loss. All-or-nothing rather than a
percentage, because a threshold would be arbitrary and this isn't: we learned nothing about a folder
we know has contents. A genuinely empty folder (no handles) stays an empty folder.

**The two APIs agree.** `ObjectListing::next` yields `Result<ListingItem, Error>` where `ListingItem`
is `Object` or `Skipped`, so `Err` keeps one meaning ("the listing is over") and a skip can't be
mistaken for a fatal error. `collect_objects` returns `ObjectCollection { objects, skipped }`;
`list_objects` is the same read with `skipped` dropped. Keep the streaming and collecting halves in
sync: if one learns a new distinction, so does the other.

**Consumers**: `mtp-rs ls` prints a stderr warning in both plain and `--json` modes and always emits
a `skipped` array (empty when nothing was skipped, so a script reads one field unconditionally);
`mtp-rs get` on a folder does the same for the objects it couldn't download; `doctor` reports `unreadable_root_objects`; `collect_objects_recursive` aggregates skips across a
whole tree walk.

**Testing it**: `force_object_info_error(serial, handle, code)` on a virtual device (by handle, in
process, armed after a listing), or `VirtualDeviceConfig::undescribable_objects` (by storage-relative
path, up front, for consumers testing their own binary out of process, for example a CLI or a FUSE
mount). The object stays present and readable by every other operation either way, which is what
makes it a model of the real device rather than a deletion.

**WPD**: the Windows backend's per-child listing reader is lenient (an unreadable child degrades to a
default record), so it never produces skips and `skipped` is always empty there. That asymmetry is
deliberate but undocumented in the WPD plan; don't assume parity.

## Cooperative cancellation for list/delete ops

`Storage::list_objects_with_cancel`, `list_objects_stream_with_cancel`, and
`delete_with_cancel` take an `Option<&CancelToken>`. The token is
`Arc<AtomicBool>`-backed, cheap to clone, and one-way (no reset; make a fresh
token per logical op). When set, `ObjectListing::next` checks before issuing
each `GetObjectInfo` USB roundtrip and bails with `Err(Error::Cancelled)`.

If you already have an `Arc<AtomicBool>` driving cancellation on the consumer
side (a write-operation intent flag, a shared abort signal, anything), use
`CancelToken::from_arc(arc)` to wrap it without a second polling task. The
constructor shares the atomic, so flipping the consumer-side bool also flips
the token; `Default::default()` builds a fresh one from scratch.

For per-handle list/delete this is sufficient and safer than mid-USB-transaction
cancel: each `GetObjectInfo` and `DeleteObject` roundtrip completes in
milliseconds, so there's no half-finished transfer to drain. The CancelToken
short-circuits the per-handle for-loop, which is where 1k-entry Android folder
listings spend their 15+ seconds when they can't use `GetObjectPropList` (see
`crates/mtp-rs/src/mtp/backend/DETAILS.md` § Folder listings via `GetObjectPropList`; on that path the token is checked
between the few per-property requests).

Streaming downloads keep using the SIC class-cancel path (`crates/mtp-rs/src/transport/DETAILS.md` § Transfer cancellation); that's a
different mechanism for a different problem (one big bulk-IN to drain).

## Watching for devices arriving and leaving

`mtp::watch_devices()` returns a `DeviceWatch`, a `Stream<Item = HotplugEvent>`
(`Arrived(MtpDeviceInfo)` / `Left(MtpDeviceInfo)`) driven by `nusb::watch_devices()`.
`DeviceWatchBuilder` tunes it (`known_devices` mirrors `list_devices_with_known`,
`settle_delay` overrides `DEFAULT_SETTLE_DELAY`, 500 ms). USB only: virtual devices are
registered in-process, so they never produce events even though `list_devices` includes them.
`examples/watch_devices.rs` needs hardware; the diff logic is unit-tested in `mtp/hotplug.rs`.

Three decisions worth not undoing:

- **Every USB event triggers a fresh `list_mtp_devices_with_known()` and a diff against the
  last known set; the event's own payload is only a trigger.** The payload can predate the
  device's descriptors being readable, so classifying from it silently drops real devices; and
  a `Disconnected` event carries just an opaque `nusb::DeviceId`, which can't be matched to a
  serial at all. Re-enumerating costs one syscall sweep per USB event and makes both directions
  correct. It's also what lets `Left` carry the full `MtpDeviceInfo`: consumers need the serial
  to know *which* phone left, and only the cache has it.
- **The settle delay exists because arrival detection is otherwise racy**, not for debouncing
  (coalescing is a side benefit: events during the delay fold into one enumeration). Cmdr hit
  this first and hand-rolled the same 500 ms wait.
- **Devices already connected are emitted as `Arrived` on first poll.** One consumer code path
  instead of enumerate-then-watch, and no gap for a device plugged in during startup to fall
  through. Consumers therefore must not enumerate separately, or they'll double-count.

Identity is keyed on `(location_id, vendor_id, product_id, serial_number)`, not `location_id`
alone: swapping phones between two enumerations, or an Android phone re-enumerating from
charge-only into file transfer (new product ID), must read as `Left` then `Arrived`. A failed
enumeration keeps the last known set rather than reporting everything as departed.

