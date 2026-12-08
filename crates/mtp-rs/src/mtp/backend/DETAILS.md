# mtp::backend: details

Read this before any non-trivial work here: editing, planning, reorganizing, or advising. Device behavior the backend answers: `docs/device-quirks.md`. WPD: `wpd/DETAILS.md`.

## Folder listings via `GetObjectPropList`

`UsbBackend::list` lists a **non-root** folder with `GetObjectPropList` (0x9805, depth 1) when the device advertises
it, instead of `GetObjectHandles` plus one `GetObjectInfo` per child. On Android that's the difference between seconds
and minutes for a big photo folder: AOSP's `GetObjectInfo` opens every JPEG/HEIF to parse EXIF (`getObjectInfo` in
`android_mtp_MtpDatabase.cpp`), while its prop list walks an in-memory file list. Contributed in PR #45, then
hardened. Root listings always stay per handle (they carry the root-filter quirks and are short). WPD is unaffected.
Consumers can turn it off with `MtpDeviceBuilder::use_object_prop_list(false)`; the CLI has `--no-prop-list`.

The policy lives in `UsbBackend::list_by_prop_list`; `ptp::` only has the spec-shaped
`PtpSession::get_object_prop_list` and the dataset parser `ObjectPropListElement::list_from_bytes`. Keep it that way.

- **One request per property, never "all properties" (`0xFFFFFFFF`).** The required four first (`ParentObject`,
  `ObjectFileName`, `ObjectFormat`, `ObjectSize`), then the optional dates (`DateModified`, `DateCreated`). StorageId
  isn't asked: the listed storage fills it in. A date the device declines or never gives a value for (Android answers
  `DateCreated` Undefined) is remembered for the session. The session state only moves one way: on, then off.
- **Why not "all"**: AOSP picks the "all properties" group from the *first child's* format and reuses it for every
  object (`getObjectPropertyList` in `MtpDatabase.java`), so whether it works and what it costs depend on which file
  happens to come first. On a Pixel 9 Pro XL (macOS/nusb, 2026-10-23), `/Pictures/Screenshots` (726 PNGs) spent 3.2 s
  on "all" and then got 0xA801 (`InvalidObjectPropCode`); the per-property requests that followed took ~50 ms each
  (~0.25 s), while the per-handle listing of that folder is ~0.9 s. In `DCIM/Camera` (JPEGs) "all" worked. The Xiaomi
  declines it too. With 10k objects a failing "all" could take tens of seconds or hit the 30 s timeout, so don't
  bring it back as a first try.
- **Never a silent wrong listing.** Every child must carry the required properties (size for files only; a folder's
  size means nothing), and every `ParentObject` must equal the requested folder. The folder itself (depth 1 includes
  it) is dropped by handle, never by a parent filter: a filter is how a device that omits `ParentObject` would show up
  as an empty folder, which `crates/mtp-rs/src/mtp/DETAILS.md` § Partially-readable folders forbids. A required property missing from every
  child, or a mismatched parent, means the device can't do this: off for the session. Missing from only some children
  (an object created mid-listing) falls back for that listing only.
- **An empty answer falls through to the per-handle path**, which confirms with one `GetObjectHandles`. One extra
  request per empty folder buys protection from a device that treats depth 1 like depth 0.
- **Two kinds of refusal** (`is_prop_list_capability_decline`, next to `is_all_handle_rejection`). Capability
  declines (`OperationNotSupported`, `ParameterNotSupported`, 0xA801 `InvalidObjectPropCode`, 0xA802
  `InvalidObjectPropFormat`, 0xA807/0xA808 `SpecificationBy{Group,Depth}Unsupported`, and `Io`, a camera's STALL)
  turn it off for the session. Every other response code (`GeneralError`, `InvalidObjectHandle`, `AccessDenied`,
  `DeviceBusy`, …) is about this folder only: fall back once, keep it on. Don't merge the two: Android re-keys
  handles, so a stale parent would otherwise switch the fast path off for the whole session, and so would one #22
  folder.
- **Session failures propagate**, exactly like the root fast path: `Timeout`, `Disconnected`, `DeviceReset`, and a
  transaction-ID desync (which surfaces as `InvalidData` from the session, so only a dataset that fails to *parse*
  counts as unusable) must not be answered with one `GetObjectInfo` per child.
- **What this path doesn't carry**: image pixel dimensions (`ObjectInfo::image_width/height` stay 0; AOSP fills them
  from EXIF in `GetObjectInfo` only), the association type (folders are detected by the Association format), and skips
  (a #22-style refusal fails the whole request and the per-handle fallback produces the skip). The listing arrives in
  one piece, so the `CancelToken` is checked between requests, not between objects.
- **Hardware evidence**: Xiaomi POCO X7 Pro (HyperOS 3, Linux/nusb, 2026-10-22, contributor's run of the original
  PR): 1,938 objects, fields identical to `GetObjectInfo`, 0.67 s against 7.3 s. With the per-property-only policy
  (macOS/nusb, 2026-10-23, `examples/list_speed.rs`, per-handle side timed warm): Pixel 9 Pro XL, 274 photos 0.24 s
  against 2.2–2.8 s and 726 PNGs 0.18 s against 0.92 s; Galaxy S23 Ultra SM-S918B (One UI firmware S918BXXSAFZI1),
  3,248 photos 0.40 s against 5.5 s and 1,916 screenshots 0.18 s against 2.6 s. Every field identical on both phones
  apart from Android's `created` (None) and image size (0). libmtp marks every Android device
  `DEVICE_FLAG_BROKEN_MTPGETOBJPROPLIST`, so there's little field mileage elsewhere: check new devices with the
  comparison test (`docs/testing.md`).

