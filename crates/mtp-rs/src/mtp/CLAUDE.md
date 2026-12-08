# mtp: the high-level, backend-neutral API

`MtpDevice` and `Storage` are thin façades over `Box<dyn MtpBackend>` (`backend/`). This layer speaks only neutral types (`ObjectHandle`, `StorageId`, `ObjectInfo`, …) and the neutral `mtp::Error`; `UsbBackend` converts to and from `ptp::` at its boundary.

Module map: `device.rs` (open, builder), `storage.rs` (the per-storage API), `stream.rs` (`FileDownload`, `DownloadPacing`, `Pacer`), `upload.rs` (`FileUpload`, `UploadPacing`, date learning), `hotplug.rs` (`watch_devices`), `types.rs` / `object.rs` / `error.rs` (neutral types), `backend/`.

## Must-knows

- **No `ptp::` type in a `mtp::` signature** (except the `From` conversions and `UtcOffset`), and nothing `nusb`-typed anywhere stable (`docs/stability.md`).
- **Device-quirk logic lives in `UsbBackend`**, never in the façade. The façade holds only backend-neutral guards: name length (`Error::NameTooLong`), the same-name `copy_object` refusal (#59).
- **Downloads and uploads go in windows by default**, freeing the session between them. Before each window after the first, call `MtpBackend::let_queued_calls_in`; a bare yield isn't enough on a multi-thread runtime.
- **Calls made of several requests hold `begin_call`** so a paced transfer can't slip a window between them. The streaming `ObjectListing` deliberately takes none.
- **A listing whose every child was skipped is an error, not an empty folder.** An empty `Vec` reads as "everything was deleted" to a sync tool. Only `GeneralError` on `GetObjectInfo` may be skipped; don't add codes speculatively.
- **`ObjectListing` and `collect_objects` stay in sync**: if one learns a distinction, so does the other.
- **Hotplug re-enumerates on every USB event** and diffs; the event payload is only a trigger. Keep the 500 ms settle delay.
- **`UploadError::partial`**: the library never deletes a partial the caller can see. The one exception is a dropped windowed upload, which the next operation deletes (`docs/uploads.md`).
- **Upload pacing, date keeping, and stop semantics**: read `docs/uploads.md` before touching `upload.rs`.

Paced and resumable downloads, tolerant listings, cooperative cancellation, and hotplug: `DETAILS.md`. Read it before any non-trivial work here: editing, planning, reorganizing, or advising.
