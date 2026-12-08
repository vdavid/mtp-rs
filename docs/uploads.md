# Uploads

How an upload reaches the device: paced (windowed) uploads through Android's edit ops, the held-open `SendObject` path, the answer wait, and what a stopped upload leaves behind. Read this before any non-trivial work on uploads: editing, planning, reorganizing, or advising. The USB bulk-OUT mechanics underneath: `crates/mtp-rs/src/transport/DETAILS.md` § Streaming bulk OUT. Research and every hardware number: `docs/specs/paced-uploads.md`.

## Paced uploads (windows through Android's edit ops)

**The default keeps dates where it can and uses windows everywhere else (#68, David's option (a)).**
`Storage::upload` / `upload_with_progress` use `MtpBackend::default_upload_pacing`, which is
`UploadPacing::default()` = `KeepDates(DEFAULT_UPLOAD_WINDOW_TIME)` (2 s) unless `MtpDeviceBuilder::upload_pacing`
picked another. `upload_with_pacing` and `start_upload` take `KeepDates(d)`, `HeldOpen`, `MaxWindowTime(d)`, or
`FixedWindow(bytes)`; an explicit pacing always wins. `KeepDates` (resolved in `FileUpload::start`, so the
stream uploads and the step-by-step one follow the same rule):

- **Held open** when `NewObjectInfo::modified` is set and the session hasn't learned that the device drops
  dates. Windows lose the date on Android (see Dates below), a held-open upload keeps it on a Pixel.
- **Windows** (of about `d`) when the upload has no date, or the device drops dates anyway (a Galaxy S23
  Ultra ignores the sent date even held open, so holding it open buys nothing).
- **Learned per session, no device list** (`mtp::upload::UploadDates`, held by `UsbBackend`, `None` on WPD).
  After a held-open `KeepDates` upload whose date is more than three days from now, one `GetObjectInfo`
  reads the date back (`learn_dates`): within 27 h of the sent date is `Kept`, within 27 h of now is
  `Dropped`, anything else (no date, a phone clock in 1970) is `CantTell`, which stops asking and keeps
  dated uploads held open. The first verdict sticks. Why 27 h and three days: a zoneless date can be read
  at any offset from −12 h to +14 h, and Android reads a sent `±hhmm` as phone-local, so two readings of
  one instant can be 26 h apart; a sent date closer to now than twice that can't tell kept from dropped,
  so it's never read back (no cost for freshly made files). Unknown means held open: dates win. A
  failed read-back changes nothing. Only where windows are possible (`can_upload_in_windows`), so cameras
  and WPD never pay for it. Not exposed in `Capabilities` (that's derived once at open and returned by
  reference); add an accessor if a consumer needs to show it.
- **Windows that keep dates are learned too, by a probe** (#62, `probe_windowed_dates`, a second verdict
  in `UploadDates`). Some phones keep the date in windows (a Redmi Note 9 Pro, Android 12, MIUI 14:
  reporter's runs, `stat` on the phone), so holding their dated uploads open buys nothing. Before the
  first dated `KeepDates` upload of `WINDOWED_DATE_PROBE_MIN_SIZE` (32 MiB) or more, unless dates are
  known to be dropped, one upload claims the probe (`begin_windowed_probe`, so concurrent ones don't
  probe twice): a one-byte `.mtp-rs-date-probe-<pid>-<nanos>.tmp` in the same folder, one window,
  dated 2010, read back, deleted. `Kept` sends dated uploads in windows for the session; anything else
  (dropped, can't tell, any failure) keeps the held-open rule. Why a probe and not a real upload: on a
  Pixel the real file would lose its date, and dates win. Why one byte: a 1-byte window moves the date
  on a Pixel just like a big one (macOS/nusb, 2026-12-08). Why the size limit: a small dated upload
  costs little held open, so it never pays for a write the user didn't ask for. A probe dropped
  mid-way is deleted by the next operation like any dropped windowed upload; only a host that dies
  between the read-back and the delete leaves the one-byte file. **Hardware-verified on a Pixel 9 Pro
  XL** (macOS/nusb, 2026-12-08, `test_default_upload_pacing_keeps_dates` and a CLI `put` of a 48 MiB
  file dated 2019 with `RUST_LOG=mtp_rs::mtp::upload=debug`: probe `Dropped`, upload held open, date
  kept, no probe file left), **and on a Redmi Note 9 Pro** (reporter, Linux/nusb, 2026-12-08, `05a54c9`,
  the same test: held, held, windowed, windowed, every date 2019, `Kept`, no probe file left per adb).
- **Consequence for stops**: an undated default upload to Android is windowed, so a stop returns
  `UploadError::partial: Some` (a clean prefix), where a held-open one gives `None`. Tests of the held-open
  stop path pass `UploadPacing::HeldOpen` explicitly.

Where a windowed pacing meets
`MtpBackend::can_upload_in_windows` (the USB backend on a device listing 0x95C2–0x95C5, so
`Capabilities::supports_windowed_upload`), the file goes out as `SendPartialObject` windows inside one
`BeginEditObject`/`EndEditObject` edit and the session is free between them. Everything else (cameras,
Garmin, Kindle, Switch, WPD, an empty file) is one `SendObject`. Evidence, both phones, every number:
`docs/specs/paced-uploads.md`.

The policy is in `mtp::upload` (backend-neutral). `FileUpload` is the core, mirroring `FileDownload`: the
caller pushes chunks with `write_chunk`, a window opens with the first chunk after the last one closed and
closes in the call that hands over its last byte, so `holds_session()` is `false` exactly when other calls
run at once (for a consumer with its own device lock, Cmdr: `examples/upload_with_app_lock.rs`). Both kinds of
transfer read the caller's chunks from a `futures` mpsc channel and are `'static` futures kept in the
`FileUpload`, so one can stay in flight across calls; `InFlight::feed` drives the transfer until it takes a
chunk. `upload_stream` (behind `upload` / `upload_with_progress` / `upload_with_pacing`) is a loop over it:
read a chunk, tell the progress callback (a `Break` stops it as a cancel), `write_chunk`. A held-open upload
starts with its first chunk, so a `Break` before any byte went out creates nothing. Window sizes come from
the download `Pacer` (first 8 MiB, then measured speed × target, the window's time including the
consumer's, since another call waits for both), with `MtpBackend::let_queued_calls_in` before each window
after the first (`crates/mtp-rs/src/mtp/DETAILS.md` § Paced downloads says why a yield isn't enough).
Backends provide `begin_windowed_upload` and an `UploadBody` (`write_window` owns the body and hands it back,
`finish`, `abandon`, `keep_on_drop`); USB's is `UsbUploadEdit`.

Rules the hardware set; keep all of them:

- **The shape**: `SendObjectInfo` declaring size 0, a `SendObject` with no data, `BeginEditObject`, windows,
  `EndEditObject`. AOSP creates the file at `SendObject`, so skipping it leaves an undeletable ghost
  (`DeleteObject` 0x2012 until MTP restarts, both phones). A non-zero size makes the phone wait for that many
  bytes in the empty `SendObject`. `PtpSession::begin_edit_upload` sends the first three under one hold of the
  session lock, so the #62 race fix covers this shape. Size 0 means the phone can't refuse a too-big file up
  front, so `begin_windowed_upload` checks `GetStorageInfo` free space first (`Error::StorageFull`).
- **Never send a window the phone refuses unread**: on an object not open for editing, or at an offset past
  the edit's size. AOSP answers before reading the data, the data then reads as commands, and a Pixel needs a
  replug. `UsbUploadEdit` only ever writes at `acknowledged` (windows that answered OK) on an edit it opened;
  there's no offset parameter to get wrong. AOSP grows the edit only on a whole window, so a failed window
  leaves `acknowledged` right.
- **Every stop truncates to `acknowledged`, then ends the edit** (`abandon`). A stopped window's bytes stay on
  disk past the edit's size (both phones, 10 of 10), and an edit nobody ends stays open in the phone's server
  across sessions until MTP restarts. Skipped when the session is gone (`Timeout`, `Disconnected`,
  `DeviceReset`).
- **A dropped windowed upload is deleted** (§ Partial-handle contract says why). `Drop` can't send anything:
  `UsbUploadEdit::drop` calls `PtpSession::defer_edit_close(handle, acknowledged, delete)`, and
  `recover_if_needed` (the start of every operation) truncates, ends the edit, and deletes, after any pipe
  drain. Refusals there are harmless (no data phase). If the device is closed first, the object stays and the
  edit stays open on the phone. `delete` is false once the caller got the handle (`keep_on_drop`, called on
  every stop that returns `partial`), so a stop whose clean-up failed only ends the edit later.
  `begin_edit_upload` defers a delete around its own `BeginEditObject` for a drop mid-call, then cancels it on
  an answer (it uses `transact`, not `execute_locked`, so its own deferral doesn't run).
- **`UploadError::partial` is `Some(handle)` for every windowed stop the caller sees** (a `Break`, a source
  or device error, `FileUpload::cancel`) once the object exists: a clean prefix, possibly empty. The library
  doesn't delete it. Held-open Android uploads stay `None` (§ Ending an upload that stopped partway).
- **Dates** (#68): **a windowed upload can't keep its date on most phones.** The only thing that sets a
  file's mtime is the `futimens` at the end of `SendObject`, which opens the file `O_TRUNC`, so it can't
  come after the windows; every window's `pwrite` moves the date to now on a Pixel and a Galaxy S23
  Ultra. **A Redmi Note 9 Pro (Android 12, MIUI 14) keeps it**: its windowed uploads kept the sent date,
  read over MTP and with `stat` on its FAT32 SD card (reporter, #62, 2026-12-08). AOSP's edit-op code is
  identical in `android12-release` and `main`, so the difference is below `MtpServer` (kernel or file
  system), per device, and nothing in `DeviceInfo` tells: hence the probe above. `setObjectProperty` refuses
  everything but the file name (0xA80A `ObjectPropNotSupported`; `GetObjectPropDesc` marks `DateModified`
  read-only), a second `SendObjectInfo` for the name answers `GeneralError`, and a rename keeps the
  upload's date. `EndEditObject` and the media scan leave the date alone, and an edit with only a truncate
  moves it to now. Hardware-verified on a Pixel 9 Pro XL, file system mtimes read on the phone (macOS/nusb,
  2026-11-11, `android_edit_probe dates`); details in the spec. A Pixel keeps the sent date on a held-open
  upload, a Galaxy S23 Ultra never does. This is why `KeepDates` holds dated uploads open.
  **The `KeepDates` default is hardware-verified on the Pixel** (`test_default_upload_pacing_keeps_dates`,
  M1 Max host, macOS/nusb, 2026-11-12, 2 runs: dated uploads held open and kept 2019-06-14, the undated one
  windowed, verdict `Kept`; CLI `put` kept the date too), and on a Galaxy S23 Ultra (M3 Max host, macOS/nusb,
  2026-12-08, 1 run: the first dated upload held open and came back dated now, verdict `Dropped`, so the second
  dated upload and the undated one went in windows). **Upstream**: an AOSP patch makes
  `SetObjectPropValue(DateModified)` set the date
  ([bug 584828271](https://issuetracker.google.com/issues/584828271),
  [change 4435411](https://android-review.googlesource.com/c/platform/frameworks/base/+/4435411)). With it a
  windowed upload could keep its date by sending `EndEditObject`, then `SetObjectPropValue(DateModified)`
  (the edit's writes move the date, so the order matters). Not built: no shipped phone has it, and old ones
  never will, so `KeepDates` stays the default either way.
- A source shorter or longer than `NewObjectInfo::size` stops the upload (never a short window).
- The `SendPartialObject` response parameter is a server bug (length minus the first 16 KiB read), never a
  byte count.

Tested against the virtual device in `transport/virtual_device/paced_upload_tests.rs` (every stop mode, drops
between and mid-window, `FileUpload` step by step, the `KeepDates` default against a Pixel-like and a
Samsung-like (`keeps_upload_dates: false`) device, the model's refusals and ghost), unit tests for the date
judging in `mtp/upload.rs`, plus
conformance. Tests that need a state between or inside windows poll until it holds (`poll_until`): feeding a
chunk through the channel can return `Pending` once on its way, so counting polls is fragile. Real-device:
`test_default_upload_pacing_keeps_dates` (the `KeepDates` rule, any device),
`test_paced_upload_round_trip_with_listings`, and `test_upload_stopped_midway_then_session_works`
(`MTP_UPLOAD_PACING=time:2000` for windows) in `tests/integration.rs`; `examples/android_edit_probe.rs` for
raw edit-op work; `examples/paced_upload.rs` and `examples/upload_with_app_lock.rs` with no hardware.

## Held-open uploads (`SendObject`)

Uploads use `Transport::send_bulk_streaming()` to avoid buffering the entire
file in RAM. Key implementation notes:

- **`SendObjectInfo` and `SendObject` go out under one hold of the session's
  operation lock** (`PtpSession::send_object_with_info`, built on the `*_locked`
  variants of `send_object_info` and `execute_with_send*`). AOSP's
  `MtpServer::handleRequest` forgets a pending `SendObjectInfo` on any other
  command, and `doSendObject` then answers `NoValidObjectInfo` (0x2015) without
  reading the data phase. On a Pixel 9 Pro XL that refusal wedged MTP until a
  replug: our bulk OUT waited for a device that was waiting to send its answer
  (macOS/nusb, 2026-11-11, `docs/specs/paced-uploads.md`). Two separate calls
  left a gap a few instructions wide, but a listing from another task got in
  about once per 1,000–3,000 uploads on the virtual device
  (`upload_survives_listings_from_another_task`), and at upload 42 on the Pixel
  through the old two-call shape, wedging it (1 run). With the fix: 1,400 of
  1,400 (`test_upload_with_concurrent_listings`). Don't split the two again.
  Low-level `ptp::` callers using `send_object_info` + `send_object_stream` still
  have the gap; the `send_object_info` docs say so. The virtual device models the
  AOSP behavior with `android: true`.
- **A `SendObject` refused before its data phase still costs the full timeout.**
  Noticing the early answer would mean reading bulk IN while the bulk OUT is
  pending, then cancelling an OUT transfer the device never reads; what the
  phone makes of the bytes that already went out (AOSP reads them as commands
  and drops them) hasn't been tried on hardware, so it isn't done. The lock above
  removes the trigger we know of.
- **After the last byte, the device gets as long as `AnswerWait` says for its
  answer** (`crates/mtp-rs/src/ptp/session/DETAILS.md` § Answers the device gives only when it's done): by default while
  it's connected; `AnswerWait::ScaledBySize` is the old rule, `answer_deadline`
  in `ptp/session/mod.rs` (the transport's `bulk_timeout`, 30 s by default, plus
  1 s per 4 MiB), which a plain `ptp::` session still uses. Read in 1 s steps
  (`Transport::receive_bulk_within`, which loses nothing on a `Timeout`) so a
  cancel is checked between them. A device answers `SendObject` only once it
  has stored the file: a phone does that as the bytes arrive, a Garmin Edge 850
  timed out 30–35 s after the last byte of a 3.6 GB file twice (the user
  cancelled a third run) and of a 151 MB one three times, and the next
  operation's recovery then cancelled the transaction and the device had
  dropped the file (Cmdr reports ERR-K5BBD and ERR-2QTNG, macOS/nusb,
  2026-12-01, read from the app's log, which can't tell a late answer from a
  last transfer that stalled; the late answer is the likely one). The cancel: `upload_stream` asks the progress callback every second
  during the wait (`finish_asking`), and a `Break` flips the `FileUpload`'s
  stop token, which `UsbBackend::upload` hands to `send_object_with_info`; the
  session then ends the transaction at once (`recover_if_needed`) and returns
  `Cancelled` with the object as `partial`. `Storage::upload` without a
  callback, and `FileUpload::finish`, wait as `AnswerWait` says. Past a deadline
  the call fails with `NoAnswerAfterData` (both `PtpError` and `mtp::Error`),
  never `Timeout`: the data arrived, so a consumer that retries timeouts would
  resend a whole file to a stuck device (Cmdr did, three times, with its bar at
  100%). It isn't `is_retryable`. ❌ Don't shorten
  the wait back to one bulk timeout, and don't wrap it in a timeout of your
  own: both cut off a device that's working. The virtual device models it with
  `send_object_answer_delay` (`transport/virtual_device/late_answer_tests.rs`).
- **The explicit cancel above is the one exit that doesn't leave the answer
  owed** (`scope.set_owed(None)` before its recovery): a cancel means "stop",
  so it takes the CLASS_CANCEL path even on a device that would otherwise wait.
## Partial-handle contract on upload failure

`Storage::upload` / `upload_with_progress` are two-phase: `SendObjectInfo`
creates the object on the device (returning a handle), then `SendObject` streams
the bytes. If the data phase fails or is cancelled, the device keeps a partial
(empty or truncated) object. Both functions return `Result<ObjectHandle,
UploadError>`; on a data-phase failure `UploadError::partial` is `Some(handle)`
so the caller can `delete` it or retry the data phase to resume. The library
doesn't auto-delete it: that would issue hidden USB I/O to a possibly-gone
device, the leave-vs-delete behavior is device-dependent, and PTP's design
intends a failed `SendObject` to be retriable against the same handle. We push
the cleanup-or-resume policy to the consumer.

**The one deliberate exception: a dropped windowed upload** (the future, or a
`FileUpload`, dropped before it finished). Its handle never reaches anyone, and
a file cut short under its real name reads as a complete one to a person or a
sync tool, so the next operation on the session truncates it, ends the edit, and
deletes it (§ Paced uploads). Every stop the caller sees (a `Break`, an error,
`FileUpload::cancel`) still returns `partial` and leaves the object alone. `From<UploadError> for Error` keeps
`?` ergonomic; callers drop `partial` unless they match on `UploadError`. The
virtual device creates the object (empty placeholder) at `SendObjectInfo` time,
like real devices, so the handle is real before the data phase.

This section is the held-open path (`SendObject`). A windowed upload (§ Paced uploads) always returns
`Some(handle)` with a clean prefix once the object exists.

**Android removes the object itself when a held-open upload stops partway, so `partial` is
`None` there.** After a source failure (a progress `Break` arrives as one),
`UsbBackend::upload` asks `GetObjectInfo` once: `InvalidObjectHandle` means the
device dropped it, any other answer keeps `Some`. See the next section for why
the device drops it.

## Ending an upload that stopped partway (#62)

A `SendObject` that stops mid-data (a `ControlFlow::Break`, a source error, or a
dropped future) leaves Android's `MtpServer` inside `MtpFfsHandle::receiveFile`,
reading bulk OUT as file data for as long as it takes. Before the fix, the next
command went in as file data: a 12-byte short packet, so the server logged
"unexpected short packet", unlinked the file, and answered `GeneralError` for the
*`SendObject`*. The host skipped that as a stale reply and waited for an answer
to its own command that never came: every first operation after a stopped
upload timed out (30 s by default), and the one after it worked. Deterministic,
not a race: 5 of 5 runs (Pixel 9 Pro XL, macOS/nusb, 2026-11-08).

The fix: `TransactionScope::set_sending` marks the data-out phase open, and
recovery calls `Transport::end_send_phase` before its drain. On Android
(`set_drain_on_cancel`) that sends a zero-length packet, which the server reads
as the short packet above, so it answers the `SendObject` and the drain takes
the answer. The data sent before always ends on a whole `max_packet_size`, so
the ZLP is the first short packet. A source failure (`Io`) runs this at once,
inside `execute_with_send_stream`, so the upload returns with the session clean;
a dropped future and transport errors leave it to the next operation. Off
Android `end_send_phase` does nothing: `cancel_transfer`'s CLASS_CANCEL is PTP's
way to end a data phase, and no camera has been tried, so don't widen the ZLP
without one. **Hardware-verified on a Pixel 9 Pro XL** (macOS/nusb, 2026-11-08,
`test_upload_stopped_midway_then_session_works`, 268 MB file, stopped at 10% and
50%): 20 of 20 `Break` runs returned 0.05–0.44 s after the break and the next
listing took ~0.1 s; 20 of 20 dropped futures, next listing 0.14–0.29 s; four
500 MB runs the same. No object left behind in any run, no wedge, no replug. The
virtual device models the same AOSP behavior (`end_data_phase_short`), and
advertises `android.com` so the host treats it as Android.

