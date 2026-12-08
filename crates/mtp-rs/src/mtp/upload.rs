//! Uploads, step by step: [`FileUpload`], and the pacing that spreads a file over device
//! transactions.
//!
//! The policy lives here, backend-neutral, the way paced downloads live in [`super::stream`]:
//! window sizes come from the same `Pacer`, and the window loop, letting queued calls in between windows, and
//! what a stop does are decided once for every backend. A backend provides
//! [`MtpBackend::upload`] (one held-open transfer) and, where it can,
//! [`MtpBackend::begin_windowed_upload`] and the [`UploadBody`] it returns (today the USB backend,
//! through Android's edit operations). Why, and the hardware numbers: docs/uploads.md § Paced uploads
//! and `docs/specs/paced-uploads.md`.
//!
//! Both kinds of transfer read the caller's chunks from a channel, so a transfer in flight can
//! outlive one [`FileUpload::write_chunk`] call and wait for the next, the way a download's window
//! waits between [`FileDownload::next_chunk`](crate::FileDownload::next_chunk) calls.

use crate::mtp::backend::{MtpBackend, ProgressFn, UploadBody, UploadStream};
use crate::mtp::stream::Pacer;
use crate::mtp::{
    DateTime, DownloadPacing, Error, NewObjectInfo, ObjectHandle, Progress, StorageId, UploadError,
    UtcOffset,
};
use bytes::Bytes;
use futures::channel::mpsc;
use futures::future::{BoxFuture, Either};
use futures::{FutureExt, SinkExt, StreamExt};
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long each window of [`UploadPacing::MaxWindowTime`] takes, about, at the suggested
/// setting: 2 seconds.
pub const DEFAULT_UPLOAD_WINDOW_TIME: Duration = Duration::from_secs(2);

/// How an upload spreads a file over device transactions.
///
/// The device serves one operation at a time. One held-open `SendObject` holds it for the whole
/// file, so a folder listing from another task waits for the rest of the upload. On a device that
/// supports it ([`Capabilities::supports_windowed_upload`](crate::Capabilities::supports_windowed_upload),
/// which Android phones list), the file can go out as a series of windows instead, and the device
/// is free between them: another call waits for one window at most. Each window costs about 1–3 ms
/// on top of its data (Galaxy S23 Ultra, Pixel 9 Pro XL), so windows of about two seconds cost
/// well under 1%.
///
/// **Windows lose the file's modification date on most Android phones**: the phone dates the
/// file when it's created and every window's write moves the date on, so the file ends up dated
/// at its last window, and Android can't set it afterwards. A held-open upload keeps the date on a
/// Pixel; a Galaxy S23 Ultra drops it either way; a Redmi Note 9 Pro keeps it either way. So the
/// default, [`KeepDates`](Self::KeepDates), holds an upload open when that keeps its date and uses
/// windows otherwise. Pick another pacing per
/// upload through [`Storage::upload_with_pacing`](crate::Storage::upload_with_pacing) or
/// [`Storage::start_upload`](crate::Storage::start_upload), or for a whole device through
/// [`MtpDeviceBuilder::upload_pacing`](crate::MtpDeviceBuilder::upload_pacing); an explicit
/// pacing always wins.
///
/// Devices without the operations, and the Windows WPD backend, always upload in one piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum UploadPacing {
    /// The default, at [`DEFAULT_UPLOAD_WINDOW_TIME`]: held open when the upload carries a
    /// modification date ([`NewObjectInfo::modified`]) and the device keeps dates, windows of
    /// about this long otherwise.
    ///
    /// Whether the device keeps dates is learned per session, with no device list: after the
    /// first held-open upload with a date at least three days from now, one `GetObjectInfo`
    /// reads the date back. Near the sent date means the device keeps dates; near now means it
    /// dropped it (a Galaxy S23 Ultra does), and dated uploads go in windows from then on, since
    /// holding them open buys nothing. Until a read-back has told, dated uploads stay held open.
    /// A date closer to now can't tell the two apart (zoneless dates can be a day off), so it
    /// isn't read back.
    ///
    /// Some phones keep the date in windows too (a Redmi Note 9 Pro does), so before the first
    /// dated upload of 32 MiB or more in a session, the library asks once: it uploads a one-byte
    /// hidden file (`.mtp-rs-date-probe-…`) dated 2010 in one window to the same folder, reads
    /// its date back, and deletes it. If the date survived, dated uploads go in windows from then
    /// on, date and all. That's a few milliseconds, once. Smaller uploads never probe: held open
    /// they cost little.
    KeepDates(Duration),
    /// One `SendObject` for the whole file, holding the device until it ends.
    HeldOpen,
    /// Windows sized from the measured speed to take about this long, so another call waits at
    /// most about this long. The first window is 8 MiB; later ones are never smaller than 1 MiB.
    /// [`DEFAULT_UPLOAD_WINDOW_TIME`] (2 s) is the suggested setting.
    MaxWindowTime(Duration),
    /// Windows of a fixed size in bytes (0 counts as 1).
    FixedWindow(u32),
}

impl Default for UploadPacing {
    /// [`KeepDates`](Self::KeepDates) at [`DEFAULT_UPLOAD_WINDOW_TIME`].
    fn default() -> Self {
        UploadPacing::KeepDates(DEFAULT_UPLOAD_WINDOW_TIME)
    }
}

impl UploadPacing {
    /// The same window sizing, in the download pacer's terms.
    fn sizing(self) -> DownloadPacing {
        match self {
            UploadPacing::HeldOpen => DownloadPacing::HeldOpen,
            UploadPacing::KeepDates(target) | UploadPacing::MaxWindowTime(target) => {
                DownloadPacing::MaxCancelDelay(target)
            }
            UploadPacing::FixedWindow(size) => DownloadPacing::FixedWindow(size),
        }
    }
}

/// What a session learned about whether the device keeps an upload's sent date (#68), for
/// [`UploadPacing::KeepDates`]. One-way: once it knows (or knows it can't tell), it stops asking.
///
/// Two separate questions, since phones differ on both: whether a held-open upload keeps it (a
/// Pixel does, a Galaxy S23 Ultra doesn't), and whether a windowed one does (a Redmi Note 9 Pro
/// does, a Pixel doesn't, #62).
#[derive(Debug, Default)]
pub(crate) struct UploadDates {
    held: AtomicU8,
    windowed: AtomicU8,
}

/// The [`UploadDates::windowed`] value while one upload's probe runs, so concurrent uploads don't
/// probe twice. Reads as [`DatesVerdict::Unknown`].
const PROBING: u8 = 4;

/// What one read-back said, and the states of [`UploadDates`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum DatesVerdict {
    /// Not read back yet.
    Unknown = 0,
    /// The read-back matched the sent date.
    Kept = 1,
    /// The read-back matched now: the device dates uploads at their writes.
    Dropped = 2,
    /// The read-back matched neither (no date, a phone clock far off): don't ask again, and keep
    /// dated uploads held open.
    CantTell = 3,
}

impl DatesVerdict {
    fn from_u8(value: u8) -> Self {
        match value {
            1 => DatesVerdict::Kept,
            2 => DatesVerdict::Dropped,
            3 => DatesVerdict::CantTell,
            _ => DatesVerdict::Unknown,
        }
    }
}

impl UploadDates {
    /// Whether a held-open upload keeps its date.
    pub(crate) fn get(&self) -> DatesVerdict {
        DatesVerdict::from_u8(self.held.load(Ordering::Relaxed))
    }

    /// Whether a windowed upload keeps its date.
    pub(crate) fn windowed(&self) -> DatesVerdict {
        DatesVerdict::from_u8(self.windowed.load(Ordering::Relaxed))
    }

    fn set(&self, verdict: DatesVerdict) {
        // Only the first answer counts, so two concurrent read-backs can't flip it.
        let _ = self.held.compare_exchange(
            DatesVerdict::Unknown as u8,
            verdict as u8,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }

    /// Claim the windowed probe: `true` for exactly one caller, while nobody has probed yet.
    fn begin_windowed_probe(&self) -> bool {
        self.windowed
            .compare_exchange(
                DatesVerdict::Unknown as u8,
                PROBING,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
    }

    /// The claimed probe's answer.
    fn set_windowed(&self, verdict: DatesVerdict) {
        let _ = self.windowed.compare_exchange(
            PROBING,
            verdict as u8,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }
}

/// How far a date read back may be from the instant it stands for and still count as it: a
/// zoneless date can be read at any offset from −12 h to +14 h on either side, and Android reads
/// a sent `±hhmm` as phone-local, so two readings of one instant can be up to 26 h apart. Plus
/// some slack for a phone clock a little off.
const DATE_MATCH: i64 = 27 * 3600;

/// A sent date counts as a probe only this far from now, so "near the sent date" and "near now"
/// can't both hold (more than twice [`DATE_MATCH`]).
const DATE_PROBE_DISTANCE: i64 = 3 * 24 * 3600;

/// Seconds since the epoch for a date as a device or a caller wrote it: its own offset, else
/// read as UTC (within [`DATE_MATCH`] of any zone's reading).
fn rough_unix_seconds(date: &DateTime) -> Option<i64> {
    date.to_unix_seconds_with_fallback(UtcOffset::UTC)
}

fn now_unix_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Whether a read-back of an upload sent with `sent` can tell kept from dropped.
fn is_date_probe(sent: &DateTime, now: i64) -> bool {
    rough_unix_seconds(sent).is_some_and(|s| (s - now).abs() > DATE_PROBE_DISTANCE)
}

/// Judge a read-back: `reported` is the date the device gave for an upload sent with `sent`
/// (a probe, see [`is_date_probe`]).
fn judge_dates(sent: &DateTime, reported: Option<&DateTime>, now: i64) -> DatesVerdict {
    let (Some(s), Some(r)) = (
        rough_unix_seconds(sent),
        reported.and_then(rough_unix_seconds),
    ) else {
        return DatesVerdict::CantTell;
    };
    if (r - s).abs() <= DATE_MATCH {
        DatesVerdict::Kept
    } else if (r - now).abs() <= DATE_MATCH {
        DatesVerdict::Dropped
    } else {
        DatesVerdict::CantTell
    }
}

/// Read back a held-open upload's date and remember whether the device kept it. Failures teach
/// nothing and don't touch the upload, which already succeeded.
async fn learn_dates(
    backend: &Arc<dyn MtpBackend>,
    dates: &UploadDates,
    handle: ObjectHandle,
    sent: DateTime,
) {
    match backend.object_info(handle).await {
        Ok(info) => {
            let verdict = judge_dates(&sent, info.modified.as_ref(), now_unix_seconds());
            diag_debug!("upload: the device's date read-back says {:?}", verdict);
            dates.set(verdict);
        }
        Err(e) => diag_debug!("upload: reading back the upload's date failed: {:?}", e),
    }
}

/// A dated upload at least this big asks whether windows keep dates (see
/// [`probe_windowed_dates`]): held open, it would keep the device busy for more than a few
/// windows. A smaller one costs little held open, so it never pays for the probe.
const WINDOWED_DATE_PROBE_MIN_SIZE: u64 = 32 * 1024 * 1024;

/// The date the probe sends: far from any "now", so a read-back tells kept from dropped.
fn probe_date() -> DateTime {
    DateTime::new(2010, 1, 1, 0, 0, 0)
        .expect("a valid date")
        .with_offset(UtcOffset::UTC)
}

/// Ask the device once whether a windowed upload keeps its date (#62): upload a one-byte hidden
/// file in one window, dated [`probe_date`], read its date back, and delete it. Even a one-byte
/// window moves the date to now on a Pixel 9 Pro XL, where a Redmi Note 9 Pro keeps it, so one
/// byte answers for any size. Any failure teaches nothing ([`DatesVerdict::CantTell`]): dated
/// uploads then stay held open, as before.
///
/// If the caller drops this mid-way, the edit's own drop path deletes the probe file on the next
/// operation, like any dropped windowed upload; only a host that dies between the read-back and
/// the delete leaves the one-byte file behind.
async fn probe_windowed_dates(
    backend: &Arc<dyn MtpBackend>,
    storage: StorageId,
    parent: Option<ObjectHandle>,
) -> DatesVerdict {
    let _call = backend.begin_call();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let name = format!(".mtp-rs-date-probe-{}-{nanos:08x}.tmp", std::process::id());
    let sent = probe_date();
    let info = NewObjectInfo::file(name, 1).with_modified(sent);
    let body = match backend.begin_windowed_upload(storage, parent, &info).await {
        Ok(body) => body,
        Err(e) => {
            diag_debug!(
                "upload: the windowed date probe didn't start: {:?}",
                e.source
            );
            if let Some(handle) = e.partial {
                let _ = backend.delete(handle, None).await;
            }
            return DatesVerdict::CantTell;
        }
    };
    let handle = body.handle();
    let data: UploadStream<'static> =
        Box::pin(futures::stream::iter([Ok(Bytes::from_static(&[0]))]));
    let (mut body, written) = body.write_window(1, data).await;
    let verdict = match written {
        Ok(()) => match body.finish().await {
            Ok(()) => match backend.object_info(handle).await {
                Ok(info) => judge_dates(&sent, info.modified.as_ref(), now_unix_seconds()),
                Err(e) => {
                    diag_debug!("upload: reading the date probe back failed: {:?}", e);
                    DatesVerdict::CantTell
                }
            },
            Err(e) => {
                diag_debug!("upload: the date probe didn't finish: {:?}", e);
                DatesVerdict::CantTell
            }
        },
        Err(e) => {
            diag_debug!("upload: the date probe's window failed: {:?}", e);
            let _ = body.abandon().await;
            DatesVerdict::CantTell
        }
    };
    // Delete it here, and keep the body from deferring a second delete for the next operation.
    body.keep_on_drop();
    drop(body);
    if let Err(e) = backend.delete(handle, None).await {
        diag_debug!("upload: deleting the date probe failed: {:?}", e);
    }
    diag_debug!("upload: the windowed date probe says {:?}", verdict);
    verdict
}

type Chunk = std::io::Result<Bytes>;
type HeldFuture = BoxFuture<'static, Result<ObjectHandle, UploadError>>;
type WindowFuture = BoxFuture<'static, (Box<dyn UploadBody>, Result<(), Error>)>;

/// A transfer reading the caller's chunks from `tx`.
struct InFlight<F> {
    future: F,
    tx: mpsc::Sender<Chunk>,
}

impl<F: std::future::Future + Unpin> InFlight<F> {
    /// Hand `chunk` to the transfer, running it until it takes the chunk. `Err` carries the
    /// transfer's result when it ended before taking it (an error, or a device that answered
    /// early).
    async fn feed(&mut self, chunk: Chunk) -> Result<(), F::Output> {
        let send = self.tx.send(chunk);
        futures::pin_mut!(send);
        match futures::future::select(&mut self.future, send).await {
            Either::Left((output, _)) => Err(output),
            Either::Right(_) => Ok(()),
        }
    }

    /// Tell the transfer its data is over and wait for it to end.
    async fn close(mut self) -> F::Output {
        self.tx.close_channel();
        self.future.await
    }
}

/// The two ways an upload goes out.
enum Mode {
    /// One `MtpBackend::upload` for the whole file, started by the first chunk (or `finish`).
    Held {
        backend: Arc<dyn MtpBackend>,
        start: Option<(StorageId, Option<ObjectHandle>, NewObjectInfo)>,
        transfer: Option<InFlight<HeldFuture>>,
        /// The sent date, when this upload's date should be read back once it's done
        /// ([`UploadPacing::KeepDates`] learning whether the device keeps dates).
        probe: Option<DateTime>,
    },
    /// Windows into an object opened for editing.
    Windowed {
        /// For [`MtpBackend::let_queued_calls_in`] between windows.
        backend: Arc<dyn MtpBackend>,
        /// The open object while no window is in flight (a window owns it while it runs).
        body: Option<Box<dyn UploadBody>>,
        handle: ObjectHandle,
        window: Option<Window>,
        pacer: Pacer,
    },
}

/// One window in flight.
struct Window {
    transfer: InFlight<WindowFuture>,
    len: u32,
    /// Bytes of this window not handed over yet.
    left: u64,
    started: Instant,
}

/// An upload in progress, fed one chunk at a time.
///
/// Created by [`Storage::start_upload`](crate::Storage::start_upload). The caller hands over the
/// file's bytes with [`write_chunk`](Self::write_chunk), in pieces of any size, then calls
/// [`finish`](Self::finish). Exactly [`size`](Self::size) bytes have to arrive: fewer and
/// `finish` fails, more and `write_chunk` does.
///
/// # Windows and the device lock
///
/// With a windowed [`UploadPacing`] on a device that supports it, the file goes out in windows,
/// and the device is free between them. [`holds_session`](Self::holds_session) says when a
/// transfer is in flight: a consumer with its own lock around the device holds it while that's
/// `true` and lets other work in while it's `false`. A window opens with the first chunk after
/// the last one ended and closes in the `write_chunk` call that hands over its last byte, so
/// calls on the device run straight after that call returns. A held-open upload holds the device
/// from its first chunk to `finish`. While `holds_session()` is `true` the device is waiting
/// mid-transfer for the next chunk, so keep them coming (and don't wait on a lock that a call on
/// this device holds: it can't run until the transfer ends).
///
/// # Stopping
///
/// [`cancel`](Self::cancel) stops the upload. A windowed upload keeps exactly the windows the
/// device acknowledged, and `cancel` returns that object's handle; the library never deletes it.
/// A held-open upload to Android leaves nothing. Dropping a `FileUpload` stops it too, but nobody
/// learns the handle, so a windowed one is deleted by the next operation on the device (`Drop`
/// can't send anything): a file cut short under its real name would read as a complete one.
///
/// # Example
///
/// ```rust,no_run
/// use mtp_rs::{NewObjectInfo, UploadPacing, DEFAULT_UPLOAD_WINDOW_TIME};
/// # async fn example(storage: &mtp_rs::Storage, data: Vec<bytes::Bytes>) -> Result<(), mtp_rs::Error> {
/// let size = data.iter().map(|c| c.len() as u64).sum();
/// let pacing = UploadPacing::MaxWindowTime(DEFAULT_UPLOAD_WINDOW_TIME);
/// let mut upload = storage
///     .start_upload(None, NewObjectInfo::file("movie.mp4", size), pacing)
///     .await?;
/// for chunk in data {
///     upload.write_chunk(chunk).await?;
///     if !upload.holds_session() {
///         // Between windows: other calls on the device run right away.
///     }
/// }
/// let handle = upload.finish().await?;
/// # Ok(())
/// # }
/// ```
#[must_use = "a FileUpload does nothing until you write to it and call finish()"]
pub struct FileUpload {
    mode: Mode,
    size: u64,
    /// Bytes the caller handed over.
    sent: u64,
    done: bool,
    /// Ends a held-open upload's wait for the device's answer after the last byte (see
    /// [`upload_stream`], which flips it from the progress callback).
    stop: crate::CancelToken,
}

impl FileUpload {
    /// Set up an upload. A windowed one creates the object and opens it for editing here, so
    /// its errors surface at the call; a held-open one starts with the first chunk.
    pub(crate) async fn start(
        backend: Arc<dyn MtpBackend>,
        storage: StorageId,
        parent: Option<ObjectHandle>,
        info: NewObjectInfo,
        pacing: UploadPacing,
    ) -> Result<Self, UploadError> {
        let size = info.size;
        let can_window = backend.can_upload_in_windows();
        let dates = backend.upload_dates().map(UploadDates::get);
        let keeps_dates = matches!(pacing, UploadPacing::KeepDates(_));
        let dated = keeps_dates && info.modified.is_some();
        // A big dated upload asks once per session whether windows keep dates too.
        if let Some(learned) = backend.upload_dates() {
            if dated
                && can_window
                && size >= WINDOWED_DATE_PROBE_MIN_SIZE
                && dates != Some(DatesVerdict::Dropped)
                && learned.begin_windowed_probe()
            {
                let verdict = probe_windowed_dates(&backend, storage, parent).await;
                learned.set_windowed(verdict);
            }
        }
        let windows_keep_dates =
            backend.upload_dates().map(UploadDates::windowed) == Some(DatesVerdict::Kept);
        // A dated upload stays held open unless windows keep its date too, or the device has
        // shown it drops dates anyway.
        let keep_date_held = dated && !windows_keep_dates && dates != Some(DatesVerdict::Dropped);
        // An empty file has no data to window: the held-open path is the same two operations.
        let windowed =
            pacing != UploadPacing::HeldOpen && !keep_date_held && size > 0 && can_window;
        // Read the date back only where the answer could change a later upload, and only when
        // it can tell (see `is_date_probe`).
        let probe = info.modified.filter(|sent| {
            keep_date_held
                && can_window
                && dates == Some(DatesVerdict::Unknown)
                && is_date_probe(sent, now_unix_seconds())
        });
        let mode = if windowed {
            let body = backend
                .begin_windowed_upload(storage, parent, &info)
                .await?;
            Mode::Windowed {
                backend,
                handle: body.handle(),
                body: Some(body),
                window: None,
                pacer: Pacer::new(pacing.sizing()),
            }
        } else {
            Mode::Held {
                backend,
                start: Some((storage, parent, info)),
                transfer: None,
                probe,
            }
        };
        Ok(Self {
            mode,
            size,
            sent: 0,
            done: false,
            stop: crate::CancelToken::new(),
        })
    }

    /// The file's size, as declared in its [`NewObjectInfo`].
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Bytes handed to [`write_chunk`](Self::write_chunk) so far.
    #[must_use]
    pub fn bytes_written(&self) -> u64 {
        self.sent
    }

    /// The new object's handle, once the device has created it: from the start for a windowed
    /// upload, and only from [`finish`](Self::finish) for a held-open one.
    #[must_use]
    pub fn handle(&self) -> Option<ObjectHandle> {
        match &self.mode {
            Mode::Windowed { handle, .. } => Some(*handle),
            Mode::Held { .. } => None,
        }
    }

    /// Whether the upload goes out in windows (the pacing asked for it and the device can).
    #[must_use]
    pub fn is_windowed(&self) -> bool {
        matches!(self.mode, Mode::Windowed { .. })
    }

    /// Whether a transfer is in flight right now, holding the device's one session.
    ///
    /// While it's `false` (between windows, before a held-open upload's first chunk, and once the
    /// upload is over), other calls on the device run right away. A consumer with its own device
    /// lock can hold it while this is `true` and let other work in when it's `false`.
    #[must_use]
    pub fn holds_session(&self) -> bool {
        match &self.mode {
            Mode::Held { transfer, .. } => transfer.is_some(),
            Mode::Windowed { window, .. } => window.is_some(),
        }
    }

    /// Hand over the next bytes of the file.
    ///
    /// # Errors
    ///
    /// On an error the upload is over: the device or the data failed, and
    /// [`UploadError::partial`] names what's left on the device, as for
    /// [`Storage::upload`](crate::Storage::upload). Handing over more than [`size`](Self::size)
    /// bytes is an [`Error::InvalidData`].
    pub async fn write_chunk(&mut self, chunk: Bytes) -> Result<(), UploadError> {
        if self.done {
            return Err(UploadError {
                source: Error::invalid_data("the upload is already over"),
                partial: None,
            });
        }
        if self.sent + chunk.len() as u64 > self.size {
            let e = Error::invalid_data(format!(
                "the upload's data is longer than the {} bytes its NewObjectInfo declared",
                self.size
            ));
            return Err(self.fail(e).await);
        }
        self.sent += chunk.len() as u64;
        let result = if matches!(self.mode, Mode::Held { .. }) {
            self.feed_held(chunk).await
        } else {
            self.feed_windows(chunk).await
        };
        if result.is_err() {
            self.done = true;
        }
        result
    }

    /// Finish the upload once all [`size`](Self::size) bytes are written, and return the new
    /// object's handle.
    ///
    /// # Errors
    ///
    /// As [`write_chunk`](Self::write_chunk). Fewer bytes than declared is an error that stops
    /// the upload, like a source that ended early.
    pub async fn finish(mut self) -> Result<ObjectHandle, UploadError> {
        if self.done {
            return Err(UploadError {
                source: Error::invalid_data("the upload is already over"),
                partial: None,
            });
        }
        if self.sent < self.size {
            let e = Error::Io {
                message: format!(
                    "the upload's data ended at {} bytes, short of the {} its NewObjectInfo \
                     declared",
                    self.sent, self.size
                ),
            };
            return Err(self.fail(e).await);
        }
        self.done = true;
        match &mut self.mode {
            Mode::Held {
                backend,
                start,
                transfer,
                probe,
            } => {
                // An empty file never got a chunk to start it.
                if transfer.is_none() {
                    *transfer = Some(start_held(backend, start.take(), &self.stop));
                }
                let handle = transfer.take().expect("started above").close().await?;
                if let (Some(sent), Some(dates)) = (*probe, backend.upload_dates()) {
                    learn_dates(backend, dates, handle, sent).await;
                }
                Ok(handle)
            }
            Mode::Windowed { body, handle, .. } => {
                // The last window closed in the call that handed over its last byte.
                let mut body = body.take().expect("no window is in flight at the end");
                match body.finish().await {
                    Ok(()) => Ok(*handle),
                    Err(source) => {
                        body.keep_on_drop();
                        Err(UploadError {
                            source,
                            partial: Some(*handle),
                        })
                    }
                }
            }
        }
    }

    /// Stop the upload and return what's left on the device: for a windowed upload, its object
    /// with exactly the windows the device acknowledged; for a held-open one, whatever the device
    /// kept (nothing on Android). The library never deletes it.
    pub async fn cancel(mut self) -> Option<ObjectHandle> {
        if self.done {
            return None;
        }
        let interrupted = std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled");
        self.fail_with(interrupted, Error::Cancelled).await.partial
    }

    /// Stop on a host-side error (`source`), as if the caller's data failed.
    async fn fail(&mut self, source: Error) -> UploadError {
        let io = std::io::Error::other(source.to_string());
        self.fail_with(io, source).await
    }

    /// Stop the upload: end a transfer in flight with `io` as its data's error, then clean up.
    async fn fail_with(&mut self, io: std::io::Error, source: Error) -> UploadError {
        self.done = true;
        match &mut self.mode {
            Mode::Held { transfer, .. } => {
                let Some(mut transfer) = transfer.take() else {
                    // Nothing was created yet.
                    return UploadError {
                        source,
                        partial: None,
                    };
                };
                // The backend maps a source error to the same outcome as before: Android drops
                // the object (`partial` `None`), other devices may keep it.
                let result = match transfer.feed(Err(io)).await {
                    Err(result) => result,
                    Ok(()) => transfer.close().await,
                };
                match result {
                    Ok(handle) => UploadError {
                        source,
                        partial: Some(handle),
                    },
                    Err(e) => UploadError {
                        source,
                        partial: e.partial,
                    },
                }
            }
            Mode::Windowed {
                body,
                handle,
                window,
                ..
            } => {
                let handle = *handle;
                if let Some(mut w) = window.take() {
                    let (returned, _) = match w.transfer.feed(Err(io)).await {
                        Err(output) => output,
                        Ok(()) => w.transfer.close().await,
                    };
                    *body = Some(returned);
                }
                let body = body
                    .take()
                    .expect("the body is back once no window is in flight");
                abandon(body, &source).await;
                UploadError {
                    source,
                    partial: Some(handle),
                }
            }
        }
    }

    async fn feed_held(&mut self, chunk: Bytes) -> Result<(), UploadError> {
        let Mode::Held {
            backend,
            start,
            transfer,
            ..
        } = &mut self.mode
        else {
            unreachable!("called for the held-open mode")
        };
        if chunk.is_empty() {
            return Ok(());
        }
        let stop = &self.stop;
        let transfer = transfer.get_or_insert_with(|| start_held(backend, start.take(), stop));
        match transfer.feed(Ok(chunk)).await {
            Ok(()) => Ok(()),
            // The upload ended before it took all the data.
            Err(Ok(_)) => Err(UploadError {
                source: Error::invalid_data("the device finished the upload before its data ended"),
                partial: None,
            }),
            Err(Err(e)) => Err(e),
        }
    }

    async fn feed_windows(&mut self, mut chunk: Bytes) -> Result<(), UploadError> {
        let remaining = self.size - (self.sent - chunk.len() as u64);
        let Mode::Windowed {
            backend,
            body,
            handle,
            window,
            pacer,
        } = &mut self.mode
        else {
            unreachable!("called for the windowed mode")
        };
        let handle = *handle;
        let mut offset_into_rest = 0u64;
        while !chunk.is_empty() {
            if window.is_none() {
                let open = body
                    .take()
                    .expect("no window in flight, so the body is here");
                if open.acknowledged() > 0 {
                    // Let a call that queued for the device during the last window run first.
                    backend.let_queued_calls_in().await;
                }
                let len = pacer.next_window(remaining - offset_into_rest);
                let (tx, rx) = mpsc::channel(0);
                let data: UploadStream<'static> = Box::pin(rx);
                *window = Some(Window {
                    transfer: InFlight {
                        future: open.write_window(len, data),
                        tx,
                    },
                    len,
                    left: u64::from(len),
                    started: Instant::now(),
                });
            }
            let w = window.as_mut().expect("opened above");
            let take = (chunk.len() as u64).min(w.left) as usize;
            let part = chunk.split_to(take);
            offset_into_rest += take as u64;
            if let Err((returned, result)) = w.transfer.feed(Ok(part)).await {
                // The window ended before it took its data: a device error.
                *window = None;
                let source = result.err().unwrap_or_else(|| {
                    Error::invalid_data("the device ended a window before its data")
                });
                abandon(returned, &source).await;
                return Err(UploadError {
                    source,
                    partial: Some(handle),
                });
            }
            w.left -= take as u64;
            if w.left == 0 {
                // Close the window now, so the device is free as soon as this call returns.
                let w = window.take().expect("checked above");
                let (returned, result) = w.transfer.close().await;
                if let Err(source) = result {
                    abandon(returned, &source).await;
                    return Err(UploadError {
                        source,
                        partial: Some(handle),
                    });
                }
                pacer.record(u64::from(w.len), w.started.elapsed());
                *body = Some(returned);
            }
        }
        Ok(())
    }
}

/// Start the held-open transfer, reading its data from a channel.
fn start_held(
    backend: &Arc<dyn MtpBackend>,
    start: Option<(StorageId, Option<ObjectHandle>, NewObjectInfo)>,
    stop: &crate::CancelToken,
) -> InFlight<HeldFuture> {
    let (storage, parent, info) = start.expect("a held-open upload starts once");
    let backend = Arc::clone(backend);
    let stop = stop.clone();
    let (tx, rx) = mpsc::channel(0);
    let future = async move {
        backend
            .upload(storage, parent, info, Box::pin(rx), None, Some(stop))
            .await
    }
    .boxed();
    InFlight { future, tx }
}

/// End a stopped windowed upload: cut the object back to what the device acknowledged and close
/// the edit, unless the session is gone (then the next operation on it does). The caller gets
/// the handle either way, so the object is never deleted for it.
async fn abandon(mut body: Box<dyn UploadBody>, source: &Error) {
    body.keep_on_drop();
    let session_gone = matches!(
        source,
        Error::Timeout | Error::NoAnswerAfterData | Error::Disconnected | Error::DeviceReset
    );
    if !session_gone {
        if let Err(e) = body.abandon().await {
            diag_debug!("upload: ending the stopped upload's edit failed: {:?}", e);
        }
    }
}

/// Upload a stream: [`FileUpload`] fed from `data`, with the progress callback told about each
/// chunk as it's read, and a `Break` stopping the upload as a cancel.
///
/// After the last chunk, a device can take minutes to answer while it stores a big file (a
/// Garmin GPS unit, see `SLOWEST_STORE_BYTES_PER_SEC` in `ptp::session`). The callback then runs
/// every [`ANSWER_POLL`](crate::ptp::ANSWER_POLL) with the full byte count, so a
/// `Break` still cancels. A stream error of kind `Interrupted` is a cancel too, the way a
/// consumer that stops its own stream says so.
pub(crate) async fn upload_stream<'a>(
    backend: Arc<dyn MtpBackend>,
    storage: StorageId,
    parent: Option<ObjectHandle>,
    info: NewObjectInfo,
    mut data: UploadStream<'a>,
    mut progress: Option<ProgressFn<'a>>,
    pacing: UploadPacing,
) -> Result<ObjectHandle, UploadError> {
    let total = info.size;
    let mut upload = FileUpload::start(backend, storage, parent, info, pacing).await?;
    let mut read = 0u64;
    while let Some(chunk) = data.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(e) => {
                let source = if e.kind() == std::io::ErrorKind::Interrupted {
                    Error::Cancelled
                } else {
                    Error::Io {
                        message: e.to_string(),
                    }
                };
                return Err(upload.fail_with(e, source).await);
            }
        };
        if chunk.is_empty() {
            continue;
        }
        read += chunk.len() as u64;
        if let Some(cb) = progress.as_mut() {
            let p = Progress {
                bytes_transferred: read,
                total_bytes: Some(total),
            };
            if let ControlFlow::Break(()) = cb(p) {
                let interrupted = std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled");
                return Err(upload.fail_with(interrupted, Error::Cancelled).await);
            }
        }
        upload.write_chunk(chunk).await?;
    }
    let Some(cb) = progress else {
        return upload.finish().await;
    };
    finish_asking(upload, cb, read).await
}

/// [`FileUpload::finish`], asking `progress` every [`ANSWER_POLL`] whether to go on while the
/// device takes its time to answer. A `Break` ends the wait (the session cancels the
/// transaction), and the upload comes back `Cancelled`. Asked at most until the first `Break`.
///
/// [`ANSWER_POLL`]: crate::ptp::ANSWER_POLL
async fn finish_asking(
    upload: FileUpload,
    mut progress: ProgressFn<'_>,
    read: u64,
) -> Result<ObjectHandle, UploadError> {
    let stop = upload.stop.clone();
    let total = upload.size;
    let mut finish = Box::pin(upload.finish());
    loop {
        let tick = futures_timer::Delay::new(crate::ptp::ANSWER_POLL);
        match futures::future::select(&mut finish, tick).await {
            Either::Left((result, _)) => return result,
            Either::Right(((), _)) => {
                let p = Progress {
                    bytes_transferred: read,
                    total_bytes: Some(total),
                };
                if let ControlFlow::Break(()) = progress(p) {
                    stop.cancel();
                    return finish.await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 24 * 3600;
    /// 2026-11-11T12:00:00Z.
    const NOW: i64 = 1_794_398_400;

    fn utc(secs: i64) -> DateTime {
        DateTime::from_unix_seconds(secs, UtcOffset::UTC).unwrap()
    }

    /// The same instant as Android reports it: zoneless wall-clock time in the phone's zone.
    fn phone_local(secs: i64, offset_minutes: i16) -> DateTime {
        let d = DateTime::from_unix_seconds(secs, UtcOffset::from_minutes(offset_minutes).unwrap())
            .unwrap();
        DateTime { offset: None, ..d }
    }

    #[test]
    fn a_date_near_now_is_no_probe() {
        assert!(!is_date_probe(&utc(NOW), NOW));
        assert!(!is_date_probe(&utc(NOW - 2 * DAY), NOW));
        assert!(!is_date_probe(&phone_local(NOW, 14 * 60), NOW));
        assert!(is_date_probe(&utc(NOW - 4 * DAY), NOW));
        assert!(is_date_probe(&utc(NOW + 4 * DAY), NOW));
    }

    #[test]
    fn a_kept_date_reads_as_kept_in_any_phone_zone() {
        let sent = utc(NOW - 365 * DAY);
        for offset in [-12 * 60, -5 * 60, 0, 60, 330, 14 * 60] {
            let reported = phone_local(NOW - 365 * DAY, offset);
            assert_eq!(
                judge_dates(&sent, Some(&reported), NOW),
                DatesVerdict::Kept,
                "{offset}"
            );
        }
    }

    #[test]
    fn a_date_set_to_the_upload_time_reads_as_dropped_in_any_phone_zone() {
        let sent = utc(NOW - 365 * DAY);
        for offset in [-12 * 60, 0, 60, 14 * 60] {
            // A few seconds after "now", as the upload ends.
            let reported = phone_local(NOW + 5, offset);
            assert_eq!(
                judge_dates(&sent, Some(&reported), NOW),
                DatesVerdict::Dropped,
                "{offset}"
            );
        }
    }

    #[test]
    fn anything_else_cant_tell() {
        let sent = utc(NOW - 365 * DAY);
        assert_eq!(judge_dates(&sent, None, NOW), DatesVerdict::CantTell);
        // A phone whose clock fell back to 1970.
        let reported = utc(0);
        assert_eq!(
            judge_dates(&sent, Some(&reported), NOW),
            DatesVerdict::CantTell
        );
    }

    #[test]
    fn the_first_verdict_sticks() {
        let dates = UploadDates::default();
        assert_eq!(dates.get(), DatesVerdict::Unknown);
        dates.set(DatesVerdict::Dropped);
        dates.set(DatesVerdict::Kept);
        assert_eq!(dates.get(), DatesVerdict::Dropped);
    }

    #[test]
    fn one_caller_probes_windows_and_its_answer_sticks() {
        let dates = UploadDates::default();
        assert_eq!(dates.windowed(), DatesVerdict::Unknown);
        assert!(dates.begin_windowed_probe());
        assert!(
            !dates.begin_windowed_probe(),
            "a second upload doesn't probe too"
        );
        assert_eq!(
            dates.windowed(),
            DatesVerdict::Unknown,
            "still unknown while probing"
        );
        dates.set_windowed(DatesVerdict::Kept);
        dates.set_windowed(DatesVerdict::Dropped);
        assert_eq!(dates.windowed(), DatesVerdict::Kept);
        assert!(!dates.begin_windowed_probe());
        assert_eq!(
            dates.get(),
            DatesVerdict::Unknown,
            "the held-open verdict is separate"
        );
    }

    #[test]
    fn the_default_keeps_dates_with_two_second_windows() {
        assert_eq!(
            UploadPacing::default(),
            UploadPacing::KeepDates(DEFAULT_UPLOAD_WINDOW_TIME)
        );
    }
}
