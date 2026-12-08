//! Storage operations (a thin façade over the active backend).

use crate::cancel::{bail_if_cancelled, CancelToken};
use crate::mtp::backend::{
    BackendListing, BackendListingError, ByteRange, ListingErrorDisposition, MtpBackend,
    ProgressFn, UploadStream,
};
use crate::mtp::error::check_name_length;
use crate::mtp::object::NewObjectInfo;
use crate::mtp::stream::{DownloadPacing, FileDownload, Progress};
use crate::mtp::upload::{FileUpload, UploadPacing};
use crate::mtp::{Error, ObjectHandle, ObjectInfo, StorageId, StorageInfo, UploadError};
use bytes::Bytes;
use futures::{Stream, StreamExt};
use std::ops::ControlFlow;
use std::sync::Arc;

/// An in-progress directory listing that yields [`ObjectInfo`] items one at a time.
///
/// Created by [`Storage::list_objects_stream()`]. After the device returns the handle list, the
/// total count is known immediately ([`total()`](Self::total)). Each call to [`next()`](Self::next)
/// fetches one object's metadata, so the consumer can report progress (e.g.,
/// "Loading files (42 of 500)...") as items arrive.
///
/// # Important
///
/// The device is busy while this listing is active. You must consume all items (or drop the
/// listing) before calling other storage methods.
///
/// # Example
///
/// ```rust,no_run
/// use mtp_rs::mtp::{ListingItem, MtpDevice};
///
/// # async fn example() -> Result<(), mtp_rs::Error> {
/// # let device = MtpDevice::open_first().await?;
/// # let storages = device.storages().await?;
/// # let storage = &storages[0];
/// let mut listing = storage.list_objects_stream(None).await?;
/// println!("Loading {} files...", listing.total());
///
/// while let Some(item) = listing.next().await {
///     match item? {
///         ListingItem::Object(info) => {
///             println!("[{}/{}] {}", listing.fetched(), listing.total(), info.filename);
///         }
///         ListingItem::Skipped(skipped) => {
///             eprintln!("could not read handle {}: {}", skipped.handle.0, skipped.error);
///         }
///     }
/// }
/// # Ok(())
/// # }
/// ```
pub struct ObjectListing {
    inner: BackendListing,
    /// Items the backend has already yielded (post-filter).
    fetched: usize,
}

impl ObjectListing {
    fn new(inner: BackendListing) -> Self {
        Self { inner, fetched: 0 }
    }

    /// Total number of object handles returned by the device.
    ///
    /// When a parent filter is active (e.g. devices that return all objects for root), some items
    /// may be skipped, so the actual yielded count can be lower.
    #[must_use]
    pub fn total(&self) -> usize {
        self.inner.total
    }

    /// Number of items yielded so far.
    #[must_use]
    pub fn fetched(&self) -> usize {
        self.fetched
    }

    async fn next_classified(&mut self) -> Option<Result<ObjectInfo, BackendListingError>> {
        match self.inner.items.next().await {
            Some(Ok(info)) => {
                self.fetched += 1;
                Some(Ok(info))
            }
            other => other,
        }
    }

    /// Fetch the next item from the device.
    ///
    /// Returns `None` when the listing is exhausted. Items that don't match the parent filter are
    /// skipped by the backend and never surface here.
    ///
    /// The `Ok` side has two shapes, and the distinction is the whole point: a
    /// [`ListingItem::Object`] is an object whose metadata was read, and a
    /// [`ListingItem::Skipped`] is one handle the device refused in a way that leaves the rest of
    /// the listing usable (see [`Storage::collect_objects`] for what qualifies). An `Err` means the
    /// listing itself is over: transport trouble, a broken session, cancellation, a malformed
    /// response.
    ///
    /// So `Err` is "stop", `Ok(Skipped)` is "this one is unreadable, keep going", and you can't
    /// confuse them by accident. Consumers that don't care can filter:
    ///
    /// ```no_run
    /// # use mtp_rs::{ListingItem, Storage};
    /// # async fn demo(storage: &Storage) -> Result<(), mtp_rs::Error> {
    /// let mut listing = storage.list_objects_stream(None).await?;
    /// while let Some(item) = listing.next().await {
    ///     if let ListingItem::Object(info) = item? {
    ///         println!("{}", info.filename);
    ///     }
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// If a [`CancelToken`] was passed via [`Storage::list_objects_stream_with_cancel`] and it's
    /// been cancelled, this returns `Some(Err(Error::Cancelled))` at the next per-handle boundary.
    pub async fn next(&mut self) -> Option<Result<ListingItem, Error>> {
        match self.next_classified().await? {
            Ok(info) => Some(Ok(ListingItem::Object(info))),
            Err(error) if error.disposition == ListingErrorDisposition::SkipObject => {
                Some(Ok(ListingItem::Skipped(SkippedObject {
                    handle: error.handle,
                    error: error.source,
                })))
            }
            Err(error) => Some(Err(error.source)),
        }
    }
}

/// One item from an [`ObjectListing`].
///
/// The streaming and collecting APIs sit over the same stream, so they agree on what a per-object
/// failure means: this enum is the streaming half of the [`ObjectCollection`] split.
///
/// Deliberately not `#[non_exhaustive]`: a new kind of item must be a compile error, so each consumer
/// decides what it means. In a wildcard arm it would silently vanish from a listing, and to a sync
/// tool a missing file can read as a deleted one. The payloads are `#[non_exhaustive]`, so new facts
/// about an object or a skip still land without breaking anyone.
#[derive(Debug)]
pub enum ListingItem {
    /// An object whose metadata the device returned.
    Object(ObjectInfo),
    /// A handle the device refused, safely enough that the rest of the listing continues.
    Skipped(SkippedObject),
}

impl ListingItem {
    /// The object, or `None` if this item was skipped.
    #[must_use]
    pub fn object(self) -> Option<ObjectInfo> {
        match self {
            ListingItem::Object(info) => Some(info),
            ListingItem::Skipped(_) => None,
        }
    }
}

/// A per-handle metadata failure that was safe to skip while reading the
/// other objects in the same directory.
#[derive(Debug)]
#[non_exhaustive]
pub struct SkippedObject {
    /// The object handle whose metadata request failed.
    pub handle: ObjectHandle,
    /// The backend-neutral error reported for that handle.
    pub error: Error,
}

/// A completed tolerant directory read: what was readable, and what wasn't.
#[derive(Debug)]
#[non_exhaustive]
pub struct ObjectCollection {
    /// Every object whose metadata was read successfully.
    pub objects: Vec<ObjectInfo>,
    /// Per-handle failures that met the library's narrow safe-to-skip policy.
    pub skipped: Vec<SkippedObject>,
}

/// A storage location on an MTP device.
///
/// `Storage` holds a shared reference to the active backend so it can outlive the original
/// `MtpDevice` and be used from multiple tasks.
pub struct Storage {
    backend: Arc<dyn MtpBackend>,
    id: StorageId,
    info: StorageInfo,
}

impl Storage {
    /// Create a new Storage (internal).
    pub(crate) fn new(backend: Arc<dyn MtpBackend>, id: StorageId, info: StorageInfo) -> Self {
        Self { backend, id, info }
    }

    #[must_use]
    pub fn id(&self) -> StorageId {
        self.id
    }

    /// Storage information (cached, call refresh() to update).
    #[must_use]
    pub fn info(&self) -> &StorageInfo {
        &self.info
    }

    /// Refresh storage info from device (updates free space, etc.).
    pub async fn refresh(&mut self) -> Result<(), Error> {
        self.info = self.backend.storage_info(self.id).await?;
        Ok(())
    }

    // =========================================================================
    // Listing
    // =========================================================================

    /// List objects in a folder (None = root), returning all results at once.
    ///
    /// For progress reporting during large listings, use
    /// [`list_objects_stream()`](Self::list_objects_stream) instead.
    ///
    /// The backend handles device quirks (root-listing fast path and Android/Samsung/Fuji
    /// fallbacks).
    ///
    /// A narrowly tolerated per-object metadata rejection does not hide valid
    /// siblings. Use [`collect_objects`](Self::collect_objects) to
    /// retain its handle and diagnostic, or the streaming API to observe every
    /// item error directly. All errors that can compromise enumeration or
    /// session integrity remain fatal.
    pub async fn list_objects(
        &self,
        parent: Option<ObjectHandle>,
    ) -> Result<Vec<ObjectInfo>, Error> {
        self.list_objects_with_cancel(parent, None).await
    }

    /// Like [`list_objects`](Self::list_objects), but takes a cooperative cancellation token.
    ///
    /// When `cancel` is `Some(&token)` and the token has been cancelled, the call bails between
    /// per-handle fetches with `Err(Error::Cancelled)`. Useful for large folders (1k+ entries on
    /// Android), where the per-handle loop dominates wall-clock time.
    pub async fn list_objects_with_cancel(
        &self,
        parent: Option<ObjectHandle>,
        cancel: Option<&CancelToken>,
    ) -> Result<Vec<ObjectInfo>, Error> {
        Ok(self
            .collect_objects_with_cancel(parent, cancel)
            .await?
            .objects)
    }

    /// Read a folder, keeping both the objects and a record of the handles that
    /// couldn't be read.
    ///
    /// [`list_objects`](Self::list_objects) is the same read with the record
    /// thrown away. Use this one when you need to tell "the folder has 49 files"
    /// from "the folder has 49 files and a 50th we couldn't see", which is the
    /// difference between a correct file listing and a silent omission.
    ///
    /// # What counts as skippable
    ///
    /// A per-handle failure may be skipped only when all three hold:
    ///
    /// 1. The handle list is already in hand, so the folder's membership isn't in
    ///    doubt, only one entry's metadata.
    /// 2. The failing operation is read-only, so nothing on the device changed.
    /// 3. The device answered with a protocol response code, which closes that
    ///    transaction cleanly and leaves the session usable for the next handle.
    ///
    /// Today exactly one case qualifies: a `GeneralError` response to
    /// `GetObjectInfo` (Sphaira on the Nintendo Switch does this for one handle
    /// out of 50). The rule is written down rather than the code, so adding a
    /// second response code is a one-line change once a real device justifies it.
    /// Nothing gets added speculatively.
    ///
    /// Everything else stays fatal: transport and session failures, malformed
    /// responses, cancellation, stale handles, and any failure to enumerate the
    /// handles in the first place. And if *every* handle was skipped, that's a
    /// device that answered nothing, so this reports the failure rather than an
    /// empty folder.
    pub async fn collect_objects(
        &self,
        parent: Option<ObjectHandle>,
    ) -> Result<ObjectCollection, Error> {
        self.collect_objects_with_cancel(parent, None).await
    }

    /// Like [`collect_objects`](Self::collect_objects), but with a cooperative
    /// cancellation token.
    pub async fn collect_objects_with_cancel(
        &self,
        parent: Option<ObjectHandle>,
        cancel: Option<&CancelToken>,
    ) -> Result<ObjectCollection, Error> {
        self.collect_in(self.id, parent, cancel).await
    }

    /// [`collect_objects_with_cancel`](Self::collect_objects_with_cancel) on any storage of this
    /// device, for operations whose destination may be on another one.
    async fn collect_in(
        &self,
        storage: StorageId,
        parent: Option<ObjectHandle>,
        cancel: Option<&CancelToken>,
    ) -> Result<ObjectCollection, Error> {
        // The whole collection is one call: a paced transfer waits for its last item rather than
        // taking a window between two of them (`ptp/session/lock.rs`).
        let _call = self.backend.begin_call();
        let mut listing = ObjectListing::new(self.backend.list(storage, parent, cancel).await?);
        let mut objects = Vec::with_capacity(listing.total());
        let mut skipped = Vec::new();
        while let Some(result) = listing.next_classified().await {
            match result {
                Ok(object) => objects.push(object),
                Err(error) if error.disposition == ListingErrorDisposition::SkipObject => {
                    diag_debug!(
                        "list_objects: skipping handle {} on storage {} after a completed per-object metadata error: {}",
                        error.handle.0,
                        storage.0,
                        error.source
                    );
                    skipped.push(SkippedObject {
                        handle: error.handle,
                        error: error.source,
                    });
                }
                Err(error) => return Err(error.source),
            }
        }

        // Tolerating one bad object is the point. Reporting a device that answered
        // NOTHING as an empty folder is not: `Ok(vec![])` renders as "empty folder"
        // in a file manager and reads as "everything was deleted" to anything
        // syncing, which turns a read failure into data loss. The device gave us
        // handles and then failed every single lookup, so we learned nothing about
        // a folder we know has contents. That's a failure, not a result.
        if objects.is_empty() && !skipped.is_empty() {
            let first = skipped.swap_remove(0);
            diag_debug!(
                "list_objects: every one of {} handles on storage {} failed its metadata lookup; \
                 reporting the failure rather than an empty folder",
                skipped.len() + 1,
                storage.0
            );
            return Err(first.error);
        }

        Ok(ObjectCollection { objects, skipped })
    }

    /// List objects in a folder as a streaming [`ObjectListing`].
    ///
    /// Returns immediately after the device returns the handle list. The total count is then known
    /// via [`ObjectListing::total()`], and each call to [`ObjectListing::next()`] fetches one
    /// object's metadata.
    ///
    /// During a paced download or upload from another task, each of those fetches gets in
    /// between the transfer's windows, but the listing as a whole doesn't hold the transfer
    /// back: whatever you do between two `next()` calls is your time, and the transfer goes on
    /// in it. So a streamed listing can wait for a window per item where
    /// [`collect_objects`](Self::collect_objects) waits for one window in all (the transfer
    /// waits up to half a second for a collecting call to finish).
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use mtp_rs::mtp::{ListingItem, MtpDevice};
    ///
    /// # async fn example() -> Result<(), mtp_rs::Error> {
    /// # let device = MtpDevice::open_first().await?;
    /// # let storages = device.storages().await?;
    /// # let storage = &storages[0];
    /// let mut listing = storage.list_objects_stream(None).await?;
    /// println!("Found {} items", listing.total());
    ///
    /// while let Some(item) = listing.next().await {
    ///     if let ListingItem::Object(info) = item? {
    ///         println!("[{}/{}] {}", listing.fetched(), listing.total(), info.filename);
    ///     }
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list_objects_stream(
        &self,
        parent: Option<ObjectHandle>,
    ) -> Result<ObjectListing, Error> {
        self.list_objects_stream_with_cancel(parent, None).await
    }

    /// Like [`list_objects_stream`](Self::list_objects_stream), but the returned [`ObjectListing`]
    /// carries an optional [`CancelToken`]. Every call to [`ObjectListing::next`] checks the token
    /// before issuing the next metadata roundtrip, so a flipped token bails within one roundtrip's
    /// worth of latency instead of running to completion.
    pub async fn list_objects_stream_with_cancel(
        &self,
        parent: Option<ObjectHandle>,
        cancel: Option<&CancelToken>,
    ) -> Result<ObjectListing, Error> {
        let listing = self.backend.list(self.id, parent, cancel).await?;
        Ok(ObjectListing::new(listing))
    }

    /// List objects recursively.
    ///
    /// Walks the folder tree manually via [`collect_objects`](Self::collect_objects), which already
    /// applies the backend's root/quirk handling. Works the same across all devices, including
    /// Android (whose native `GetObjectHandles` recursion is broken).
    ///
    /// Unreadable handles are dropped. Over a whole tree that can add up quietly, so use
    /// [`collect_objects_recursive`](Self::collect_objects_recursive) when you need to know.
    pub async fn list_objects_recursive(
        &self,
        parent: Option<ObjectHandle>,
    ) -> Result<Vec<ObjectInfo>, Error> {
        Ok(self.collect_objects_recursive(parent).await?.objects)
    }

    /// Walk a folder tree, keeping both the objects and every handle that couldn't be read.
    ///
    /// The recursive counterpart of [`collect_objects`](Self::collect_objects). One unreadable
    /// object per folder is easy to shrug off; across a few thousand folders it's a silent
    /// omission nobody notices, so the skips are aggregated across the whole walk rather than
    /// dropped per folder.
    pub async fn collect_objects_recursive(
        &self,
        parent: Option<ObjectHandle>,
    ) -> Result<ObjectCollection, Error> {
        let mut objects = Vec::new();
        let mut skipped = Vec::new();
        let mut folders_to_visit = vec![parent];

        while let Some(current_parent) = folders_to_visit.pop() {
            let collection = self.collect_objects(current_parent).await?;
            skipped.extend(collection.skipped);
            for obj in collection.objects {
                if obj.is_folder() {
                    folders_to_visit.push(Some(obj.handle));
                }
                objects.push(obj);
            }
        }
        Ok(ObjectCollection { objects, skipped })
    }

    /// Mark a call of several requests as in progress until the guard drops (see
    /// `MtpBackend::begin_call`). For tests that measure from a call's start.
    #[cfg(all(test, feature = "virtual-device"))]
    pub(crate) fn begin_call(&self) -> Option<crate::ptp::CallGuard> {
        self.backend.begin_call()
    }

    /// Get object metadata by handle.
    ///
    /// Files larger than 4 GB have their u64 size auto-resolved by the backend.
    pub async fn get_object_info(&self, handle: ObjectHandle) -> Result<ObjectInfo, Error> {
        self.backend.object_info(handle).await
    }

    // =========================================================================
    // Download operations
    // =========================================================================

    /// Download a whole file and return all bytes.
    ///
    /// For small to medium files where you want all the data in memory. For large files or
    /// streaming to disk, use [`download`](Self::download).
    pub async fn download_to_vec(&self, handle: ObjectHandle) -> Result<Vec<u8>, Error> {
        self.backend.read_range(handle, 0, None).await
    }

    /// Read a bounded byte range into a `Vec<u8>` (single shot, buffered).
    ///
    /// Uses the device's 64-bit partial-read operation, so offsets beyond 4 GB work on devices that
    /// advertise it. `len` is capped at `u32::MAX` per call.
    pub async fn read_range(
        &self,
        handle: ObjectHandle,
        offset: u64,
        len: u32,
    ) -> Result<Vec<u8>, Error> {
        self.backend.read_range(handle, offset, Some(len)).await
    }

    /// Fetch the thumbnail image bytes for an object.
    pub async fn thumbnail(&self, handle: ObjectHandle) -> Result<Vec<u8>, Error> {
        self.backend.thumbnail(handle).await
    }

    /// Download a file (or part of one) as a stream of chunks, with the default
    /// [`DownloadPacing`]: windows that each take about two seconds, freeing the device between
    /// them.
    ///
    /// Memory stays at about one 64 KiB read whatever the file's size. A cancel, or another call
    /// on the device (a folder listing), waits at most about two seconds. Each window costs a
    /// little on top of its data, about 1% at that size. Use
    /// [`download_with_pacing`](Self::download_with_pacing) to pick another pacing.
    ///
    /// Devices without a partial-read operation (some Nintendo Switch responders) get one held-open
    /// transfer instead, and so does the part of a file past 4 GiB on devices that only have the
    /// 32-bit one (some cameras).
    ///
    /// # Resume on forward-only-seek devices
    ///
    /// A [`ByteRange::From`]/[`ByteRange::Range`] resume assumes the device can seek to the offset
    /// cheaply. The Windows WPD backend's Pixel-class devices return `E_NOTIMPL` from `IStream::Seek`,
    /// so the backend reaches the offset by reading and discarding the prefix: a resume is O(offset)
    /// and re-streams every byte before the offset. Resuming near the end of a large file re-reads
    /// almost the whole file, so prefer a single in-order pass over many small offset resumes there.
    pub async fn download(
        &self,
        handle: ObjectHandle,
        range: ByteRange,
    ) -> Result<FileDownload, Error> {
        self.download_with_pacing(handle, range, DownloadPacing::default())
            .await
    }

    /// Download a file (or part of one) as a stream of chunks, spread over device transactions
    /// as `pacing` says. See [`download`](Self::download) and [`DownloadPacing`].
    pub async fn download_with_pacing(
        &self,
        handle: ObjectHandle,
        range: ByteRange,
        pacing: DownloadPacing,
    ) -> Result<FileDownload, Error> {
        let info = self.backend.object_info(handle).await?;
        FileDownload::start(Arc::clone(&self.backend), handle, &info, range, pacing).await
    }

    // =========================================================================
    // Upload operations
    // =========================================================================

    /// Upload a file from a stream, with the device's default [`UploadPacing`]: held open when
    /// `info` carries a modification date the device keeps, in windows otherwise
    /// ([`UploadPacing::KeepDates`]), unless
    /// [`MtpDeviceBuilder::upload_pacing`](crate::MtpDeviceBuilder::upload_pacing) chose another.
    ///
    /// The data streams directly to the device in chunks; the protocol only needs the total size
    /// upfront (provided via `info`), not the whole file in memory. The stream must yield exactly
    /// that many bytes. Use [`upload_with_pacing`](Self::upload_with_pacing) to pick a pacing for
    /// one upload, or [`start_upload`](Self::start_upload) to feed it chunk by chunk.
    ///
    /// # Errors
    ///
    /// Returns [`UploadError`] on failure. If the object already exists on the device when the
    /// upload stops (an error, or a cancel from the progress callback), [`UploadError::partial`]
    /// carries its handle, so you can [`delete`](Self::delete) it. The library doesn't delete it.
    /// What that object holds depends on how the upload went out:
    ///
    /// - **Held open**: on Android the phone drops the object itself, so `partial` is `None`;
    ///   other devices (cameras) may keep an empty or truncated object.
    /// - **In windows** ([`Capabilities::supports_windowed_upload`](crate::Capabilities::supports_windowed_upload)):
    ///   exactly the windows the device acknowledged, a clean prefix of the file (possibly empty).
    ///   `partial` is always `Some` once the object was created.
    ///
    /// # Dropping the future
    ///
    /// A dropped upload leaves nothing behind. Held open, Android drops the half-written object
    /// itself. In windows, nobody would ever learn the object's handle, and a file cut short
    /// under its real name reads as a complete one, so the next operation on this device ends the
    /// edit and deletes the object (`Drop` can't send anything). Close or drop the device before
    /// that, and the object stays, with the phone holding it open until its MTP server restarts.
    ///
    /// # Dates
    ///
    /// Android stamps the modification date sent in `info` when the object is created, and on
    /// most phones every write after that moves it on, so a windowed upload ends with the time of
    /// its last window. Android can't set it afterwards (`SetObjectPropValue` refuses
    /// `DateModified`). A held-open upload keeps it on a Pixel; a Galaxy S23 Ultra drops it either
    /// way; a Redmi Note 9 Pro keeps it either way. That's why the default holds a dated upload
    /// open until the device has shown it drops dates, or (for a big one) that windows keep them
    /// (see [`UploadPacing::KeepDates`]).
    pub async fn upload<'a, S>(
        &'a self,
        parent: Option<ObjectHandle>,
        info: NewObjectInfo,
        data: S,
    ) -> Result<ObjectHandle, UploadError>
    where
        S: Stream<Item = Result<Bytes, std::io::Error>> + Unpin + Send + 'a,
    {
        let pacing = self.backend.default_upload_pacing();
        self.upload_paced(parent, info, Box::pin(data), None, pacing)
            .await
    }

    /// Upload a file with a progress callback, with the device's default [`UploadPacing`]. See
    /// [`upload`](Self::upload).
    ///
    /// Progress is reported as data is read from the stream. Return `ControlFlow::Break(())` from
    /// the callback to cancel the upload (which surfaces as [`Error::Cancelled`] in
    /// [`UploadError::source`]).
    pub async fn upload_with_progress<'a, S, F>(
        &'a self,
        parent: Option<ObjectHandle>,
        info: NewObjectInfo,
        data: S,
        on_progress: F,
    ) -> Result<ObjectHandle, UploadError>
    where
        S: Stream<Item = Result<Bytes, std::io::Error>> + Unpin + Send + 'a,
        F: FnMut(Progress) -> ControlFlow<()> + Send + 'a,
    {
        let progress: ProgressFn<'a> = Box::new(on_progress);
        let pacing = self.backend.default_upload_pacing();
        self.upload_paced(parent, info, Box::pin(data), Some(progress), pacing)
            .await
    }

    /// Upload a file with a progress callback, spread over device transactions as `pacing` says.
    /// See [`upload`](Self::upload), [`upload_with_progress`](Self::upload_with_progress), and
    /// [`UploadPacing`]. Pass `|_| ControlFlow::Continue(())` for no progress reports.
    ///
    /// On devices without windowed uploads every pacing is one held-open transfer.
    pub async fn upload_with_pacing<'a, S, F>(
        &'a self,
        parent: Option<ObjectHandle>,
        info: NewObjectInfo,
        data: S,
        pacing: UploadPacing,
        on_progress: F,
    ) -> Result<ObjectHandle, UploadError>
    where
        S: Stream<Item = Result<Bytes, std::io::Error>> + Unpin + Send + 'a,
        F: FnMut(Progress) -> ControlFlow<()> + Send + 'a,
    {
        let progress: ProgressFn<'a> = Box::new(on_progress);
        self.upload_paced(parent, info, Box::pin(data), Some(progress), pacing)
            .await
    }

    /// Start an upload to feed chunk by chunk, spread over device transactions as `pacing` says.
    /// The step-by-step counterpart of [`upload_with_pacing`](Self::upload_with_pacing), for a
    /// consumer with its own lock around the device: see [`FileUpload`].
    ///
    /// A windowed upload creates the object here, so a refusal (a full storage, a bad parent)
    /// surfaces from this call; a held-open one starts with the first chunk.
    pub async fn start_upload(
        &self,
        parent: Option<ObjectHandle>,
        info: NewObjectInfo,
        pacing: UploadPacing,
    ) -> Result<FileUpload, UploadError> {
        check_name_length(&info.filename).map_err(|source| UploadError {
            source,
            partial: None,
        })?;
        FileUpload::start(Arc::clone(&self.backend), self.id, parent, info, pacing).await
    }

    async fn upload_paced<'a>(
        &'a self,
        parent: Option<ObjectHandle>,
        info: NewObjectInfo,
        data: UploadStream<'a>,
        progress: Option<ProgressFn<'a>>,
        pacing: UploadPacing,
    ) -> Result<ObjectHandle, UploadError> {
        check_name_length(&info.filename).map_err(|source| UploadError {
            source,
            partial: None,
        })?;
        crate::mtp::upload::upload_stream(
            Arc::clone(&self.backend),
            self.id,
            parent,
            info,
            data,
            progress,
            pacing,
        )
        .await
    }

    // =========================================================================
    // Folder and object management
    // =========================================================================

    pub async fn create_folder(
        &self,
        parent: Option<ObjectHandle>,
        name: &str,
    ) -> Result<ObjectHandle, Error> {
        check_name_length(name)?;
        self.backend.create_folder(self.id, parent, name).await
    }

    pub async fn delete(&self, handle: ObjectHandle) -> Result<(), Error> {
        self.backend.delete(handle, None).await
    }

    /// Like [`delete`](Self::delete), but bails with `Err(Error::Cancelled)` before issuing the
    /// delete request when the token is set.
    pub async fn delete_with_cancel(
        &self,
        handle: ObjectHandle,
        cancel: Option<&CancelToken>,
    ) -> Result<(), Error> {
        bail_if_cancelled(cancel)?;
        self.backend.delete(handle, cancel).await
    }

    /// Move an object to a different folder (optionally a different storage).
    pub async fn move_object(
        &self,
        handle: ObjectHandle,
        new_parent: ObjectHandle,
        new_storage: Option<StorageId>,
    ) -> Result<(), Error> {
        let storage = new_storage.unwrap_or(self.id);
        self.backend.move_object(handle, new_parent, storage).await
    }

    /// Copy an object (file or folder) into a folder, optionally on another storage, and return
    /// the copy's handle. Pass [`ObjectHandle::ROOT`] for the storage root.
    ///
    /// The copy keeps the source's name, so copying into the folder it's already in, or into a
    /// folder that already holds that name, fails with [`Error::AlreadyExists`] before anything
    /// is sent. The match ignores letter case. To make a renamed copy next to the original,
    /// copy into another folder, rename the copy there, then move it.
    ///
    /// Why the library refuses rather than letting the device decide: Android answers such a copy
    /// with OK and a handle that names nothing, and writes the source over the existing file
    /// without truncating it, or merges it into the existing folder (#59). So this costs one
    /// listing of the destination per copy. Objects in the destination the device couldn't
    /// describe (see [`collect_objects`](Self::collect_objects)) have no known name and don't
    /// block the copy.
    ///
    /// The returned handle is checked against the device too: a handle that names no object, or
    /// one outside the destination, is an [`Error::InvalidData`], so a caller never renames or
    /// deletes some other object thinking it's the copy.
    pub async fn copy_object(
        &self,
        handle: ObjectHandle,
        new_parent: ObjectHandle,
        new_storage: Option<StorageId>,
    ) -> Result<ObjectHandle, Error> {
        let storage = new_storage.unwrap_or(self.id);
        let _call = self.backend.begin_call();
        let name = self.backend.object_info(handle).await?.filename;
        let dest = (new_parent != ObjectHandle::ROOT).then_some(new_parent);
        let siblings = self.collect_in(storage, dest, None).await?.objects;
        if siblings.iter().any(|o| same_name(&o.filename, &name)) {
            return Err(Error::AlreadyExists);
        }
        self.backend.copy_object(handle, new_parent, storage).await
    }

    /// Rename an object (file or folder).
    ///
    /// Not all devices support renaming. Use `MtpDevice::supports_rename()` to check.
    pub async fn rename(&self, handle: ObjectHandle, new_name: &str) -> Result<(), Error> {
        check_name_length(new_name)?;
        self.backend.rename(handle, new_name).await
    }
}

/// Whether two object names collide on the device, ignoring letter case.
///
/// Android's shared storage is case-insensitive, but `MtpStorageManager` matches a copy's
/// destination name exactly, so a copy of `a.jpg` into a folder holding `A.JPG` passes its check
/// and then writes over `A.JPG` in place (#59). Refusing case variants costs a case-sensitive
/// device nothing worse than a clear error.
fn same_name(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::same_name;

    #[test]
    fn same_name_ignores_case_only() {
        assert!(same_name("a.jpg", "a.jpg"));
        assert!(same_name("IMG_1.JPG", "img_1.jpg"));
        assert!(same_name("Ärger.txt", "ärger.TXT"));
        assert!(!same_name("a.jpg", "a (2).jpg"));
    }
}
