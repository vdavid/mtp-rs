# Community threads and known device quirks

Catch-up reading for any agent that picks up issue or PR work, so you don't have to reverse-engineer history from a cold
start. Read this first when triaging a new issue or PR, and update it after work that affects community-facing context
(see [Updating this doc](#updating-this-doc) at the bottom).

Last updated: 2026-11-23.

## Intentionally / continuously open threads

### #6: Tested devices feedback tracker (open since 2026-04-13)

Reporter: [@juleskers](https://github.com/juleskers). Long-running tracker for
"device XYZ works" reports, intentionally kept open as a single thread instead of one issue per device.

Reports from this thread:

- **Fairphone 5** (Android 13, e/OS 3.0.4, LineageOS-derived): full integration suite passed on 2026-04-13. Added to
  README's tested devices table.
- **Garmin Forerunner 955** (reported by [@dasJ](https://github.com/dasJ) on 2026-04-26, PR
  [#10](https://github.com/vdavid/mtp-rs/pull/10) merged 2026-05-02): works in @dasJ's own app, with the
  `set_split_header_data(true)` quirk auto-applied for `manufacturer == "Garmin"` (in
  `MtpDeviceBuilder::open`). Same workaround as the Zune-era hardware from #3/#4, but auto-applied. The
  manufacturer-string match violates the "no device knowledge baked in" philosophy and is on the cleanup list once we
  have evidence it can be removed. The early `test_ptp_device` failure was a separate protocol bug (session-less
  `GetDeviceInfo` didn't accumulate split USB transfers), fixed independently of #10. **Confirmed on hardware
  2026-05-03**: the full read-only suite passes (11/11). The destructive tests have never passed on it: the first try
  died on the Android-only `Download` folder, and @dasJ didn't re-run after the tests learned the folder priority list
  (v0.13.3, 2026-05-05).
- **Google Pixel 8 Pro** (reported by [@max619](https://github.com/max619) on 2026-09-11, details on 2026-09-13):
  Android 17, both the read-only and destructive suites pass. In the README table as full support. The same person
  opened PR #32 that day, which merged and shipped in `mtp-rs-cli` 0.9.0.
- **Samsung Galaxy S23 and S23+** (reported by [@WildBenji](https://github.com/WildBenji) on 2026-09-11, S23 added on
  2026-09-13): works in their app [Android Bridge](https://android-bridge.com/), a free, unsigned macOS file-transfer
  app built on mtp-rs (drag-and-drop, SHA-256 copy verification, resumable moves). The integration suite was never run
  and the Android version is unknown, so the table says "used by Android Bridge" rather than claiming full support.
  Both are different models from the S23 Ultra already in the table. They agreed to the listing and to Android Bridge
  being linked, which is what the "Built with mtp-rs" section in both READMEs now does.

- **Montblanc Digital Paper e-Ink** (reported by [@ChristianSimonSU](https://github.com/ChristianSimonSU) on
  2026-09-22, details on 2026-09-23): works on macOS via the CLI, where they say mtp-rs is the only way to use the
  device locally. Integration suite not run (CLI user, not a Rust developer). It's an **Android device underneath**:
  VID/PID `0e8d:2008` (MediaTek's stock Android MTP ID), matched as `standard_class`, one `0x00010001` storage
  described as "Espace de stockage interne partagé" (Android's "Internal shared storage" in French), FixedRam,
  Hierarchical, every capability advertised. The customized view exposes only two hot folders (`Import to Montblanc
  Digital Paper` and `Export from Montblanc Digital Paper`). Folders and files created through mtp-rs persist across a
  replug and list fine, but the device's own ingest only picks up files **newly written directly into** the import
  folder: nested files are ignored, and `mv` into the import folder doesn't make them appear either, while
  `put --replace` does. That points to a non-recursive, write-triggered watcher on the device (Android's
  `FileObserver` is non-recursive, and a rename doesn't fire `CLOSE_WRITE`); a hypothesis, not verified. Firmware
  policy above MTP either way: every operation succeeds at the protocol level, so nothing for the library to detect.
  Side note: `free_space_bytes` reads `0x7FFFE000` (`Integer.MAX_VALUE` floored to 8 KiB) on a 51 GB storage. We
  parse it as a raw u64, so the clamp is on the device side; harmless, since nothing gates uploads on free space.

## Active threads

### #62: Keep the device browsable during uploads (opened 2026-11-08, our own)

Ours (`claude-created`), no external reporter, but it changes what consumers see on Android, so it belongs here.

- Fixed along the way: a stopped Android upload made the next call time out (v0.38.1), and a call from another
  task landing between `SendObjectInfo` and `SendObject` made Android refuse the upload and wedged a Pixel.
- Built: windowed uploads through Android's edit ops (0x95C2–0x95C5) (docs/uploads.md § Paced uploads), and
  a step-by-step `FileUpload` for apps with their own device lock. Spike and hardware numbers:
  `docs/specs/paced-uploads.md` (Pixel 9 Pro XL and Galaxy S23 Ultra, Samsung's closed server answered like AOSP).
- **Default**: windows wherever they don't cost a date (#68's `KeepDates`): a windowed upload is dated at its last
  write on most phones. A Galaxy S23 Ultra loses the date on every upload, held open included, so a Samsung user
  reporting wrong dates is #68 too, not a regression. A Redmi Note 9 Pro keeps it in windows too, so a one-byte
  probe before the first big dated upload learns that per session (shipped in 0.43.0, 2026-12-08).
- Shipped in v0.39.0 (2026-12-02), windows on by default for undated uploads.
- **What a consumer notices on a windowed upload**: a stopped upload leaves a clean prefix and
  `UploadError::partial: Some`, where a held-open one to Android leaves nothing; a dropped one is deleted by the
  next call.
- **Windows (WPD) keeps `Commit`**, so an upload there still holds the phone for the whole file: the passthrough
  can't carry writes (the driver caches object properties, `docs/specs/wpd-partial-reads.md`).
- **Xiaomi results** (@IoSonoPiero, 2026-12-08, EyeCanSee, Redmi Note 9 Pro, Android 12, MIUI 14.0.5, Linux,
  0.42.0): every test passed, no wedge, including a windowed upload to a FAT32 SD card from EyeCanSee's own code
  (`start_upload` + `MaxWindowTime`, its app lock held only while `holds_session()`), 512 MiB and 4,000 MiB,
  median call wait ~1.6–1.7 s. Their finding that windows keep dates on this phone led to the probe above; they
  asked for it. Numbers in `docs/specs/paced-uploads.md` § Redmi Note 9 Pro. Their POCO X6 Pro wasn't run. They then
  ran the dates test from `05a54c9` with the probe: the 48 MiB step went windowed and kept 2019, no probe file
  left. Shipped in 0.43.0 (2026-12-08); #62 closed.

### #43: POCO X6 Pro 5G results, a Linux cancel wedge, and a WPD wait (opened 2026-10-22)

Reporter: [@IoSonoPiero](https://github.com/IoSonoPiero) (see #41). Xiaomi POCO X6 Pro 5G, HyperOS 3.0.304.0 (WNLEUXM),
Android 16 (BP2A.250605.031.A3).

- **Windows 11 (WPD, `c59f64d`)**: read-only 11/12 (`test_ptp_device` `Unsupported`, expected), destructive 6/6.
- **Linux (Fedora 44, kernel 7.2, `v0.33.2`)**: `test_cancel_download_then_reuse_session` fails every time with
  `Io("endpoint stalled")`, then the phone stays wedged until a replug. Skipping it, everything passes (read-only 11/11,
  destructive 6/6). The X7 Pro passes the same test on Linux, and the X6 Pro passes it on Windows.
- **Cause**: the phone STALLs the CLASS_CANCEL control request, and `cancel_transfer` returned before draining, with
  the rest of the object in the pipe. `ReceiveStream::cancel` had also marked itself done without flagging recovery, so
  the next op read file bytes as its response (`got 45616`). Fix on branch `worktree-cancel-refused` (drain after a
  refused cancel, stricter response detection, flag recovery on a failed cancel; see `crates/mtp-rs/src/transport/DETAILS.md`
  § Transfer cancellation).
- **First hardware run of that branch (2026-10-22, `fb7f840`)**: the cancel now returns `Ok`, but the next listing
  failed with "Transaction ID mismatch: expected 119, got 118", and every reopen after it read the previous command's
  leftovers ("expected Response container type (3), got 2"). So the closing reply of the cancelled download arrived
  after the drain stopped waiting. Fix: skip a reply whose ID is behind the current one (`is_stale_reply`, see
  `crates/mtp-rs/src/ptp/session/DETAILS.md` § In-session desync self-healing).
- **Hardware-confirmed (2026-10-23, `d19ae00` = #44's head)**: on Linux the cancel test passes (cancelled at 24%,
  session healthy, full second download), read-only 13/13, destructive 6/6, and the >4 GiB round trip (4.36 GB, upload
  at 32 MB/s, download verified, 283 s), every open in 0.00–0.01 s. #44 rebase-merged and shipped in v0.34.2
  (2026-10-24). The X6 Pro is in the README's tested devices table.
- **Thought settled, reopened in #52: a ~2–5-minute wait on Windows on the first reopen after the first write since plugging in**
  (X6 Pro 136–208 s, X7 Pro ~5 min), absent on Linux. Timestamped runs: it's the *open* (`test_rename_file`'s open
  took 183.76 s, every other open 0.02–0.03 s), not the previous device closing; the four `WUDFHost.exe` processes sit
  idle. Checks on v0.34.2 (2026-10-24): after waiting 5 minutes, the second open took 0.02 s; back to back it took
  136 s, and File Explorer hung ("Not responding", even on "This PC") during the wait. So the phone or Windows' driver
  is busy for a couple of minutes after the first session's changes. We called it not ours and said long-lived apps
  don't see it; #52 shows the second part is wrong, so that thread carries it now.
- **Killed process mid-window wedged the phone until a replug (2026-10-24, POCO X7 Pro, Linux, v0.34.2 and v0.34.1)**:
  his app called `std::process::exit` 50 ms into a 4 MB `download_windowed` window. Every new process then failed its
  first command with `expected Response container type (3), got N` (N different each run): the phone kept sending
  the rest of the window, and each `OpenSession` read one 512-byte chunk as its reply. Fixed in v0.34.3: open drains
  the pipe and retries when the reply doesn't parse (see `crates/mtp-rs/src/ptp/session/DETAILS.md` § In-session desync self-healing). He
  suggested a PTP Device Reset at open too; declined, since it kills MTP on a Pixel. Not hardware-verified yet;
  asked him to rerun. Dropping a `WindowedDownload` between windows was fine (next listing 55 ms, re-download
  verified by SHA-256).
- **Galaxy A57 (remote, 2026-10-23)**: walking DCIM (279 files) took 12.8 s in his app on Windows, against 0.1 s for
  189 files on the POCO X7 Pro. That's the WPD listing path (`EnumObjects` plus per-object property reads; Windows'
  driver decides what it sends the phone), so #45's `GetObjectPropList` path isn't involved, contrary to his first
  guess. Untried idea if WPD turns out to be the bottleneck: `IPortableDevicePropertiesBulk`. He'll run
  `list_speed`, `prop_list`, and the suites on the A57 and other Samsungs after he's home (~2026-10-26).
- **Samsung results (2026-10-25, v0.34.3)**: Galaxy A56, A57, and Tab S11 5G
  ([comment](https://github.com/vdavid/mtp-rs/issues/43#issuecomment-6399998409)). Destructive 6/6 everywhere, read-only
  13/13 on Linux and 12/13 on Windows (`test_ptp_device`). All three accept `GetObjectPropList` on Linux. mtp-rs over WPD
  beat Explorer (A57 36 ms against 1.14 s, A56 267 ms against 4.02 s), so the `IPortableDevicePropertiesBulk` idea is
  dropped and the 12.8 s walk above stays unexplained. The open wait hit them too: A57 ~4 min, A56 87 s, Tab S11 37 s.
- **Samsung cancel on Linux**: A56 and Tab S11 wedge and recover through the reset. The A57 stuck: a cancel soon after a
  reset returned `Timeout` in 0.3 s, and the phone needed a replug. Fix in v0.36.2: a timed-out CLASS_CANCEL continues like a
  refused one and ends in `DeviceReset`.
- **A57 rerun on v0.36.2 (2026-10-30)**: the error is right now, but after the second back-to-back cancel the phone
  never came back (7 reopens, then a replug). It looked like the Pixel kill switch, so we ran the control on a Pixel
  and an S23 Ultra: the reset doesn't cause the Pixel's wedge and rescues the S23's, so **the auto-reset stays**. See
  [android-wedges-and-the-reset-kill-switch.md](android-wedges-and-the-reset-kill-switch.md). Whether the A57 hits the
  Pixel's `MtpServer` exit is unknown; its logcat after a replug would tell.
- **Test-harness gap it exposed**: after the wedge, later tests timed out, printed `SKIPPING`, and counted as passed.
  Fixed on the same branch: a hardware error fails the test once the device has answered earlier in the run
  (`should_skip` in `tests/integration.rs`); another app holding the device still skips.

### #61: WPD paced downloads slow down with calls between windows (opened 2026-11-08, fixed in v0.38.1)

Reporter: [@IoSonoPiero](https://github.com/IoSonoPiero), moving EyeCanSee to 0.38.0. POCO X6 Pro, Windows 11, a 1 GB
MP4 with `MaxCancelDelay(500 ms)` while the user browses (listings, thumbnails, 3–4 MB photos), their own device lock
around `holds_session()`. 0.37.3 took 61 s; 0.38.0 took 146 s with 20 calls between windows (8.3 s wait each), and fell
to 0.7 MB/s with ~200 calls (thumbnails still to make). Linux and small files were fine. Their guess (the kept stream is
released by every other request, and a forward-only stream re-reads the prefix) was right.

- **Three causes**, reproduced on a Pixel 9 Pro XL under Windows 10: every call between windows made the next window
  reopen the stream and re-read the prefix (14.6 s at 512 MiB, 28.6 s near the end); the pacer counted that as
  transfer time, shrank the windows, and let in more calls (the spiral); and the worker's read-ahead hid device time
  from the pacer, so with a consumer writing to disk 500 ms windows grew to ~6 s.
- **Fix**: each window is one MTP partial read through WpdMtpDr's passthrough (`passthrough.rs`, research in
  `docs/specs/wpd-partial-reads.md`), the speed clock starts after the window opens, and a read-ahead body reports
  its own device time. See crates/mtp-rs/src/mtp/DETAILS.md § Paced downloads and § Windows WPD backend.
- **David's Pixel numbers** (1 GiB, a listing, a 4 MB photo, and a thumbnail between windows): every 8th window 138 s
  before, 33.8 s after (held open 28.9 s); every window, a stall then failure before, 60–70 s after. 20 cancels
  mid-window, no wedge.
- **Released in v0.38.1 on 2026-11-11** (CLI 0.11.9).
- **Reporter-confirmed (posted 2026-11-11, run 2026-11-08 on `0528271`, same Windows code as 0.38.1)**: the probe found
  0x95C1, `Seek` is `E_NOTIMPL`, and a 4 MB passthrough read took 0.15–0.16 s at any offset against 16.6 s (50%) and
  30.7 s (99.6%) for a stream reopen. The 1 GB copy while browsing: 43.9 s (23 MB/s, 101 calls, at most 1.1 s wait)
  with thumbnails to make, 33.3 s (30 MB/s) cached. SHA-256 matched. They called it fixed; David said he'd keep the
  issue open until these numbers arrived, so it's ready to close.

## Closed and merged

Ordered by close date, oldest first.

### #1: 11th gen Kindle not detected (closed 2026-03-24)

Reporter: [@jannikac](https://github.com/jannikac). The Kindle exposed a vendor-class interface (`class=ff subclass=ff`)
instead of a standard MTP class, so `is_mtp_device` returned false. Fixed in v0.4.1 with a broader detection heuristic.
The "permissive interface scan" pattern that grew out of this was later formalized in #4. Case study:
[veszelovszki.com/a/mtp-rs-bugfix](https://www.veszelovszki.com/a/mtp-rs-bugfix/).

### #2: OpenSession transaction-id fix (merged 2026-04-01)

Reporter and fixer: [@num13ru](https://github.com/num13ru). OpenSession is a session-less PTP operation and must be sent
with `transaction_id = 0`. The old code routed it through the general `execute()` path, which assigned the first
in-session transaction id. Spec-correct fix, but the symptom was Kindle rejecting OpenSession with a non-zero TID.
Android tolerated it. Tested on @num13ru's Kindle Paperwhite. Their Kindle test screenshot lives in
[this comment](https://github.com/vdavid/mtp-rs/pull/2#issuecomment-4264713119), linked from the README's tested devices
row.

### #3 / #4: Low-level primitives for non-standard MTP devices (merged 2026-04-09)

Reporter and contributor: [@kelchm](https://github.com/kelchm) (Matthew Kelch). Started as a design discussion in #3
about whether the crate should grow a device-quirks registry. Outcome: no registry, but expose enough primitives so
consumers can drive odd devices out-of-tree. Shipped in #4:

- `PtpSession::execute` / `execute_with_receive` / `execute_with_send` made public, reachable via
  `MtpDevice::session()`.
- `PtpSession::set_split_header_data(bool)`: sends the 12-byte PTP container header and payload as separate bulk
  transfers, for devices that won't accept the combined form. Originally for Zune-era hardware, now also relevant for
  Garmin Forerunner 955 (#6 comment).
- `MtpDevice::list_devices_with_known(&[(VID, PID)])` and
  `MtpDeviceBuilder::known_devices(...)`: enumerate devices whose USB descriptors don't advertise standard MTP class
  codes.
- `MtpDeviceBuilder::open_nusb_device(nusb::Device)`: escape hatch for callers doing their own enumeration.
- macOS `SetConfiguration(1)` retry on `claim_interface` failure for vendor-class devices: IOKit doesn't publish
  interfaces until configuration is set.

The original PR proposal also had a `DeviceQuirks` struct with `manual_traversal`
and `split_header_data` flags plus a `detect_quirks()` callback. We deliberately turned that down: only two quirks
existed, and both could be set directly on the session. Premature abstraction. The current expose-the-primitive approach
keeps device knowledge out of the crate.

### #5: RUSTSEC-2026-0097: rand unsoundness (closed 2026-04-13)

Source: github-actions advisory. Not affected: `rand` is pulled in only transitively via `proptest` (dev-dependency),
so it never reaches downstream consumers. The trigger conditions (custom logger calling `rand::rng()` during reseed)
don't apply to our test builds either. Closed as not-affected.

### #7: Python bindings request (closed 2026-04-14)

Requester: [@dragon-Elec](https://github.com/dragon-Elec). Out of scope for this crate. The crate is MIT-licensed, so
anyone can build a `mtp-py` wrapper on top. Pointed to [mtp-mount](https://www.veszelovszki.com/a/mtp-mount/) as a
working consumer that exercises the full API.

### #8 / #9: Slow root listing on Kindle and other non-Android devices (merged 2026-04-26, shipped in v0.13.2 on 2026-04-27)

Reporter and fixer: [@num13ru](https://github.com/num13ru).
`GetObjectHandles(parent=0)` on the Kindle Paperwhite (12th gen) returned all 2541 objects on the storage instead of the
23 root-level items, and the post-hoc `ParentFilter::Exact` filter then triggered 2541 individual
`GetObjectInfo` round-trips. The `parent=0xFFFFFFFF` workaround that avoided this on Android was gated behind
`is_android()`, so the Kindle never reached it.

Fix: try `parent=0xFFFFFFFF` first for all devices, fall back to `parent=0`
only when the device rejects it with an error. An empty `Ok(_)` from the fast path is treated as a legit empty storage,
not a fallback trigger. 110× reduction in USB round-trips for root listing on the Kindle (2541 → 23). Tested end-to-end
on the Kindle and on Pixel 9 Pro XL. `is_android()` no longer exists (`Capabilities` replaced it), and
`Storage::list_objects_recursive` walks the tree via `collect_objects` on every device. Which errors count as "the
device rejected it" is narrower now: see the root-listing quirk in `docs/device-quirks.md`.

### #10: Garmin Forerunner 955 quirk and split-receive bug fix (merged 2026-05-02)

Reporter and contributor: [@dasJ](https://github.com/dasJ). PR added two things:

- README row for FR955 in the tested devices table.
- Auto-applies `set_split_header_data(true)` in `MtpDeviceBuilder::open` when `manufacturer == "Garmin"`. This is the
  same primitive Zune-era hardware needs (#3 / #4); without it, Garmin uploads fail. Manufacturer-string match
  violates the "no device knowledge baked in" philosophy and is on the cleanup list, but kept for now to ship a
  working device today.

The PR's failing `test_ptp_device` (`data container length mismatch: header says 281, have 12`) turned out to be a
separate protocol bug: `PtpDevice::get_device_info()` (the session-less variant) didn't accumulate split USB bulk
transfers the way in-session `execute_with_receive` already did. Garmin sends the 12-byte container header in one
transfer and the payload in a follow-up transfer (allowed by the PTP spec). Fixed by mirroring the in-session
multi-transfer loop and added two regression tests using the mock transport. Side-effect refactor:
`PtpDevice::transport` is now `Arc<dyn Transport>` instead of `Arc<NusbTransport>` so the mock can be plugged in.
@dasJ confirmed `test_ptp_device` passes on FR955 with the fix, and so does the whole read-only suite (11/11,
2026-05-03).

Follow-up: @dasJ also surfaced that the destructive integration tests assumed a `Download` folder, which is too
Android-specific. Refactored `tests/integration.rs` to walk a priority list of writable folder names covering
Android, Kindle, and Garmin, with `MTP_TEST_FOLDER` env var as override. Tests now skip cleanly with a helpful log
when no match is found. Released in v0.13.3 (2026-05-05); the destructive suite hasn't been re-run on the FR955 since.

### #11: CLI for MTP file transfer (merged 2026-05-27)

Contributor: [@dtretyakov](https://github.com/dtretyakov) (Dmitry Tretyakov). Motivation: macOS had no stable,
automation-friendly MTP CLI for development workflows, agents included. The PR added the `mtp-rs` binary (`devices`,
`info`, `ls`, `put`, `get`, `mkdir`, `rm`, `rename`, `mv`, `cp`, `doctor`), JSON output for scripts, virtual-device CLI
tests, and detection of Garmin-style devices that expose a vendor-specific interface named `MTP` (checked on a Venu
2/2S). Shipped the same day as `mtp-rs-cli` 0.1.0 with `mtp-rs` 0.17.0, plus follow-ups on top:

- Split the repo into a Cargo workspace (lib in `crates/mtp-rs/`, CLI in `crates/mtp-rs-cli/`), so the lib stays free
  of `clap`/`serde`/`tokio`, even as optional deps.
- Reverted the PR's switch to `PollWatcher` for the virtual device: it scans 20 times a second, forever, for every
  virtual-device user. The native watcher ran 10/10 green on macOS, so the flake it worked around was likely
  environmental. If it comes back, the fix is the sentinel drain (`crates/mtp-rs/src/transport/virtual_device/DETAILS.md` § Test-time backing-dir drain).
- Split the 1,412-line `cli/mod.rs` into per-command modules.

The root README credits Dmitry for the CLI.

### #13: "It cannot be used in Windows" (closed by reporter 2026-06-25; resolved via the WPD backend)

@klwaaa hit `Usb(Unsupported, "incompatible driver is installed for this interface")` opening a Redmi
Turbo 3 on Windows. Not a bug: nusb can only claim WinUSB-bound interfaces, but Windows binds phones
to its native WPD/MTP driver, so the raw-USB path can't open them (closing adb doesn't help — that's a
separate interface). The reporter closed it "not planned," but it motivated a real fix: a native
**Windows WPD-over-COM backend** behind the new backend-neutral `mtp::` API (pure Rust via the
`windows` crate, `cfg(windows)`). On Windows the high-level `mtp::` API now auto-selects WPD and works
out of the box — no Zadig, no extra deps — hardware-verified on a Pixel 9 Pro XL (read, write,
streaming up/download, thumbnails, capabilities; events deferred). Shipped in v0.23.0 (2026-06-28);
@klwaaa was notified on the thread the same day. The low-level `ptp::` USB API stays WinUSB-only on
Windows.

### #14: RUSTSEC-2026-0190: anyhow unsoundness (closed 2026-07-02)

Source: github-actions advisory. `Error::downcast_mut()` unsoundness in `anyhow` < 1.0.103. `anyhow`
is a direct dependency of the CLI crate, so we cleared it by bumping to 1.0.103 (b997daf) rather than
arguing non-affectedness.

### #15: RUSTSEC-2026-0205: scc double-free (closed 2026-07-08)

Source: github-actions advisory. Not affected: `scc` 2.4.0 was pulled in only transitively via
`serial_test` (dev-dependency), so it never reached downstream consumers, and the unsound path (a
user-supplied compare function that panics) is unreachable from `serial_test`'s usage. Cleared by
bumping `serial_test` to 3.5.0, which dropped `scc` entirely in favor of `parking_lot` — a
lockfile-only change (7184d25).

### #66: RUSTSEC-2026-0486: rustix xattr unsoundness (opened 2026-11-11)

Source: github-actions advisory. Not affected: `rustix` 1.1.4 came in only through `tempfile` (dev-dependency of both crates) and `crossterm` (via `comfy-table` in the unpublished `mtp-bench`), so it never reached downstream consumers, and nothing here calls the xattr functions. Cleared anyway with a lockfile-only bump to 1.1.6 (76e3966); `fuzz/Cargo.lock` was already on 1.1.6.

### #18: "A lot of problems with Samsung A15" (opened 2026-07-18; fixed and released same day in v0.24.0)

Reporter: [@qarmin](https://github.com/qarmin) (Rafał Mikrut, author of Czkawka/Krokiet), building
phone-backup software. His Motorola worked; a Samsung A15 "consistently freezes in the middle of file
transfer operations." He attached an integration-suite run showing the cancel test wedging the device
(`Cancel succeeded` then `list root after cancel - Timeout`), followed by "expected Response container
type (3)" desync on every later op.

Reproduced on a **Galaxy S23 Ultra** (David's hardware), which let us root-cause it locally instead of
round-tripping with the reporter. **Root cause**: interrupting an in-flight bulk read leaves the
`GetObject` transaction unclosed. The drain idles out without ever seeing the closing Response
container, the device then stops answering, and `cancel()` returned a false success so the consumer's
next call hung — the "mid-transfer freeze". Intermittent.

**Transfer size is not the trigger** (verified on the S23 Ultra SM-S918B, macOS/nusb, 2026-07-20).
`doctor --probe-cancel` reported `wedged_recovered` cancelling a **36-byte** file. Earlier notes framed
this as a "large-backlog cancel"; don't triage a new report by how big the transfer was. The same
session also split the wedge in two:

- An explicit `cancel()`, or a dropped mid-flight **windowed** `GetPartialObject64` (8 MiB window,
  dropped after 25 ms, `DeviceReset` out of `recover_if_needed`'s drain), recovers in software, but
  only with **spaced** retries: transport reset, then fresh opens returning `Timeout`, then
  `SessionAlreadyOpen`, then success.
- A dropped held-open **streaming** `GetObject` (`FileDownload`) did **not** recover in software:
  plain reopen and transport reset both failed, and it needed a physical replug.

Two wrong turns worth remembering (both ruled out on hardware): (1) the post-cancel `GET_DEVICE_STATUS`
poll (step 4, added for the #12 camera) is **not** the culprit — an early A/B looked decisive but was
warm-state luck. (2) An auto-reopen that hammered close/open post-reset **re-wedged** the device into a
hard `Timeout`: these devices need *quiet* idle time to tear the old session down.

**Fix (design C), shipped in v0.24.0**: `cancel_transfer` detects the wedge (`GET_DEVICE_STATUS` timing
out as `TransferError::Cancelled`, distinct from the fast `Stall` an unsupported device returns),
issues a session-less USB `DEVICE_RESET` to un-stick the transport, and returns the new
`Error::DeviceReset` (both `mtp::Error` and `ptp::PtpError`) instead of a false success. It does **not**
reopen — that's the caller's job, and must be quiet (drop the device, wait a few seconds, reopen with
idle-spaced backoff). `download_windowed` removes the *need* to cancel, not the wedge (a dropped window
future still wedges through the recovery drain), but its wedge is the recoverable one, so it stays the
recommended pattern for interruptible reads on Android. Verified end-to-end on the S23 (wedge → reset →
quiet reopen recovered on the 2nd attempt, no replug).

**Correction from later hardware work (2026-07-21)**: the wedge is **not** Samsung-specific (a Pixel 9
Pro XL wedges from the same dropped-future trigger), the Pixel's signature is a silent hang rather than
`DeviceReset`, and the transport reset is a **kill switch** on a Pixel: it breaks MTP until a physical
replug. The S23's apparent reset recovery is ambiguous, because the no-reset control was never run.
Don't ask the reporter to try `mtp-rs reset` on his A15 as a first move; ask for quiet spaced reopens
first. Full evidence:
[android-wedges-and-the-reset-kill-switch.md](android-wedges-and-the-reset-kill-switch.md).

Also spun off `docs/debugging.md` into a real-device debugging hub (ptpcamerad blocker, recovery
ordering, `MTP_TEST_TIMEOUT_SECS` fast-fail, Android gotchas).

### #17: `mtp-mountd` auto-mount daemon proposal (transferred out 2026-07-20)

LinuxBoy-96 proposed splitting `mtp-mount`'s FUSE logic into a library crate and adding a
`systemd --user` daemon that auto-mounts MTP devices on hotplug, so the whole Linux desktop gets
working MTP without gvfs. The pain is real (gvfs's FUSE layer answers plain writes with
`EOPNOTSUPP`, because POSIX doesn't know the file size at `open()` but `SendObjectInfo` needs it;
`mtp-mount` spools locally and uploads on `close()` instead). But it's an `mtp-mount` proposal, not
an `mtp-rs` one, so it moved to
[vdavid/mtp-mount#1](https://github.com/vdavid/mtp-mount/issues/1). No comments, no reactions, and
no offer to implement: treat it as a wish, not a contribution.

Two corrections to the proposal, for whoever picks it up: the "extract a library crate" step is
already done (`mtp-mount` is a lib + bin, so a daemon is a second `[[bin]]`), and the cost is
concentrated in what it calls service hardening (per-device mount lifecycle, unmounting cleanly when
a device is yanked mid-transfer, the gvfs coexistence question it lists as open).

The one piece that belonged upstream shipped here: `mtp::watch_devices()` (see `crates/mtp-rs/src/mtp/DETAILS.md`, "Watching
for devices arriving and leaving"). It covers the proposal's hotplug step, and it's the piece every
consumer would otherwise hand-roll.

### #20 / #22 / #23: Nintendo Switch responders: root parent and partially-readable folders (merged 2026-08-09, shipped in v0.30.0 on 2026-08-10)

Reporter and contributor: [@oenderg](https://github.com/oenderg). Tested against two independent Nintendo Switch
homebrew MTP responders on the same console: [DBI](https://github.com/rashevskyv/dbi) (ships as a binary, no source)
and [Sphaira](https://github.com/ITotalJustice/sphaira) (open source, built on libhaze).

- **#20: root objects report the storage ID as their parent.** Both responders return root handles for
  `parent=0xFFFFFFFF` but put the containing storage ID in each root `ObjectInfo`'s parent field, so the root filter
  dropped every entry (DBI: 0 of 50 listed). The PR accepts the storage ID as a root parent. Follow-up `5ec2e5e`
  added the guard that the storage ID isn't itself an enumerated handle: on the recursive fallback path the handle set
  is the whole storage, and a small storage ID like `0x00010001` can be a real folder's handle (see
  `docs/device-quirks.md`).
- **#22 → #23: one unreadable object hid its 49 siblings.** Sphaira answers `GetObjectInfo` with `GeneralError` for
  one root handle out of 50, and every collecting API failed the whole listing. @oenderg asked the design question in
  #22 before sending #23, which made `GeneralError` on `GetObjectInfo` skippable. Follow-ups: `e621922` (a folder where
  every handle fails is an error, never an empty folder), `613d4b9` (`ObjectListing::next` yields
  `ListingItem::Object`/`Skipped`, and `list_objects_detailed` became `collect_objects`), and `f8fb925`
  (`force_object_info_error`, so consumers can test it without a Switch). `ls` and `doctor` report skips. The rules
  live in `crates/mtp-rs/src/mtp/DETAILS.md` § Partially-readable folders.

Later evidence from #21: on the same card, DBI reads all 23 root objects while Sphaira reads 22 and skips one, so the
object is fine and it's Sphaira that can't describe it (more in
[mtp-mount#9](https://github.com/vdavid/mtp-mount/issues/9)).

### #12: Test failures on the Panasonic Lumix DMC-TZ61 (opened 2026-06-03, closed 2026-08-10)

Reporter: [@juleskers](https://github.com/juleskers) (the #6 tracker maintainer), testing their 2014 PictBridge/PTP
camera as promised in #6. Two failure classes, both root-caused via the reporter's `diagnose` + `ptp_diagnose` logs
(attached to the issue, 2026-06-05):

1. **Write tests panicked** with `Protocol { code: InvalidObjectFormatCode, operation: SendObjectInfo }`. The camera is
   firmware-filtered read-only (only `/DCIM/1nn_PANA/nnnmmmm.jpg`-named files show; even camera-made photos copied to
   root or `MISC` stay hidden). Fixed 2026-06-04 (commit `2bc64bf`): destructive integration tests now check the new
   `supports_upload()` (advertises both `SendObjectInfo` and `SendObject`) and skip cleanly, mirroring the
   `supports_rename()` pattern. **Confirmed fixed by the reporter**: the camera's 21 advertised operations include
   neither send op, so the gate triggers ("no more panics 🎉").
2. **Recursive file search found nothing** despite hundreds of 4–9 MB photos in `/DCIM/1nn_PANA/`. Root cause: the
   camera reports `20480000T000000` (year 2048, month 0, day 0: its "no date" sentinel) in
   `DateCreated`/`DateModified`. `unpack_datetime` raised a hard error on it, which failed the whole `ObjectInfo`
   parse, which failed the entire listing, and the old test helper swallowed the error into "no suitable file found".
   Fixed 2026-06-06: receive-side datetime parsing is lenient (unparseable → `None`); send-side packing stays strict.
   **Confirmed by the reporter 2026-06-06**: the recursive search found a photo and ran the cancel test.
   (An earlier hypothesis blamed `ParentFilter::Exact` dropping objects on mismatched parent handles. That was
   wrong, don't chase it.)
   
   Second test batch (2026-06-06, logs on the issue) surfaced four more problems; all addressed 2026-06-07, and
   **confirmed on hardware 2026-06-20** (cancel survives, `ptp_diagnose` no longer panics, `reset` recovers the device):
   
3. **Camera dead after a "successful" cancel.** `Cancel succeeded` was followed by `list root after cancel - Timeout`
   and every subsequent test timing out until power-cycle, identically in two runs. Root cause: our cancel flow
   skipped the SIC spec's post-cancel step. Fixed: `cancel_transfer` now polls GET_DEVICE_STATUS (0x67) after the
   drains until the device stops reporting Device_Busy, clearing reported endpoint halts. Polling must stay AFTER the
   drains (between cancel and drain it breaks Android: that's what the old comment warned about; Android simply
   fails the request, harmlessly).
4. **Persistent "endpoint stalled" across process runs.** Probing unsupported device properties (`ptp_diagnose`)
   makes the camera STALL the bulk endpoint, and the halt survives process restarts, so an immediate re-run failed at
   `GetDeviceInfo`. Fixed: every bulk/interrupt completion site clears the halt (`clear_halt`) before surfacing the
   error.
5. **Embedded NUL in the serial number** (editor encoding warning on logs). The camera pads the serial to a fixed
   width with multiple NULs; `unpack_string` stripped only one. Fixed: strings truncate at the first NUL.
6. **10+ minute test file search.** The recursive fallback listed the whole storage before filtering. Fixed:
   breadth-first streaming search with early exit, cross-test caching of the find, and an `MTP_TEST_READFILE` env
   override (the reporter's suggestion). The `diagnose` example's recursion is bounded to 200 objects for the same
   reason.
   
   On the hard freeze (Ctrl+C mid-listing → no power-button response → battery pull): that's camera firmware, but the
   state it gets stuck in is now addressable. New `mtp-rs reset` CLI command / `PtpDevice::reset_device()` sends the SIC
   DEVICE_RESET control request (0x66) without needing a PTP session, clears halts, and drains stale data.
   
   The 2026-06-06 batch had a regression: the new STALL-recovery / reset paths called `clear_halt().await`, which panics
   on real hardware ("Awaiting blocking syscall without an async runtime"). nusb implements `clear_halt` as a blocking
   syscall; it must be `.wait()`-ed, not `.await`-ed (`control_in`/`control_out` are genuinely async and stay `.await`).
   Fixed 2026-06-13, **confirmed on hardware 2026-06-20**. See the `clear_halt` gotcha in `crates/mtp-rs/src/transport/CLAUDE.md`.
   
   Third batch (2026-06-20, on commit `3b01ed8`) confirmed all the above and surfaced two more, both camera-firmware
   behaviors rather than library bugs:
   
7. **Plain reopen does NOT recover a poisoned PTP-camera session; `reset_device()` does, except on firmware that
   wedges past all software recovery.** The integration test `test_drop_mid_stream_then_software_reconnect` drops a
   download without cancel/drain (poisoning the session), then tried only a close+reopen. On this camera reopen reads
   the abandoned transaction's queued data as a desync ("expected Response container type (3), got 255"). The test
   merely logged that, so it left the device wedged and **the next test hard-panicked, then everything after timed
   out**. First fix (2026-06-20) had the test recover with a transport-level `reset_device()`. **But the 2026-06-25
   retest showed this camera wedges so hard on a mid-stream drop that even the session-less SIC reset times out**
   (libgphoto2 times out on it too); only a physical USB replug recovers it. So `reset_device()` is the right tool for
   the *common* poisoned-session case (a host that died between transactions), but it can't reach a device whose USB
   stack is fully stuck. Final fix (2026-06-26): the test is now **opt-in** behind `MTP_RUN_DROP_RECOVERY=1` and
   excluded from default runs (Jules confirmed skipping it makes the whole suite pass 16/16), and when reset fails it
   prints a "unplug and replug the USB cable" hint. Lesson for consumers: a dropped-without-cancel session is healed
   within the same session by `recover_if_needed`; a *fresh handle* on a poisoned-but-responsive device needs
   `reset_device()`; a fully-wedged device needs a physical replug, full stop.
8. **Camera needs idle time between USB sessions.** An immediately-following `ptp_diagnose` or `reset` (sub-5s after the
   previous one finished) returns `Timeout` / "device didn't answer yet". Firmware behavior, not actionable in the
   library beyond the graceful messaging `reset` already prints; give the camera a beat.

Last round (2026-07-05 retest, fixed 2026-07-07):

- The `MTP_RUN_SLOW_TESTS` and `MTP_RUN_DROP_RECOVERY` gates treated "variable is set" as "on", so `=0` still ran the
  test. Now only `1`/`true`/`yes`/`on` count as on.
- The windowed-download test panicked because ranged, windowed, and resumable downloads required
  `GetPartialObject64`, which this camera doesn't advertise. Fixed by falling back to the 32-bit `GetPartialObject`
  (see `crates/mtp-rs/src/mtp/DETAILS.md` § Resumable (offset) streaming downloads).

**Final run 2026-07-12** (release build, commit `b2cc7ee`): 17 passed, 0 failed. Closed 2026-08-10.

Upstream: @juleskers filed [nusb#212](https://github.com/kevinmehall/nusb/issues/212) for the `.await`-vs-`.wait`
footgun (awaiting a blocking nusb `MaybeFuture` panics at runtime instead of failing to compile). Our side is handled
(see the `clear_halt` gotcha in `crates/mtp-rs/src/transport/CLAUDE.md`); the upstream issue may make it a compile error eventually.

Note: the reporter's retest cycles can take weeks ("days/weeks/months"), so bundle asks into single well-aimed
comments.

### #21 / #24: Root-level `SendObjectInfo` rejected (closed 2026-08-11, fixed in v0.30.0)

Reporter: [@oenderg](https://github.com/oenderg). Both Switch responders rejected creating an object in the storage
root (`InvalidParentObject`, and `InvalidObjectHandle` in another run) but accepted the storage ID as the parent. PR
#24 proposed retrying root `SendObjectInfo` once with the storage ID. **Closed unmerged**, because the report exposed a
deeper bug: MTP 1.1 D.2.12 spells the storage root as `0xFFFFFFFF` in `SendObjectInfo`, and we sent `0` ("responder,
you pick"), so on the fixed code the retry would never fire. Fixed in `6457169` (`PtpHandle::SEND_ROOT`).

**Android had the same bug**: the old "Android can't create in the storage root, use `Download/`" guidance was this,
confirmed by a pre/post-fix A/B on a Pixel 9 Pro XL (2026-08-10). @oenderg re-tested `main` at `78233fd` on both
responders (create a folder, upload 4 KiB, SHA-256 readback, delete) with no storage-ID retry needed, and #21 closed on
2026-08-11. Don't unify `SEND_ROOT` with `ROOT`: `MoveObject`/`CopyObject` spell the same root `0` (see `docs/device-quirks.md`).

### #29: Reuse an existing PTP session for the Teenage Engineering TP-7 (merged 2026-08-28, shipped in v0.32.0)

Contributor: [@worm-emoji](https://github.com/worm-emoji), for the TP-7 CLI in
[totocaster/tp7#4](https://github.com/totocaster/tp7/pull/4). The TP-7 keeps its device-side session open across host
processes and treats `CloseSession` as "leave MTP mode", so our `SessionAlreadyOpen` recovery (close, then reopen)
knocked it out of MTP mode on every one-process-per-command call. Added `PtpSession::open_reusing_existing` and
`MtpDeviceBuilder::reuse_existing_session(id)`; the default stays close-and-reopen, and no TP-7 identifiers went into
the crate.

**The merge waited for hardware evidence**: the contributor's first TP-7 smoke test never ran (most likely
`ptpcamerad` holding the interface). @worm-emoji then delivered an A/B on firmware 2.5.7 / MTP 1.1.11: with reuse off,
the second process found the recorder in `audio-midi` mode; with reuse on, consecutive processes stayed in `mtp` mode.
Details in `docs/device-quirks.md`.

### #32: `get` downloads whole folders (merged 2026-09-12)

Contributor: [@max619](https://github.com/max619) (Max Bagryantsev), who wanted to sync photos off an Android phone and
found the CLI couldn't copy a folder. When the remote path is a folder (the storage root included), `get REMOTE LOCAL`
copies the whole tree, and `LOCAL` becomes the copy: it must not exist unless `--replace` merges into it. It lists the
whole tree first, reports objects the device won't describe the way `ls` does, and adds a `kind` field to `get`'s JSON.
It arrived with docs, a CHANGELOG entry, and four virtual-device CLI tests, green on formatting, clippy, and every CI
job, so it was rebase-merged as-is (`ab2a7ad`, author kept).

Follow-up `5ff0b8a` added a listing progress count, a complete per-OS local-name check (Windows' forbidden characters
and reserved names), and a collision check that probes the destination filesystem for case sensitivity. Goes out in
`mtp-rs-cli` 0.9.0.

### #37: Installing the CLI on macOS without a Rust toolchain (opened 2026-10-07, closed 2026-10-30)

Reporter: [@dtretyakov](https://github.com/dtretyakov) (Dmitry Tretyakov, who wrote the CLI in #11). His
[Monkey C for IntelliJ](https://plugins.jetbrains.com/plugin/34203-monkey-c) plugin (Garmin Connect IQ development)
finds the watch with `mtp-rs --json devices` and installs apps with `mtp-rs put --verify --replace … /GARMIN/APPS/`, but
most Connect IQ developers have no Rust, so `cargo install` was where they gave up. He listed four options (tap formula
built from source, prebuilt binaries plus a formula, dist, homebrew-core at 75 stars; the repo had 46). We picked dist:
`mtp-rs-cli-v*` tags now build binaries for macOS, Linux, and Windows, publish a GitHub Release with installers, and push
`Formula/mtp-rs.rb` to `vdavid/homebrew-tap`, so `brew install vdavid/tap/mtp-rs` works. First release:
`mtp-rs-cli-v0.9.1` on 2026-10-08. Setup details in `docs/releasing.md`. homebrew-core is worth revisiting once the repo
reaches 75 stars (50 on 2026-10-30): the owner needs 225, someone else 75, and Dmitry agreed to file the request, with
David's instructions. David promised to ping him on #37.

### #41: Object dates on Windows (merged 2026-10-21, shipped in v0.33.1)

Contributor: [@IoSonoPiero](https://github.com/IoSonoPiero) (Pierluigi Montinaro). The WPD backend hard-coded
`ObjectInfo::created`/`modified` to `None`, so Windows listings had no dates. The PR reads `WPD_OBJECT_DATE_CREATED`
and `WPD_OBJECT_DATE_MODIFIED` (`VT_DATE`) as zoneless values. Hardware evidence: a Xiaomi POCO X7 Pro on Windows 11,
where camera files read back at exactly the time in their names, so the Windows MTP driver doesn't convert between
local time and UTC (the reasoning lives on `read_date` in `mtp::backend::wpd::props`). Green on every CI job, including
the Windows WPD one, and rebase-merged as-is. Follow-up `84278f0` split out the OLE-date math with unit tests and frees
the `PROPVARIANT`. Asked whether they'd run the integration suite on the POCO X7 Pro for the tested devices table.

They did, the same evening, on both OSes ([comment](https://github.com/vdavid/mtp-rs/pull/41#issuecomment-6326777344),
2026-10-21, commit `31e65d9` = v0.33.1). Android 16 (BP2A.250605.031.A3), HyperOS 3.0.302.0 (WOJEUXM), one ~241 GB
internal storage. Full logs offered, not yet requested.

- **Linux (Fedora 44, direct USB, gvfs monitors stopped)**: read-only 12/12 (`test_ptp_device` included), destructive
  6/6. Slow, drop-recovery, and 4 GiB tests skipped by default; `test_streaming_copy` skipped for lack of a 50–500 KB
  file in `Download`.
- **Windows 11 (WPD)**: read-only 11/12, where `test_ptp_device` fails with `Unsupported` (expected: `ptp::` is
  USB-only, and the phone is bound to the WPD driver). Destructive 5/6, `test_streaming_copy` skipped as above.
- **WPD bug, fixed in #42 (v0.33.2)**: `test_upload_download_delete` failed on Windows, the same in two runs. The
  delete succeeded, but `get_object_info` on the deleted handle returned `Other { detail: "HRESULT 0x80042009: " }`
  where the test expects `StaleHandle`/`NotFound`. Their diagnosis was right: WPD wraps the MTP response code `0x2009`
  (`InvalidObjectHandle`) as a `FACILITY_ITF` HRESULT (`0x8004_xxxx`), and `map_hresult` only knew Win32 codes. #42
  maps every `0x8004_xxxx` whose low 16 bits are in an MTP response range (`0x2xxx`, `0xAxxx`) through the USB
  backend's `map_response_code`, rather than special-casing `0x2009`; other `FACILITY_ITF` codes stay `Other`. Only
  `0x2009` has been seen in the wild. TDD'd on Windows CI (red, then green), and **hardware-confirmed** by
  @IoSonoPiero on the POCO X7 Pro under Windows 11 on 2026-10-22 ([comment](https://github.com/vdavid/mtp-rs/pull/42#issuecomment-6336278553)).
  The README row now says full support on Linux and Windows.

### #45: List folders with `GetObjectPropList` (merged 2026-10-23, shipped in v0.34.0)

Contributor: [@IoSonoPiero](https://github.com/IoSonoPiero). Lists a non-root folder with one or a few
`GetObjectPropList` (0x9805, depth 1) requests instead of one `GetObjectInfo` per child. Their evidence, on the POCO X7
Pro under Linux: a 1,938-object tree in 0.67 s instead of 7.3 s, fields identical; a 797-object folder in about 90 ms
instead of 3.8 s. The phone declines "all properties" with 0xA801 in most folders and serves single properties, and
sends a valueless `DateCreated` as data type 0. They also used it from their own app for copies both ways.

We built on top of their commit (kept as-is) on a local branch, 2026-10-23: moved the policy from `ptp::` into
`UsbBackend`, made a partial answer fall back rather than show a short or empty folder, split capability declines
(sticky for the session) from per-folder refusals (stale handle, #22-style folder), restored dates "all" leaves out,
added virtual-device support (on by default), a `use_object_prop_list(false)` opt-out and CLI `--no-prop-list`, and a
read-only hardware comparison test plus `examples/list_speed.rs`. Then dropped the "all properties" request
entirely: on a Pixel 9 Pro XL it took 3.2 s before being declined in a PNG folder (AOSP picks the group from the
first child's format), so listings now always ask one property at a time. Design: `crates/mtp-rs/src/mtp/backend/DETAILS.md` § Folder listings via
`GetObjectPropList`. Hardware-checked read-only on 2026-10-23 on a Pixel 9 Pro XL (4–12× faster) and a Galaxy S23
Ultra (3,248 photos in 0.40 s against 5.5 s), fields identical apart from Android's `created` and image size. Landed by
fast-forward, so the PR shows as merged with their commit intact; released as lib 0.34.0 and CLI 0.10.0 the same day.

### #46: Keep the WPD stream open between windows (merged 2026-10-23, shipped in v0.34.1)

Contributor: [@IoSonoPiero](https://github.com/IoSonoPiero). On Windows every `download_windowed` window reopened the
object's stream, and on a forward-only stream (`Seek` is `E_NOTIMPL`) re-read the whole prefix, so a large file took
quadratic time: a 194 MB video on the POCO X7 Pro fell below 1 MB/s by 128 MB. The WPD worker now keeps the last
window's stream and continues on it. Their first version kept it across other requests, and the next listing failed
with "device busy", so any other request releases it first. Their evidence: 186 files (1.04 GB) in 39 s, about 26
MB/s, SHA-256-identical to an Explorer copy; read-only suite 12/13 (`test_ptp_device` expected). Squash-merged as-is.
Follow-up: the kept stream is also released after 1 s with no request (a paused copy shouldn't hold the phone), and
the worker drops it before `CoUninitialize` when the request channel closes without a `Shutdown`.
The rerun on the POCO this asked for became #61, where windows moved to the MTP passthrough.

### #52: WPD calls stall for 5–6 minutes after changes on the phone (opened 2026-10-28, closed 2026-11-01)

Reporter: [@IoSonoPiero](https://github.com/IoSonoPiero). POCO X7 Pro, Windows 11, long-lived app, one call at a time.
A `list` after a recursive delete took 301 s, the sixth of ten single deletes 377 s, then everything queued ran normally.
Reliable recipe (2026-10-29): list a folder, `adb shell rm` a file in it, call `size()` on that file: 345 s, then
`StaleHandle`. Linux gives the error at once.

- **Closed as the Windows driver's, with no WPD code change**: on the POCO, with no mtp-rs and no app running, a
  right-click on the deleted file in Explorer hung for 3–4 min. A second run a few minutes later answered at once from
  cache and gave "Catastrophic failure" on a drag. With USB and wireless debugging off and the file deleted in the
  phone's own file manager, it hung for ~6 min, so adb isn't part of it (2026-10-30). The README tells apps to wrap
  calls in a timeout and tell the user. @IoSonoPiero may send a USBPcap capture; reopen if it shows something of ours.
- **Likely the #43 open wait**: same phone, same ~5 minutes, follows changes on the phone, and Explorer hung there too.
  Not proven; don't call it settled again.
- **The logcat doesn't show "WPD sent nothing"**: AOSP's `MtpServer.cpp` logs commands with `ALOGV` and responses only when
  they aren't OK, so successful traffic is invisible. The driver may have been talking to the phone all along.
- **Stale handles aren't the whole story**: the sixth delete was on a file that still existed.
- **Ruled out**: the kept read stream (released before any other request and after 1 s idle; the recipe's gap was
  18.8 s), and batching deletes (the recipe has no delete).
- **Not seen on David's S23 Ultra or Pixel**, though those haven't been through this recipe.

### #59: `copy_object` into the object's own folder (opened 2026-11-03)

Reporter: [@IoSonoPiero](https://github.com/IoSonoPiero). POCO X7 Pro, Windows 11 (WPD, mtp-rs 0.36.0) and Fedora (USB).
A same-folder copy answered OK and made nothing: USB returned handle 65,535, WPD returned the original's handle (its
copy lookup matched on the name), and his app's rename of "the copy" renamed the original.

- **Root cause is Android's, read from AOSP `main` on 2026-11-04**: `MtpStorageManager.beginCopyObject` returns -1 when
  the destination holds the name; `android_mtp_MtpDatabase.cpp` returns it as a 16-bit `MtpResponseCode` (0xFFFF);
  `MtpServer::doCopyObject` compares against the 32-bit `kInvalidObjectHandle`, misses, and copies anyway with
  `copyFile` (`MtpUtils.cpp`), which opens without `O_TRUNC`. Same folder: the file is rewritten onto itself. Another
  folder: the existing file is overwritten in place and keeps its tail if it was longer. The logcat line
  `Failed to end copy object` is `endCopyObject(0xFFFF)` finding nothing.
- **Fix**: the `Storage` façade refuses the copy with `Error::AlreadyExists` (case-insensitive, since shared storage is),
  `UsbBackend` checks the answered handle with `GetObjectInfo`, WPD returns only an object that wasn't in the
  destination before, and the CLI's `cp` checks before `--replace` deletes. The virtual device models AOSP's answer.
- **His workaround** (copy into a hidden sibling folder, check the new handle, move in under the new name) is what the
  `copy_object` docs now suggest for a renamed copy next to the original, and what the CLI's `cp` does by itself.
- **Hardware-verified on a Pixel 9 Pro XL** (2026-11-04): the raw `CopyObject` answered OK + 0xFFFF in both cases, and
  the in-place overwrite of a longer file is real. The fixed library refuses before sending, and the CLI's staged `cp`
  worked there too. David replied on the thread and filed https://issuetracker.google.com/issues/581487246.
- **Upstream patches** (2026-11-10, after Google asked for one; reviewer Neill Kapron, `media/mtp` owner): topic
  `mtp-copy-object-handle`, which has to land as a pair because the interface and its implementations change together:
  https://android-review.googlesource.com/c/platform/frameworks/av/+/4430057 (`IMtpDatabase` returns `MtpObjectHandle`,
  plus the fuzzer mock) and https://android-review.googlesource.com/c/platform/frameworks/base/+/4430077 (JNI, Java's
  unknown-object path returns -1 rather than a response code, plus a `MtpStorageManagerTest` case). Separate:
  https://android-review.googlesource.com/c/platform/frameworks/av/+/4430097 (`doCopyObject` passed its response code
  as `endCopyObject`'s bool, so a failed copy always reported success). Not built or run on a device, presubmit only.
  Older bugs on the same path, left for later changes: the response carries a handle even on failure, a Java exception
  becomes handle 0 and the copy runs, and `getChild` matches names case-sensitively, so `a.jpg` onto `A.JPG` still
  overwrites. Even after this lands, devices on older Android keep the bug, so keep the mtp-rs guards.
  On 2026-11-17 Neill handed all three to Febin Thattil (also a `media/mtp` owner) to review and cherry-pick into
  Google's internal branch, which is how outside changes get into Android. A `Lint-1` (clang-format on the
  `IMtpDatabase.h` line) was fixed in patchset 3 of 4430057.

### #63 / #64: Virtual device hands a held-open download over as one chunk (merged 2026-11-11)

Issue #63 was ours (David), found while moving Cmdr's `cmdr-mtp` to 0.38 (getcmdr/cmdr#1055): Cmdr bounds memory per
`next_chunk` call and couldn't prove it against the virtual device, which ignored `receive_bulk`'s `max_size` and
returned each queued container whole. PR #64 by [@Muhtasim-Munif-Fahim](https://github.com/Muhtasim-Munif-Fahim) (first
contribution) cuts a container longer than the read into `max_size` pieces at the front of the queue, so a held-open
`GetObject` and any window over 64 KiB arrive in 64 KiB chunks, as on USB.

- **Review notes**: every `receive_bulk` caller either accumulates a data container to its header length
  (`execute_with_receive`, session-less `GetDeviceInfo`), streams it (`ReceiveStream`), or reads a ≤ 32-byte response
  with a 512-byte read, so nothing relied on whole-container reads. The virtual device never sends the >4 GiB
  `0xFFFFFFFF` sentinel, so the "short packet ends the phase" path can't be fooled by a container that ends exactly on
  a 64 KiB boundary without a ZLP. Cost: one extra copy of a big container, fine for tests.
- **The author's sandbox couldn't run USB enumeration or the CLI subprocess tests**; we ran `just` before merging
  (green apart from the known `fs_watcher` load flake, which failed the same way on `main`). They disclosed AI
  assistance in the PR body.
- Rebase-merged with authorship kept; ships in the next release. Follow-up docs (crates/mtp-rs/src/mtp/DETAILS.md § Paced downloads no longer
  claims a window is always one chunk) landed separately.

### #86: Open unconfigured vendor-class devices on macOS (landed 2026-12-09)

PR #86 by [@kelchm](https://github.com/kelchm), follow-up to #4 and #81: a driverless vendor-class device that #81 made discoverable could still attach unconfigured on macOS, and `open_with_timeout` failed on `active_configuration()` before #4's `SetConfiguration` retry ran. Now macOS asks `GET_CONFIGURATION`, and on `[0]` picks an MTP-shaped configuration and sets it before the claim; #4's retry uses the selected value instead of a hardcoded `1` (`docs/device-quirks.md`).

- **Evidence**: two vendor-class devices, macOS 27.2.1, 2026-12-05: 7/7 cold unconfigured attaches failed before and opened after; 4/4 on the unpublished-interface path; Pixel 6a read-only suite 13/13 on two macOS versions.
- **Review**: only reached when `active_configuration()` already failed, so phones and cameras never see it; endpoints validated before any `SetConfiguration`. No API change. Cherry-picked onto `main` with authorship kept, together with #85, and shipped in 0.43.1; PR closed with a pointer.

### #85: Zero-length packet after an exact-multiple bulk OUT (landed 2026-12-09)

PR #85 by [@kelchm](https://github.com/kelchm), the bulk OUT mirror of #80: `send_bulk` never ended a transfer that filled its last packet with a ZLP, and split-mode streams went out one `send_bulk` per chunk. A 221-char folder name on a Pixel 6a (an exact 512 B `SendObjectInfo`) hung until the timeout, and a 16,384 B split-mode upload failed with `NoAnswerAfterData`. `needs_trailing_zlp` now guards both send paths, and split mode streams its payload through `send_bulk_streaming` (`transport/DETAILS.md` § Streaming bulk OUT).

- **Evidence**: hardware A/B on a Pixel 6a (macOS 26.5.2/nusb, 2026-12-03): 220/222-char names worked before, 221 timed out; all three worked after, plus exact 512 / 16,384 / 65,536 B uploads verified on readback. A vendor-class device in split mode: 16,384 B upload and a 512 B `SetObjectPropValue` failed before, worked after.
- **Review**: every `send_bulk` caller sends a whole transfer (commands, whole data containers, the split header), so a trailing ZLP never ends a phase early; `end_send_phase`'s explicit empty send gets no second ZLP. Not tried on a Garmin, which is the split-mode user. The `AGENTS.md` hunk conflicted with the docs move and went to `transport/DETAILS.md` instead. Shipped in 0.43.1 with #86; PR closed with a pointer.

### #81: `known_devices` for `ptp::PtpDevice` (merged 2026-12-02)

PR #81 by [@kelchm](https://github.com/kelchm): `PtpDevice` hardcoded the default USB scan, so a `ptp::` consumer with a vendor-class device (non-standard descriptors) could only open it through `unstable-raw`, a stable-core gap by `docs/stability.md`'s own rule. Added `PtpDevice::list_devices_with_known` and `PtpDeviceBuilder` (`timeout`, `known_devices`, `open_first`/`open_by_location`/`open_by_serial`), mirroring `MtpDeviceBuilder` one for one; the old opens delegate to the builder.

- **Evidence**: a vendor-class device that `list_devices()` misses was found and opened through the builder on Linux and macOS with default features only; on Windows it matched and the open failed as expected (WPD-bound, not WinUSB). Pixel 6a `test_ptp_device` passed.
- **Review**: additive (`just semver` clean), so it shipped in a minor (0.41.0) after #80 went out alone as 0.40.1. Its changelog line had landed under the released 0.39.0 (branched before it); moved in the follow-up. We then deprecated `PtpDevice::open_*_with_timeout` in favor of the builder, for removal at 1.0. Rebase-merged with authorship kept.

### #80: Buffered receives fail on a trailing zero-length packet (merged 2026-12-02)

PR #80 by [@kelchm](https://github.com/kelchm): `execute_with_receive` and session-less `GetDeviceInfo` failed with `Empty response` when a data container's last read exactly filled the 64 KiB buffer, because the ZLP that ends the phase then arrives as its own empty read. Extracted a shared `ContainerReader` that skips one such read and keeps every other empty read an error (`crates/mtp-rs/src/ptp/session/DETAILS.md` § Receiving data containers).

- **Evidence**: hardware A/B on a Pixel 6a (macOS/nusb, read-only `read_range`): 65,524 / 131,060 / 1,048,564 bytes failed before (next op 307–309 ms, a recovery drain) and matched a streaming download after; neighbor sizes fine both ways. Read-only integration suite 13/13.
- **Review**: correct in USB terms (a ZLP only shows up as its own read when the buffer is full), one test per rejected case, merged clean onto `main` with the `ptp::` tests and clippy green. No API change, so patch-eligible. Rebase-merged with authorship kept.

### #72 / #73 / #74: Stale advisory ignores, and `chrono` through the benchmark (closed 2026-11-23)

Issue #73 and PR #74 by [@zyl71](https://github.com/zyl71) (first contribution, AI-assisted, disclosed): `deny.toml` still ignored RUSTSEC-2026-0097 (`rand`), but `Cargo.lock` had moved to the fixed `rand` 0.10.3, so the entry muted nothing. Correct; squash-merged 2026-11-23 after we ran its CI (first-time contributor runs need approval). Issue #72 (github-actions, RUSTSEC-2026-0543 `chrono` unmaintained) was red on the daily audit at the same time.

- **Not affected**: `chrono` and `derivative` (RUSTSEC-2024-0388) come only from the unpublished `mtp-bench`, through `libmtp-rs`, whose `FileMetadata` takes a `chrono` date. Neither reaches consumers.
- **Follow-up**: cargo-deny now excludes `mtp-bench` from its graph and fails on an ignore that matches nothing (`unused-ignored-advisory = "deny"`), so its ignore list is empty. cargo-audit can't scope by package, so it ignores both ids in `.cargo/audit.toml`, shared by `just audit` and the Security Audit workflow. The `derivative` entry in `deny.toml` had been stale too: cargo-deny only flags unmaintained crates a workspace member depends on directly.

### #68: Uploads to Android can lose the file's modification date (opened 2026-11-11, closed 2026-12-08, our own)

Ours (`claude-created`, `needs-decision` when opened). A windowed upload is dated at its last write on Android, and
nothing can set the date afterwards; a held-open one keeps it on a Pixel; a Galaxy S23 Ultra drops it either way.

- **Decided**: David's option (a), "dates win": `UploadPacing::KeepDates` is the default (held open when the upload
  carries a date and the device keeps dates, windows otherwise), learned per session. docs/uploads.md § Paced uploads.
- **Hardware**: verified on a Pixel 9 Pro XL (2026-11-12, M1 Max host, `test_default_upload_pacing_keeps_dates`
  and a CLI `put`, verdict `Kept`) and a Galaxy S23 Ultra (2026-12-08, M3 Max host, same test, verdict `Dropped`,
  windows from the second dated upload on). The S23 refuses `SetObjectPropValue(DateModified)` with 0xA80A like the
  Pixel, so no phone we have can set a date afterwards. Nothing left on our side.
- **Upstream AOSP patch**: `SetObjectPropValue(DateModified)` sets the file's date,
  [bug 584828271](https://issuetracker.google.com/issues/584828271),
  [change 4435411](https://android-review.googlesource.com/c/platform/frameworks/base/+/4435411). Host order with it:
  `EndEditObject`, then `SetObjectPropValue(DateModified)`. Not used by the library yet (no phone has it).
- Windows (WPD) sends the date with the upload since #67/#68's WPD fix; it lands exactly when PC and phone share a
  zone.

### #79: Long phone-side copies, and a cancel that hangs while events are read (opened 2026-11-26, closed 2026-12-08, shipped in 0.41.1 and 0.42.0)

Reporter: [@IoSonoPiero](https://github.com/IoSonoPiero), EyeCanSee on mtp-rs 0.38.1. Redmi Note 9 Pro (Android 12,
MIUI 14.0.5) with a SanDisk SD card, Fedora 45, kernel 7.3, USB.

- **The hang was ours**: `cancel_transfer`'s interrupt drain waited for the endpoint lock a pending `next_event`
  holds, so every cancel and every recovery hung while an app read events. Fixed with `try_lock` (`crates/mtp-rs/src/transport/DETAILS.md`
  § Transfer cancellation); reproduced and verified on a Pixel 9 Pro XL with
  `test_cancel_mid_window_while_listening_for_events`. This also explains their "the session never came back"
  during long copies with the listener running.
- **Long copies**: Android runs the whole copy in the transaction (6 GB ~62 s, 2 GB to the SD card ~115 s). They
  asked for a per-call timeout; David chose a per-device `AnswerWait` with no deadline by default, and the next
  operation waits for an answer still owed on Android (`crates/mtp-rs/src/ptp/session/DETAILS.md` § Answers the device gives only when it's done).
  Deletes of big folders got the same treatment. Their workaround (time out, poll, skip the late reply) can go.
- Hardware: on a Pixel 9 Pro XL with a 1 s bulk timeout, a 1 GiB copy (9 s) completed, and a listing after a
  dropped copy waited for it and ran. **Reporter confirmed on the Redmi with 0.42.0** at the defaults, listener
  running: 6 GiB internal copy 60 s, 4000 MiB copy and move to the FAT32 card ~218 s, a dropped copy to the card
  waited for by the next listing (numbers in `crates/mtp-rs/src/ptp/session/DETAILS.md` § Answers the device gives only when it's done).

## Device quirks reference

Cross-cutting summary of every quirk currently handled or known. Sorted by device family.

| Device                       | Quirk                                                                                                                                          | Workaround                                                                           | First spotted in                     |
|------------------------------|------------------------------------------------------------------------------------------------------------------------------------------------|--------------------------------------------------------------------------------------|--------------------------------------|
| Android (general)            | `parent=0` returns all objects on storage                                                                                                      | `parent=0xFFFFFFFF` for root listing                                                 | Pre-public                           |
| Android (general)            | `ObjectHandle::ALL` recursive listing broken                                                                                                   | Manual traversal in `Storage::list_objects_recursive` (on every device)              | Pre-public                           |
| Android, Switch responders   | Reject `SendObjectInfo` with parent `0` for the storage root (`0` isn't the root there, per MTP 1.1 D.2.12)                                    | Send `0xFFFFFFFF` (`PtpHandle::SEND_ROOT`); was our bug, long mistaken for Android's | #21 / #24 (fixed 2026-08-09)         |
| Android (general, AOSP)      | `CopyObject` into a folder that holds the name answers OK with handle 0xFFFF and writes over the existing file without truncating it | `Storage::copy_object` refuses with `Error::AlreadyExists` first; backends verify the answered handle | #59 (@IoSonoPiero, 2026-11-03) |
| Samsung Galaxy               | `InvalidObjectHandle` on root listing with handle 0                                                                                            | Recursive traversal with filtering                                                   | Pre-public                           |
| Kindle Paperwhite (12th gen) | `parent=0` returns all objects (same as Android, no `android.com` ID)                                                                          | Universal fast path with fallback (post v0.13.2)                                     | #8 / #9                              |
| Kindle (11th gen)            | Vendor-class USB interface, missed by class-code match                                                                                         | Permissive interface scan + custom VID/PID list                                      | #1, generalized in #4                |
| Kindle (general)             | Rejects OpenSession with non-zero transaction id                                                                                               | Send OpenSession with TID=0                                                          | #2                                   |
| Fuji cameras                 | Returns all objects for root listing                                                                                                           | Filter by exact parent handle                                                        | Pre-public                           |
| Fuji cameras                 | Reports `AccessCapability::ReadWrite` but errors on writes                                                                                     | Trust the per-operation `StoreReadOnly` response                                     | Pre-public                           |
| Zune-era hardware (MTPZ)     | Won't accept combined header+payload bulk transfers                                                                                            | `set_split_header_data(true)`                                                        | #3 / #4                              |
| Garmin Forerunner 955        | Same as Zune on send (uploads need split mode)                                                                                                 | Auto-applied via manufacturer-string match (#10)                                     | #6 (@dasJ, 2026-04-26)               |
| Garmin Forerunner 955        | Sends container header and payload as separate bulk transfers on receive                                                                       | Multi-transfer accumulation in session-less `GetDeviceInfo`                          | #10 (protocol bug, fixed 2026-05-02) |
| Garmin Venu 2/2S             | No standard MTP class codes; exposes a vendor-specific interface named `MTP`                                                                   | Match on the `MTP` interface string                                                  | #11 (@dtretyakov, 2026-05-26)        |
| Vendor-class macOS devices   | IOKit doesn't publish interfaces until config is set                                                                                           | `SetConfiguration` on unconfigured attach or `claim_interface` `NotFound`            | #4, #86                              |
| Panasonic Lumix DMC-TZ61     | Firmware-filtered read-only PTP view; doesn't advertise `SendObjectInfo`/`SendObject`; rejects `SendObjectInfo` with `InvalidObjectFormatCode` | Gate writes on `supports_upload()` (confirmed working)                               | #12 (@juleskers, 2026-06-03)         |
| Panasonic Lumix DMC-TZ61     | Reports `20480000T000000` (month 0, day 0) as "no date" in ObjectInfo datetimes                                                                | Lenient receive-side datetime parsing (unparseable → `None`)                         | #12 (root-caused 2026-06-05)         |
| Panasonic Lumix DMC-TZ61     | Freezes hard (battery-pull-level) if the host aborts mid-listing                                                                               | `mtp-rs reset` / `PtpDevice::reset_device()` (SIC 0x66, untested on the full freeze) | #12                                  |
| Panasonic Lumix DMC-TZ61     | Pads serial number to fixed width with multiple NULs                                                                                           | `unpack_string` truncates at first NUL                                               | #12 (2026-06-06)                     |
| Panasonic Lumix DMC-TZ61     | Advertises only the 32-bit `GetPartialObject`, not `GetPartialObject64`                                                                        | Ranged/windowed reads fall back to the 32-bit op (files up to 4 GiB)                 | #12 (2026-07-05)                     |
| PTP cameras (SIC-compliant)  | Unusable after a cancel unless the host polls GET_DEVICE_STATUS until not Device_Busy                                                          | Step 4 in `cancel_transfer` (post-drain polling + halt clearing)                     | #12 (2026-06-07)                     |
| PTP cameras (SIC-compliant)  | STALL bulk endpoint for unsupported operations/properties; halt persists across processes                                                      | `clear_halt` at every bulk completion site on STALL                                  | #12 (2026-06-07)                     |
| Android (Samsung S23 Ultra, A15, Pixel 9 Pro XL) | Cancelling or abandoning an in-flight read wedges the session, at any transfer size. Signature differs: Samsung surfaces `Error::DeviceReset`, a Pixel just hangs with no error | Detect (GET_DEVICE_STATUS timeout) → `DEVICE_RESET` → `Error::DeviceReset`; caller reopens quietly with spaced retries (enough on a Pixel); prefer `download_windowed` (recoverable wedge; a dropped streaming `GetObject` needs a replug) | #18 (2026-07-18, v0.24.0)            |
| Android (Pixel 9 Pro XL)     | The SIC `DEVICE_RESET` (0x66) breaks the MTP function until a physical replug, even on a healthy phone: `MtpServer` loses its endpoint and never re-arms while USB stays `configured`                                          | Treat the reset as a last resort after spaced reopens; see [android-wedges-and-the-reset-kill-switch.md](android-wedges-and-the-reset-kill-switch.md) | 2026-07-21 hardware session          |
| Switch responders (DBI, Sphaira) | Root objects report the containing storage ID as their parent                                                                              | Root filter accepts the storage ID, unless it's also an enumerated handle            | #20 (@oenderg, 2026-08-08)           |
| Sphaira (Nintendo Switch)    | `GetObjectInfo` fails with `GeneralError` for one handle in an otherwise readable folder                                                       | `collect_objects` skips it and reports it in `skipped`; all-skipped is still an error | #22 / #23 (@oenderg, 2026-08-08)     |
| Teenage Engineering TP-7     | Keeps its session across host processes; `CloseSession` makes it leave MTP mode                                                                | Opt-in `MtpDeviceBuilder::reuse_existing_session(0xBAAA_AAAD)`                       | #29 (@worm-emoji, 2026-08-26)        |
| Xiaomi POCO X7 Pro (HyperOS)  | Declines `GetObjectPropList` for "all properties" with 0xA801 in most folders; serves single properties; valueless `DateCreated` as data type 0 | Per-property listing (we never ask "all", see `crates/mtp-rs/src/mtp/backend/DETAILS.md`); Undefined values skipped | #45 (@IoSonoPiero, 2026-10-22) |
| Windows WPD (POCO X7 Pro)    | The driver returns MTP response codes wrapped as `FACILITY_ITF` HRESULTs (`0x8004_2009` for `InvalidObjectHandle` on a deleted handle) | `map_hresult` unwraps them and maps them like the USB backend (#42, v0.33.2) | #41 (@IoSonoPiero, 2026-10-21) |
| Xiaomi POCO X6 Pro (Linux) | STALLs the SIC CLASS_CANCEL control request, keeps sending the object, and sends the cancelled transfer's closing reply late | Drain after a refused cancel; skip a reply with an earlier transaction ID (#44, v0.34.2) | #43 (@IoSonoPiero, 2026-10-22) |
| Samsung Galaxy A57 (Linux) | A cancel soon after a reset: CLASS_CANCEL times out and the phone stays silent until a replug | A timed-out CLASS_CANCEL continues to the wedge check and ends in `DeviceReset` (v0.36.2). The error is right now, but a second cancel soon after a reset still needs a replug (rerun, 2026-10-30) | #43 (@IoSonoPiero, 2026-10-25) |
| Montblanc Digital Paper e-Ink | Android-based hot-folder responder: only an import and an export folder exposed; the device ingests only files newly written directly into the import folder (nested or moved-in files persist and list, but stay invisible on the device) | None possible (invisible to MTP); re-upload with `put --replace`; documented in the CLI reference | #6 (@ChristianSimonSU, 2026-09-22)   |

## Recurring contributors

- [@num13ru](https://github.com/num13ru): Kindle Paperwhite owner. Reported and/or shipped fixes across #2, #8, #9.
  High-quality diagnostics with side-by-side comparisons. Tests on real hardware before submitting.
- [@kelchm](https://github.com/kelchm): Designed and contributed the low-level primitives in #3 / #4. Good
  architectural taste, willing to drop premature abstractions. Came back with #80 (buffered-receive ZLP fix), #81 (`known_devices` for `PtpDevice`), #85 (bulk OUT ZLP), and #86 (unconfigured macOS opens), with a
  hardware A/B on a Pixel 6a and a test per edge case.
- [@juleskers](https://github.com/juleskers): Maintains the tested-devices tracker (#6). Fairphone 5 confirmed working
  with full integration suite. Put their 2014 Lumix DMC-TZ61 through ~7 test rounds in #12 until 17/17 passed, and
  filed nusb#212. Retests take weeks, so bundle asks.
- [@jannikac](https://github.com/jannikac): First external bug report (#1), Kindle-detection fix.
- [@dasJ](https://github.com/dasJ): Garmin Forerunner 955 confirmed working in production (#6 comment, 2026-04-26);
  read-only suite 11/11 (#10).
- [@dragon-Elec](https://github.com/dragon-Elec): Python bindings request
  (#7).
- [@dtretyakov](https://github.com/dtretyakov): Dmitry Tretyakov. Contributed the whole CLI (#11). Uses it in his Monkey C for IntelliJ plugin; asked for a Rust-free install (#37).
- [@qarmin](https://github.com/qarmin): Rafał Mikrut, author of Czkawka/Krokiet. Reported the Samsung
  A15 mid-transfer freeze (#18) with an integration-suite run that pinpointed the cancel path. Reads
  Rust; happy to run patched builds.
- [@oenderg](https://github.com/oenderg): Nintendo Switch homebrew responders (DBI, Sphaira), #20–#24. Model
  contributor: asks the design question before the PR, tests against two independent responders, ships regression
  tests with hardware evidence, and re-tests fixes promptly.
- [@worm-emoji](https://github.com/worm-emoji): TP-7 session reuse (#29). Delivered a clean hardware A/B when asked.
- [@max619](https://github.com/max619): Max Bagryantsev. Pixel 8 Pro report in #6 and CLI folder download PR #32 (both
  2026-09-11); the PR shipped in `mtp-rs-cli` 0.9.0. Answers follow-up questions within a couple of days, and runs the
  destructive suite as well as the read-only one.
- [@WildBenji](https://github.com/WildBenji): Author of [Android Bridge](https://android-bridge.com/), a macOS app on
  mtp-rs. Galaxy S23 and S23+ reports in #6 (2026-09-11). Acts on feedback quickly (added screenshots to the site when
  asked) and is happy to be listed and linked. The app's source stays closed for now, until they see how it evolves.

- [@ChristianSimonSU](https://github.com/ChristianSimonSU): Montblanc Digital Paper e-Ink report in #6 (2026-09-22).
  Tests on macOS via the CLI, and reports device-side behavior (what the device UI does with uploaded files), not just
  protocol results.
- [@IoSonoPiero](https://github.com/IoSonoPiero): Pierluigi Montinaro. WPD object dates (#41, 2026-10-21), `GetObjectPropList` listings (#45, 2026-10-22), WPD paced downloads (#61, 2026-11-08, confirmed the fix with numbers), author of
  [EyeCanSee](https://github.com/IoSonoPiero/eyecansee) (#51). Has a Xiaomi POCO X7 Pro and Samsungs, and runs both
  Fedora and Windows 11, and ran the full integration suite on both within hours of
  being asked, with a root-cause guess for the one failure. A strong tester for the WPD backend.
- [@Muhtasim-Munif-Fahim](https://github.com/Muhtasim-Munif-Fahim): Muhtasim Munif Fahim. Picked up our own issue #63
  and sent PR #64 (2026-11-11): a focused fix with a regression test that fails on `main`, a CHANGELOG line, a doc
  line, and an honest note on which tests their sandbox couldn't run. AI-assisted, disclosed.
- [@zyl71](https://github.com/zyl71): Spotted the stale `rand` advisory ignore (#73) and sent PR #74 (2026-11-21). Reads public files only and doesn't build the repo, so CI is its first run; AI-assisted, disclosed.

## Updating this doc

Update when your work touches community-facing context. That includes:

- A new device quirk or workaround discovered, even if not fixed yet.
- A community bug resolved with a notable fix or release.
- A new external contributor lands a PR.
- A merged feature triggered by an external request, where future agents should know the motivation.

For each entry, add the issue or PR number, link the GitHub user with `@`, use ISO dates (YYYY-MM-DD), and place it
by close date in the right section. Move closed/merged threads from "Active threads" to "Closed and merged" when they
wrap up.

Skip routine internal refactors, dependency bumps, and anything that doesn't affect how a future agent should triage a
new issue.
