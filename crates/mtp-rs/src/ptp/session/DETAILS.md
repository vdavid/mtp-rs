# ptp::session: details

Read this before any non-trivial work here: editing, planning, reorganizing, or advising. Upload-specific session rules (one lock hold for `SendObjectInfo` + `SendObject`, the answer wait, ending a stopped data phase): `docs/uploads.md`.

## In-session desync self-healing (abandoned transactions)

A PTP transaction is command → (data) → response over one bulk pipe, and the
host's transaction-ID counter must track the device's. If an operation's future
is **dropped** after its command goes out but before the response is drained (a
superseded listing, a cancelled task, a `timeout` racing the future), or it
returns early on an I/O error, the device's reply is left in the pipe. Every
later operation then reads the *previous* reply, so the IDs desync by one
("Transaction ID mismatch: expected N, got N-1") and stay desynced: the session
is dead until reset. This is the in-session cousin of the cross-process poison
`reset_device()` fixes, and it's how a dropped Android/Xiaomi listing made a live
device look disconnected.

`PtpSession` heals this automatically and transparently:

- Every operation (`execute`, `execute_with_receive`, `execute_with_send`, the
  streaming send, and a `ReceiveStream`) is **armed** across its command→response
  cycle via a `TransactionScope` guard. A clean completion disarms; any other
  exit (drop, `?`, ID mismatch) flags shared `RecoveryState` with the in-flight
  transaction ID.
- The next operation, under the `operation_lock`, calls `recover_if_needed()`
  first: if flagged, it drains the bulk pipe via `cancel_transfer` (the validated
  CLASS_CANCEL + read-until-idle path) before sending, realigning the stream.
- Recovery is **lazy** (next-op, not in `Drop`) because `Drop` can't run an async
  drain in a runtime-agnostic crate. `ReceiveStream::drop` flags recovery when
  abandoned mid-stream; `cancel()` is still preferred (drains promptly, vs. on
  the next op). Consumers need no code changes.
- **A late reply to an earlier transaction is skipped, not fatal** (`is_stale_reply`
  in `ptp/session/mod.rs`, the libgphoto2 "suspecting old reply" rule). When a
  response carries an ID *behind* the current one, before any data arrived, the
  operation drops it and reads again, at most `MAX_STALE_REPLIES` times. Seen on a
  POCO X6 Pro (#43): after a refused CLASS_CANCEL, the cancelled download's
  closing reply arrived after the drain had stopped waiting, and the next listing
  read "expected 119, got 118"; every later command then read its predecessor's
  leftovers, across processes too. A reply with a *later* ID is still a desync
  error, and `CloseSession` never skips (a Leica answers it with ID 0).
- **A dead host process's leftover transfer is drained at open.** Recovery state lives in
  the process, so when a process dies mid-download, the next one starts unflagged while the
  phone still sends the rest of the object. If the `OpenSession` reply doesn't parse as a
  response, `send_open_session` calls `Transport::drain_bulk_in` (64 KiB reads until 300 ms
  idle, capped at 30 s; it sends nothing to the device) and asks once more. The drain also
  takes the dead transaction's reply and the reply to the first `OpenSession`, so the retry
  usually gets `SessionAlreadyOpen` and the close-and-reopen path finishes the job. Only a
  parse failure triggers it, so a healthy open costs nothing. Before this, each new process
  read one 512-byte chunk of the object as its reply and failed, until a replug (POCO X7 Pro
  on Linux, a process killed 50 ms into a 4 MB window, #43). Don't answer this with the SIC
  device reset: on a Pixel it kills MTP until a replug.
- **A dead host process's half-sent upload is answered at open, then `OpenSession` goes out
  again** (#95). When a process dies while upload data goes out, Android keeps reading bulk OUT
  as file data, so the next process's `OpenSession` arrives as the data's short end: the phone
  drops the file and answers the dead `SendObject` with `GeneralError` under *its* transaction
  ID, and never answers our command. `send_open_session` takes a refusal whose ID isn't 0 (the
  session-less ID `OpenSession` uses) as that, and sends `OpenSession` once more. An OK or
  `SessionAlreadyOpen` with an odd ID still counts as an answer. Before this, the first open after
  the kill failed with `GeneralError` and the second worked. **Hardware-verified on a Pixel 9 Pro
  XL** (macOS/nusb, 2026-12-08, `mtp-rs put` of 1 GiB killed with SIGKILL 3 s in, 3 of 3: the first
  open works, the log shows the retry, no file left). A killed *windowed* upload opened fine
  without it (it leaves the acknowledged prefix and an open edit, since nobody is left to clean
  up). One full wedge that needed a replug (a windowed upload hit a 1 s bulk timeout mid-write,
  then the process exited) didn't reproduce in a second run; #95 has the details.
- Tested against the mock with a controllable mid-receive suspension
  (`MockTransport::block_receive`) in `ptp/session/mod.rs`
  (`abandoned_receive_*`). The mock's `cancel_transfer` drains its queued
  responses to mirror a real pipe drain.

## Answers the device gives only when it's done (#79)

Some transactions answer only once the device finished the work: `CopyObject`, `MoveObject`, and
`DeleteObject` (no data phase; `PtpSession::execute_long`), and `SendObject` after its last byte. An
Android phone runs a whole copy inside the transaction (AOSP `doCopyObject`): a 6 GB copy took
~62 s and 2 GB to an SD card ~115 s on a Redmi Note 9 Pro (Linux, reporter's numbers), past the
30 s bulk timeout.

- **There's no progress to watch.** The bulk pipe is silent until the answer, nothing comes on the
  interrupt pipe, and `GET_DEVICE_STATUS` doesn't help: AOSP's `MtpFfsHandle` serves control
  requests only from `waitEvents()`, on the server thread that's busy copying (read on `main`,
  2026-12-08). The only signals are the answer and a disconnect.
- **`mtp::AnswerWait`** (`MtpDeviceBuilder::answer_wait`, per device, since how long to trust a
  device is about the device, not one call; a per-call override would be additive) picks the wait: `WhileConnected` (default, no deadline), `Within(d)`, or
  `ScaledBySize` (the upload rule in `docs/uploads.md`; a copy, move, or delete has no size to scale by, so it
  waits while connected). It maps to the crate-private `ptp::AnswerPolicy`, whose fourth value,
  `PtpDefault`, keeps a plain `ptp::` session as before: the bulk timeout for no-data ops, the
  size-scaled one after data, and the drain on an abandoned wait. Past a deadline: `NoAnswer`
  (no data) or `NoAnswerAfterData`. Neither is retryable.
- **An answer nobody waits for anymore is owed, on Android.** A dropped future or a missed deadline
  flags recovery with the transaction (`RecoveryState::flag_owed`, through `TransactionScope::set_owed`),
  and the next operation's `recover_if_needed` reads answers until that one comes
  (`await_owed_answer`), under the same deadline, before it sends. The old drain idled out
  after 300 ms while the phone was still copying; the next command then waited behind the copy
  and timed out, and the late answer turned up as a stale reply (the reporter's workaround leaned
  on `MAX_STALE_REPLIES`). A missed deadline there keeps the answer owed and fails that operation
  the same way, so a stuck phone can't block the next call forever under `Within`. Something that
  isn't a response in the pipe falls back to the drain.
- **Only where nothing can stop the device**: `UsbBackend::new` passes
  `DeviceInfo::runs_android_mtp_server()` to `PtpSession::set_answer_policy`. Android gets no
  CLASS_CANCEL (#54), and its server wouldn't read one mid-copy. Elsewhere (cameras, GPS units)
  recovery still cancels the transaction, which stops the device for real.
- Tests: `transport/virtual_device/long_operation_tests.rs`, with
  `VirtualDeviceConfig::long_operation_answer_delay`. **Hardware-verified on a Pixel 9 Pro XL**
  (macOS/nusb, 2026-12-08, `test_long_copy_outlasting_the_bulk_timeout`, copies on a session with
  a 1 s bulk timeout): a 1 GiB copy took 9.0 s and completed; after a copy dropped at 300 ms, the
  listing waited 13.7 s for the phone to finish, then returned the copy, and the session stayed in
  step. Run its setup at the usual timeout: a 1 s one cut a 1 GiB upload mid-write, and the phone
  then needed a replug. **Reporter-confirmed on a Redmi Note 9 Pro** (Android 12, MIUI 14, Linux,
  0.42.0, default builder: 30 s bulk timeout, default `AnswerWait`, event listener running, #79,
  2026-12-08): `copy_object` 6 GiB internal 60.3 s, 4000 MiB internal 40.5 s, 4000 MiB to a FAT32
  SD card 217.9 s, `move_object` 4000 MiB to the card 219.3 s, all `Ok`, the listing after each
  answered in 0.01 s; a 512 MiB copy to the card dropped after 3 s, and the next listing waited 19 s
  for it and found the whole file. On 0.38.1 the same 6 GB copy failed with `Timeout` at 30 s.

## Receiving data containers (multi-transfer convention)

PTP data containers may span multiple USB bulk transfers on receive too: some
devices (Garmin Forerunner 955, observed) send the 12-byte container header in
one bulk transfer and the payload in a follow-up transfer. **Any new code path
that calls `receive_bulk()` and expects a `DataContainer` must accumulate
transfers until `bytes.len() >= total_length` (read from the first 4 bytes of
the header) before parsing.** Use `ContainerReader` (`ptp/session/mod.rs`), which
`PtpSession::execute_with_receive` and `PtpDevice::get_device_info` share; don't
copy the loop. Skipping it breaks GetDeviceInfo on spec-compliant devices that split.

**A container whose last read fills the 64 KiB buffer is followed by a separate
empty read**: the zero-length packet that ends a data phase on a packet boundary
arrives as its own transfer when the buffer is already full. `ContainerReader`
skips exactly one empty read there and nowhere else (before data, mid-container,
twice in a row, after a short read all stay `Empty response` errors). Before #80
a buffered read of an exact 64 KiB multiple failed and the next op paid a ~300 ms
recovery drain (Pixel 6a, macOS/nusb, `read_range` of 65,524 bytes). `ReceiveStream`
has the same rule (`expect_zero_length_packet`).

`ReceiveStream` (the streaming download path) does **not** accumulate: it hands
each chunk out of a `BytesMut` with `split_to`, which advances the front, so the
buffer holds about one 64 KiB read no matter how big the object is. Peak memory
for a streaming download is that buffer plus whatever the consumer keeps, so a
4 GB file costs the same as a 4 MB one. **Don't reintroduce an accumulate-then-
slice shape here**: the old one held the whole object, because a PTP data
container for an object *is* the whole object.

Objects over 4 GiB don't fit a 32-bit `ContainerLength`, so responders send the
`0xFFFFFFFF` sentinel instead (MTP 1.1 appendix H.1) and the real byte count
comes from the `ObjectSize` object property. `ReceiveStream` handles both ends of
that: `execute_with_receive_stream_sized` takes the resolved size and stops on
the byte count, and without it the data phase ends at the first short packet
(the USB signal), with a zero-length packet tolerated as the terminator when the
payload exactly fills a read. `UsbBackend::download` passes the size for
`ByteRange::Full` only when `get_object_info_full` actually resolved it past
`u32::MAX`: a size still saturated at `u32::MAX` is unknown, not 4 GiB, and
passing it would truncate the download. Real-device coverage:
`test_big_file_over_4gib_round_trip` in `tests/integration.rs`, double-gated
behind `#[ignore]` and `MTP_TEST_BIG_FILE=1` so a plain `--ignored` sweep never
writes 4+ GB to someone's phone.

