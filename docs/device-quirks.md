# Device quirks

What real devices do that the spec doesn't say, and which guard in the code answers each. Read this before changing a fallback, a listing path, or anything that "simplifies" a device-specific branch, and before triaging a device report.

- **Android**: `ObjectHandle::ALL` recursive listing broken. Listings don't detect Android; every root listing takes
  the path below. The one Android check is for cancels, `DeviceInfo::runs_android_mtp_server` (`crates/mtp-rs/src/transport/DETAILS.md`
  § Transfer cancellation), and it can't rely on `android.com` in the vendor extension: Samsung leaves it out.
- **Android/Kindle root listings** ask `parent=0xFFFFFFFF` first (it returns root-level handles, where `parent=0`
  returns every object on the storage) and fall back to `parent=0` only when the device **declines**: `Protocol`, or
  `Io`, which is how a camera's bulk STALL arrives (`is_all_handle_rejection` in `mtp::backend::usb`). Don't widen that
  back to a catch-all. `DeviceReset`, `Timeout`, and `Disconnected` must propagate: the retry hammers a device that
  re-wedges under exactly that treatment (#18), and it reports the *second* error, hiding the `DeviceReset` a consumer
  needs to trigger its reopen.
- **Some responders report the containing storage ID as the parent of root objects**, not `0` or `0xFFFFFFFF` (DBI and
  Sphaira/libhaze on the Nintendo Switch, PR #20). The root filter accepts it, but only after `root_filter` in
  `mtp::backend::usb` checks the storage ID isn't itself one of the enumerated handles. Keep that guard: a storage ID is
  a small number (`0x00010001` is 65,537), and on the recursive fallback path the handle set covers the whole storage,
  so a device with a large library can genuinely own a folder at that handle. Without the guard, `parent == storage_id`
  reads as "at the root" for that folder's children too, and they get listed alongside the real root entries (a tree
  walk then visits their subtree twice; nested listings are unaffected, they use `Exact`).
- **Root writes address the storage root as `0xFFFFFFFF`, not `0`.** `SendObjectInfo`'s parent parameter is the one
  place MTP spells the root that way (MTP 1.1 D.2.12); `0` means "no parent given, responder may choose", so responders
  look it up as a handle and reject it. Android's `MtpServer` only maps `MTP_PARENT_ROOT` (0xFFFFFFFF) to the storage
  path, and libhaze (the Nintendo Switch homebrew responder behind Sphaira, #21) only maps 0xFFFFFFFF to its storage
  object; both answer `0` with `InvalidObjectHandle`. `PtpHandle::SEND_ROOT` carries this, and `upload`/`create_folder`
  use it when the caller passes no parent. **The spec is asymmetric, so don't unify it with `PtpHandle::ROOT`**:
  `MoveObject`/`CopyObject` (D.2.25/D.2.26) spell the same destination `0x00000000`, and
  `move_and_copy_keep_handle_zero_for_the_root_destination` in `mtp::backend::usb` pins that down. The virtual device
  normalizes `SEND_ROOT` to `ROOT` on receive and still accepts `0`, since low-level `ptp::` callers may send either.
  **Hardware-verified by A/B on a Pixel 9 Pro XL** (macOS/nusb, 2026-08-10): the pre-fix binary failed both
  `mkdir /<name>` and a root `put` with `InvalidObjectHandle` (surfacing as "remote path not found"), and the fixed
  binary created a root folder, uploaded a root file, verified it, and deleted both. So the old "Android can't create in
  the storage root" line in these docs was describing this bug, not Android.
- **Android**: Object handles are NOT stable. MediaProvider re-keys object IDs across a media rescan, so a handle a host cached when it last listed a folder can be silently invalidated before a later operation (upload, delete) into that folder: the device then returns `InvalidObjectHandle`/`InvalidParentObject`, not for a missing object but for a stale ID. Hosts should treat those codes on a previously-valid handle as "re-list the parent and re-resolve, then retry once", not as a hard not-found. (A downstream, Cmdr, hit this as a 307 MB upload failing at `SendObjectInfo` and surfacing as "Path not found" on the intact *source* file.) Reproducible against the virtual device with `rekey_virtual_object` (see Testing).
- **Android answers a `CopyObject` into a folder that already holds the name with OK and makes no copy** (#59). Read
  from AOSP `main` on 2026-11-04: `MtpStorageManager.beginCopyObject` refuses with -1, `android_mtp_MtpDatabase.cpp`
  passes it back as a 16-bit `MtpResponseCode` (0xFFFF), and `MtpServer::doCopyObject` compares that against the
  32-bit `kInvalidObjectHandle`, misses, and runs the copy anyway. `copyFile` (`MtpUtils.cpp`) opens the destination
  without `O_TRUNC`, so a same-folder copy rewrites the file onto itself and a copy onto a same-named file elsewhere
  overwrites it in place, keeping its tail if it was longer. A folder merges into the existing one (`GeneralError`).
  The response carries handle 0xFFFF; WPD passes the OK through. `MtpStorageManager` matches names exactly while shared
  storage is case-insensitive, so `a.jpg` onto `A.JPG` gets past the check with a real handle and overwrites too.
  Hence three guards, keep all of them: `Storage::copy_object` refuses a destination holding the name (case
  ignored) with `Error::AlreadyExists`; `UsbBackend::verify_copy` checks the answered handle with `GetObjectInfo`;
  WPD's `copy_object` returns only an object that wasn't in the destination before (it used to match the name and
  return the original, which an app then renamed). The virtual device models AOSP's answer.
  **Hardware-verified on a Pixel 9 Pro XL** (macOS/nusb, 2026-11-04, raw `ptp::` `CopyObject`): a same-folder copy
  answered OK + 0xFFFF and made nothing, and a copy of a 6-byte `a.txt` onto a 25-byte `a.txt` in another folder
  answered the same and left `SHORT\n` followed by the old file's last 19 bytes. So it's stock Android, not only the
  POCO. Reported upstream as https://issuetracker.google.com/issues/581487246, with patches up for review (links in
  `docs/notes/community-threads.md` § #59); old Android keeps the bug either way. The CLI's `cp` makes a renamed copy
  next to the original through a hidden staging folder (copy, rename, move back, remove the folder).
- **Android's edit operations (0x95C2–0x95C5) wedge on a careless host**: a `SendPartialObject` on an object
  not open for editing or past the edit's end is refused before its data is read, an edit stays open in the
  server across sessions, and an edit without the empty `SendObject` first leaves an undeletable ghost.
  Samsung's closed server answered exactly like AOSP (Galaxy S23 Ultra, 2026-11-11). Rules in `docs/uploads.md` § Paced uploads.
- **A Galaxy S23 Ultra's `DeviceInfo` serial isn't its USB serial** (a 32-digit hex string); `open_by_serial`
  matches the USB one.
- **Xiaomi POCO X7 Pro (HyperOS 3)** declines `GetObjectPropList` for "all properties" (`0xFFFFFFFF`) with
  `InvalidObjectPropCode` (0xA801) in most folders but answers each property alone, and sends a property it has no
  value for (`DateCreated`) with data type 0 and no value. We never ask "all"; see `crates/mtp-rs/src/mtp/backend/DETAILS.md` § Folder listings via
  `GetObjectPropList`.
- **Android's `GetObjectPropList` has no creation date**: AOSP's file property set (`FILE_PROPERTIES` in
  `MtpDatabase.java`) leaves out `DateCreated`, and asked alone it comes back Undefined. Its `GetObjectInfo` reports
  `DateCreated` equal to `DateModified`, so fast-path listings there have `created: None` where per-handle listings
  had a copy of the modification time. Deliberate: we don't synthesize it.
- **Fujifilm cameras**: Report `AccessCapability::ReadWrite` but return `StoreReadOnly` on writes. Advertised ops lie.
- **Samsung**: Returns `InvalidObjectHandle` for root listing; needs recursive traversal with filtering
- **Panasonic Lumix DMC-TZ61** (and likely other PTP cameras): Reports `20480000T000000` (month 0, day 0) as "no date" in ObjectInfo datetimes. Receive-side datetime parsing is lenient for this reason: unparseable datetimes become `None` instead of failing the dataset parse. Send-side packing stays strict.
- **Datetimes are usually zoneless, and that's kept honest.** `DateTime::offset` is `None` unless the string ended in `Z` or `±hhmm`; `None` means wall-clock time in the device's zone, never UTC, so `to_unix_seconds()` answers only with an offset and `to_unix_seconds_with_fallback(zone)` makes the consumer pick one. Android writes phone-local time with no zone and, on receive, honors `Z` but reads any `±hhmm` as phone-local (verified against AOSP `frameworks/av` `media/mtp/MtpUtils.cpp` `parseDateTime`/`formatDateTime` on `main`, 2026-10-07). Parsing is exact (real month lengths, leap years, digits only); an unrecognized suffix yields `None` rather than a zoneless value, since it might be an offset we'd be ignoring.
- **Teenage Engineering TP-7**: Keeps its device-side MTP session open across host processes and treats
  `CloseSession` as a request to leave MTP mode. Use
  `MtpDeviceBuilder::reuse_existing_session(0xBAAA_AAAD)` to reuse its stable session without sending
  `CloseSession` when `OpenSession` reports `SessionAlreadyOpen`. Dropping `MtpDevice` leaves the session
  alone; explicitly calling `MtpDevice::close()` still sends `CloseSession` and exits MTP mode.
  **Hardware-verified A/B on TP-7 firmware 2.5.7 / MTP 1.1.11** (macOS/nusb, 2026-08-27): with
  session reuse disabled, the first CLI process succeeded and the second found the recorder back in
  `audio-midi` mode; with reuse enabled, two consecutive CLI processes both succeeded and left it in
  `mtp` mode.
- **macOS reports a pulled cable as two unmapped IOKit codes**: `kIOReturnNotResponding` (`0xe00002ed`) on the
  in-flight transfer and `kIOReturnNotOpen` (`0xe00002cd`) on the next, which nusb 0.2.8 leaves as
  `TransferError::Unknown`. `is_disconnect` in `transport/nusb.rs` folds both into `PtpError::Disconnected`; any site
  that classifies a `TransferError` must ask it rather than match `TransferError::Disconnected` (Pixel 9 Pro XL, macOS
  27.0.1, cable pulled mid-upload, 2026-10-30, #53).
- **Driverless vendor-class devices on macOS (`bDeviceClass = 0xFF`) may attach unconfigured or with no published
  interfaces.** Two shapes, both answered in `NusbTransport::open_with_timeout` (macOS only), and neither is removable:
  - **Unconfigured** (`bConfigurationValue == 0`): `active_configuration()` fails. `macos_configuration_for_open` asks
    `GET_CONFIGURATION`, and only on `[0]` picks the first non-zero configuration whose alt-0 interface has the MTP
    endpoints, validates them, then sends `SetConfiguration` before the claim. Without it, `open_*` failed in 2–3 ms with
    "device is not configured" (two vendor-class devices, macOS 27.2.1, 7/7 cold attaches A/B, 2026-12-05, #86).
  - **Configured, interfaces unpublished**: `claim_interface` fails with `NotFound`; `SetConfiguration` with the
    active configuration's value makes IOKit publish them, then the claim is retried (#4; 4/4 on a vendor-class device,
    2026-12-05, #86).
  - Discovery (`list_devices`) still needs a configuration, so an unconfigured device is found only through
    `known_devices`.
- **A bulk OUT transfer that ends on a full packet needs a zero-length packet**, or the device waits for more data and
  never answers. A Pixel 6a hung on a 221-char folder name (an exact 512 B `SendObjectInfo`), a vendor-class device on a
  16,384 B split-mode `SendObject` (macOS 26.5.2/nusb, 2026-12-03, A/B, #85). Mechanism: `transport/DETAILS.md` §
  Streaming bulk OUT.

