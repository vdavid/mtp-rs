# transport: details

Read this before any non-trivial work here: editing, planning, reorganizing, or advising. Wedge evidence and what recovers what: `docs/notes/android-wedges-and-the-reset-kill-switch.md`.

## Transfer cancellation

Mid-stream download cancellation uses the USB Still Image Class (SIC) cancel
mechanism: a CLASS_CANCEL control request (bRequest=0x64) followed by draining
the bulk IN and interrupt pipes. This approach was validated against libmtp's
`ptp_read_cancel_func` (Florent Viard, 2017). Key implementation notes:

- **Android gets no CLASS_CANCEL at all** (#54): `cancel_transfer` drains the
  rest of the object instead, the same path a refused cancel takes. A
  CLASS_CANCEL races `MtpServer`'s own `io_cancel`, and losing that race ends the
  server until a replug, about one cancel in ten on a Pixel 9 Pro XL and a Galaxy
  S23 Ultra; the reset didn't revive the S23 either. Draining: no wedge in 150+
  runs on each phone, explicit cancels and dropped futures alike. Cost: the rest
  of the transfer (~2.5 s per 700 MB on the Pixel). `GetDeviceInfo` decides, in
  `DeviceInfo::runs_android_mtp_server`, through `Transport::set_drain_on_cancel`.
  **Samsung's vendor extension has no `android.com`**, so the check also accepts
  AOSP's edit operations (0x95C3–0x95C5). Cameras keep CLASS_CANCEL (#12).
  Evidence: [docs/notes/android-wedges-and-the-reset-kill-switch.md](docs/notes/android-wedges-and-the-reset-kill-switch.md).
- The drain must start **immediately** after CLASS_CANCEL: any delay (like
  polling GET_DEVICE_STATUS, which Android doesn't support) allows the device
  to enter an unrecoverable state.
- The drain uses maxpacket-sized reads with a 300ms idle timeout (matching
  libmtp and Windows behavior).
- **Some devices refuse CLASS_CANCEL with a STALL** (Xiaomi POCO X6 Pro on
  Linux, #43; its sibling X7 Pro accepts it). The device then keeps sending the
  object, so `cancel_transfer` drains anyway, in 64 KiB reads, until the
  closing Response arrives: the cancel costs the rest of the transfer, but the
  session stays in sync. Returning the STALL as an error instead left the rest
  of the object in the pipe and wedged the phone until a replug.
- **A CLASS_CANCEL that times out takes the same path as a refused one** (`cancel_was_not_acted_on`). The
  status poll after the drains then decides: a device that's silent there too is the wedge below and gets
  `Error::DeviceReset`. Returning `Timeout` right away skipped that check, so the caller never learned to
  reopen (Galaxy A57 on Linux, a second cancel soon after a reset, #43; from the code and the 0.3 s timing,
  not confirmed on hardware yet).
- **The drain recognizes the Response only as a short read whose length field
  matches** (`is_response_container`). File data has `03 00` at bytes 4..6 in
  about one read in 65,536, so a drain through a whole object that checked only
  the type code would stop early with data still queued.
- **A failed `ReceiveStream::cancel` flags the session for recovery** (except
  on `DeviceReset`, where the caller must reopen quietly), so the next
  operation drains instead of reading leftover bytes as its response.
- The interrupt pipe must also be drained: some devices (GoPro) freeze if
  the CancelTransaction event is left unread. **Unless a consumer's
  `next_event` is waiting**: it holds the interrupt endpoint until an event
  comes (and its pending transfer reads the CancelTransaction event anyway), so
  the drain takes the lock with `try_lock` and skips when it's held. Waiting
  for it hung every cancel and every recovery while an app read events (#79,
  Redmi Note 9 Pro on Linux; reproduced on a Pixel 9 Pro XL, macOS/nusb,
  2026-12-08, `test_cancel_mid_window_while_listening_for_events`: 60 s hang
  before, cancel in ~0.2 s after, 3 of 3).
- **After** the drains, GET_DEVICE_STATUS (0x67) **must** be polled until the
  device stops reporting Device_Busy, clearing any endpoint halts the status
  reports. SIC-compliant cameras wait for this before accepting new
  operations; skipping it left the Lumix DMC-TZ61 (#12) dead after every
  cancel. The order is the whole trick: drain first (for Android), poll after
  (for cameras). A healthy Android device answers this poll `OK` or fails it
  harmlessly; the poll is not what wedges the Samsung below (that was ruled out
  on hardware).
- **Interrupting an in-flight bulk read wedges Android devices** (Galaxy S23
  Ultra, qarmin's A15, #18, and a Pixel 9 Pro XL: not Samsung-specific). The drain
  that follows leaves the `GetObject` transaction unclosed: it idles out without
  ever seeing the closing Response container, the device then stops answering
  (GET_DEVICE_STATUS times out as `TransferError::Cancelled`, versus the fast
  `Stall` an unsupported device returns), and the session is dead. The wedge is
  intermittent. **Transfer size is not the trigger**: `doctor --probe-cancel`
  reported `wedged_recovered` on a 36-byte file (verified on a Galaxy S23 Ultra
  SM-S918B, macOS/nusb, 2026-07-20). Don't reason about "backlog size" when
  triaging.
  **The signature differs by device**: a Samsung surfaces `Error::DeviceReset` on
  the next op, a Pixel simply **hangs** with no error (verified on a Pixel 9 Pro
  XL, macOS/nusb, 2026-07-20), so consumer detection needs a timeout, not just an
  error match.
  Two ways in, with different outcomes on the same hardware and day:
  - An explicit `cancel()`, or a **dropped windowed** `GetPartialObject64`
    future whose drain runs through `recover_if_needed`, surfaces
    `Error::DeviceReset` and recovers **in software** with spaced retries
    (transport reset, then reopens that return `Timeout`, then
    `SessionAlreadyOpen`, then success).
  - A dropped **held-open streaming** `GetObject` (`FileDownload`) future did
    **not** recover in software: plain reopen and transport reset both failed,
    and it needed a physical replug.
- **How `cancel_transfer` handles it (design C):** when it detects the wedge
  (the `Cancelled` timeout above), it issues a session-less USB `DEVICE_RESET` to
  un-stick the transport and returns `Error::DeviceReset` instead of a false
  success. It does **not** reopen. Reopen is the caller's job and must be
  **quiet**: post-reset the device needs a beat with no USB traffic to finish
  tearing the old session down. Reopen immediately and you get
  `SessionAlreadyOpen`; *hammer* close/open at it (a tight retry loop) and it
  stays busy and re-wedges into a hard `Timeout`. So on `DeviceReset`: drop the
  device, wait a few seconds quiet, then open again (retry with idle-spaced
  backoff, not a tight loop). Paced downloads (the default) shrink what a cancel
  has to abort to one window, but they do **not** remove the wedge: a window
  future dropped mid-flight still wedges the device through the recovery
  drain. It's the recoverable flavor, though, so keep `HeldOpen` off Android.
  See `docs/debugging.md`.
- See `NusbTransport::cancel_transfer()` for the full implementation with
  detailed comments.

## Stall recovery and device reset

- Devices STALL a bulk endpoint to signal errors (cameras do this for
  unsupported operations); the halt persists until cleared, even across
  process restarts. Every bulk completion site clears the halt via
  `clear_halt` on STALL.
- **Blocking nusb ops (`clear_halt`, `claim_interface`, `set_configuration`,
  `open`, `list_devices`) go through the `blocking()` helper in
  `transport/nusb.rs`, never `.await`.** nusb wraps them in `MaybeFuture`s
  backed by a blocking syscall; awaiting one panics at runtime ("Awaiting
  blocking syscall without an async runtime") unless the consumer enables
  nusb's `tokio`/`smol` feature, which we don't (runtime-agnostic). The trap is
  that `impl MaybeFuture` also implements `IntoFuture`, so `.await` compiles and
  only blows up on real hardware — a STALL never fires against the mock/virtual
  transport, so a stray `.await` slips through CI (#12 hit it on the first
  camera stall, and it's acknowledged upstream in kevinmehall/nusb#212). The
  `blocking()` choke point removes the per-call-site `.wait()`-vs-`.await`
  choice and holds the rationale in one place; new blocking calls should use it.
  `control_in`/`control_out` are the exception: genuinely async via nusb's URB
  event loop, so those stay `.await` and must NOT go through `blocking()`.
- `Transport::reset_device()` / `PtpDevice::reset_device()` /
  `MtpDevice::reset_by_serial()` (plus `reset_by_location` / `reset_first`, and
  the `MtpDeviceBuilder` forms that honor `timeout` and `known_devices`) / the
  CLI's `mtp-rs reset` send the SIC DEVICE_RESET request (0x66), clear halts, and
  drain stale bulk data (without a PTP session), so they work on a device too
  wedged for `OpenSession` ("Transaction ID mismatch" / "expected Response
  container type" on every command).
- **The reset is a LAST resort on Android, not step two.** It can break the
  phone's MTP function until the user physically replugs: Android's `MtpServer`
  loses its endpoint and never re-arms, while USB keeps enumerating (verified on a
  healthy Pixel 9 Pro XL, macOS/nusb + `adb logcat`, 2026-07-21). Quiet spaced
  reopens come first, and they're enough for a Pixel's dropped-future wedge. Don't
  reword the reset docs back into "the recovery recipe".
- **But keep the automatic reset in `cancel_transfer`**: it only fires after a
  detected wedge. Control run (macOS/nusb, 2026-10-30): a Pixel 9 Pro XL's cancel
  wedge is `MtpServer` exiting on a lost `io_cancel` race (~1 cancel in 5 on a 697 KB
  file), dead with or without the reset, so the reset costs nothing there. A Galaxy S23
  Ultra recovered 4 of 4 with it and 0 of 2 without. Evidence:
  [docs/notes/android-wedges-and-the-reset-kill-switch.md](docs/notes/android-wedges-and-the-reset-kill-switch.md).
  On Android it's now a backstop: there's no CLASS_CANCEL to lose a race (§ Transfer cancellation).
- **The neutral reset is a free-standing selector, not a method on an open
  `MtpDevice`, and that's deliberate.** It claims the USB interface and stops;
  the regular opens run `OpenSession` + `GetDeviceInfo`, which a wedged device
  can't answer, so a method on an open device would be useless exactly when it's
  needed. Callers must drop the device first (holding it keeps the interface
  claimed, so the reset couldn't claim it) and reopen after, since the session is
  gone either way. Virtual devices return `Error::Unsupported`: no USB transport
  to reset.

## Streaming bulk OUT

Uploads go through `Transport::send_bulk_streaming()`, so a file is never buffered whole in RAM. Session-level upload rules: `docs/uploads.md`.

- PTP data containers can span multiple USB bulk transfers. The device
  detects end-of-data via a short packet (< max packet size) or a
  zero-length packet (ZLP) when the total is a multiple of max packet size.
- Each `Endpoint::submit()` call is a separate USB transfer. The header
  (12 bytes) is prepended to the first chunk so the device sees the PTP
  container header in the first transfer (matching libmtp behavior).
- Data is batched into 256KB USB transfers using nusb's low-level
  `allocate/submit/next_complete` API. `EndpointWrite` would be
  cleaner but requires ownership of the `Endpoint`, which lives behind
  a `Mutex` in `NusbTransport`.
- **Every bulk OUT wait is async** (`complete_out` in `transport/nusb.rs`:
  `next_complete` raced against a `futures_timer::Delay`, cancel-and-collect
  on timeout). Don't go back to `wait_next_complete`/`transfer_blocking`:
  they block the executor thread for the whole upload, so a consumer's
  timeout or `select` couldn't stop an upload mid-transfer. Because the wait
  is async, a dropped upload can leave one transfer in flight; `settle_out`
  collects it before the next send, so nothing queues behind it unseen.
- A ZLP must follow any non-empty bulk OUT transfer whose size is a
  multiple of `max_packet_size` (`needs_trailing_zlp`, used by both
  `send_bulk` and `send_bulk_streaming`). Without it, the device waits
  for more data and never answers: Pixel 9 Pro XL on streamed uploads; a
  Pixel 6a on an exact 512 B `SendObjectInfo` (a 221-char folder name)
  through `send_bulk`; a vendor-class device on a 16,384 B split-mode
  `SendObject` (macOS/nusb, 2026-12-03, #85 A/B). An explicit
  `send_bulk(&[])` (`end_send_phase`) already is a ZLP and gets no second.
- **`split_header_data` sends the 12-byte header alone, then streams the
  payload through `send_bulk_streaming`** as one transfer. Don't go back
  to one `send_bulk` per stream chunk: an unaligned chunk ends the data
  phase early with a short packet, and an aligned last chunk never got its
  ZLP (Garmin turns on split mode, #85).
- Mock and virtual transports use the default implementation, which
  buffers everything and calls `send_bulk()` when non-empty (an empty
  stream sends nothing).
- See `NusbTransport::send_bulk_streaming()` for the full implementation.

