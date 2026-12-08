//! Backend-neutral error type for the high-level [`crate::mtp`] API.
//!
//! [`enum@Error`] is deliberately free of any single backend's vocabulary. The PTP-over-USB backend
//! maps device response codes and USB faults into it; the Windows WPD backend maps `HRESULT`s into
//! the same variants. Consumers switch on these neutral cases instead of on a backend's protocol
//! codes. Low-level / camera users who need the raw PTP response codes use the [`crate::ptp`] layer,
//! which keeps its detailed error type.

use crate::mtp::ObjectHandle;
use crate::ptp::ResponseCode;
use thiserror::Error;

/// The error type for high-level [`crate::mtp`] operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// The object or storage was not found (or never existed).
    #[error("not found")]
    NotFound,

    /// A previously-valid handle is no longer valid because the device re-keyed it.
    ///
    /// Notably Android's MediaProvider re-keys object IDs across a media rescan, so a cached handle
    /// can be silently invalidated. The fix is to re-list the parent, re-resolve, and retry once —
    /// not to treat it as a hard not-found. See `docs/device-quirks.md`.
    #[error("stale object handle (device re-keyed it; re-list and retry)")]
    StaleHandle,

    /// The operation was refused: read-only storage, write-protected object, or denied access.
    #[error("access denied")]
    AccessDenied,

    /// Another process holds the device exclusively (e.g. `ptpcamerad` on macOS, or a busy claim).
    ///
    /// Use this to guide users to close the conflicting app.
    #[error("device is held exclusively by another process")]
    ExclusiveAccess,

    /// The OS denied permission to open the device.
    ///
    /// Distinct from [`Error::ExclusiveAccess`]: nothing else holds the device — this user/process
    /// lacks permission to access it (most often missing Linux `udev` rules). Guide the user to fix
    /// device permissions rather than to close another app.
    #[error("permission denied accessing the device")]
    PermissionDenied,

    /// The device does not support this operation.
    #[error("operation not supported by this device")]
    Unsupported,

    /// The device is temporarily busy; retrying may succeed.
    #[error("device busy")]
    Busy,

    /// The target storage is full.
    #[error("storage full")]
    StorageFull,

    /// The operation was cancelled (via a `CancelToken` or a stream cancel/drop).
    #[error("operation cancelled")]
    Cancelled,

    /// The device was disconnected or stopped responding.
    #[error("device disconnected")]
    Disconnected,

    /// A transfer cancel wedged the device, so the library reset it in software
    /// to recover. The current session is gone; reopen the device and continue.
    ///
    /// Distinct from [`Disconnected`](Self::Disconnected): the device is still
    /// present and reopenable with no physical replug. Cancelling or abandoning
    /// an in-flight read triggers it on Android devices (issue #18), at any
    /// transfer size; prefer windowed pacing (the default for `Storage::download`),
    /// whose wedge is the recoverable one. Recover with quiet, idle-spaced reopens; see
    /// [`MtpDevice::reset_by_serial`](crate::mtp::MtpDevice::reset_by_serial).
    ///
    /// **Don't treat this as the only wedge signature.** A Samsung reports it; a
    /// Pixel wedges the same way but the next operation simply hangs with no
    /// error at all (verified on a Pixel 9 Pro XL, macOS/nusb, 2026-07-20), so a
    /// consumer needs a timeout around operations too, not just this match. See
    /// `docs/notes/android-wedges-and-the-reset-kill-switch.md`.
    #[error("device was reset to recover from a wedged cancel; reopen to continue")]
    DeviceReset,

    /// The operation timed out.
    #[error("operation timed out")]
    Timeout,

    /// No matching device was found.
    #[error("no device found")]
    NoDevice,

    /// A file or folder name is too long for MTP.
    ///
    /// MTP names hold at most [`MAX_NAME_UNITS`](crate::mtp::MAX_NAME_UNITS) (254) UTF-16 code
    /// units; an emoji takes two. Raised by `upload`, `create_folder`, and `rename` before
    /// anything is sent, so nothing was created or changed and the session stays usable.
    #[error("name is {units} UTF-16 code units long; MTP names hold at most 254")]
    NameTooLong {
        /// The name's length in UTF-16 code units.
        units: usize,
    },

    /// Data received from the device couldn't be interpreted.
    #[error("invalid data: {message}")]
    InvalidData {
        /// What was invalid.
        message: String,
    },

    /// An I/O error not covered by a more specific variant.
    #[error("I/O error: {message}")]
    Io {
        /// The underlying message.
        message: String,
    },

    /// A backend error without a more specific neutral mapping.
    ///
    /// `detail` carries backend-specific text (a PTP response code, an `HRESULT`) for diagnostics
    /// only — don't pattern-match on its contents.
    #[error("device error: {detail}")]
    Other {
        /// Backend-specific diagnostic text.
        detail: String,
    },

    // New variants go at the end: inserting one shifts the discriminants of those after it,
    // which `just semver` reports as a break.
    /// The destination folder already holds an object with this name.
    ///
    /// Raised by [`Storage::copy_object`](crate::mtp::Storage::copy_object) before anything is
    /// sent, so nothing on the device changed. The name match ignores letter case, because
    /// Android's shared storage does. Copy into a different folder, or delete or rename the
    /// existing object first.
    ///
    /// Why the library refuses rather than letting the device decide: Android answers such a copy
    /// with OK and a bogus handle, and writes the source over the existing file without truncating
    /// it (issue #59, `docs/device-quirks.md`).
    #[error("an object with that name already exists in the destination folder")]
    AlreadyExists,

    /// The device took every byte of an upload, then didn't answer within the deadline set
    /// with [`MtpDeviceBuilder::answer_wait`](crate::mtp::MtpDeviceBuilder::answer_wait). The
    /// default, [`AnswerWait::WhileConnected`](crate::mtp::AnswerWait::WhileConnected), has no
    /// deadline, so you only see this with one you chose.
    ///
    /// A device answers an upload once it has stored the file, so this one is stuck storing
    /// it. Unlike [`Timeout`](Self::Timeout), uploading again isn't a cure (it ends the same
    /// way), so it isn't [retryable](Self::is_retryable). Whether the device kept the object
    /// is unknown: [`UploadError::partial`] carries its handle. On Android the answer is still
    /// owed, so the next operation waits for it first, under the same deadline; elsewhere the
    /// next operation cancels the transaction, after which a device usually drops the object.
    #[error("the device took all the data but didn't answer in time")]
    NoAnswerAfterData,

    /// The device took a copy, move, or delete, then didn't answer within the deadline set with
    /// [`MtpDeviceBuilder::answer_wait`](crate::mtp::MtpDeviceBuilder::answer_wait). The
    /// default, [`AnswerWait::WhileConnected`](crate::mtp::AnswerWait::WhileConnected), has no
    /// deadline, so you only see this with one you chose.
    ///
    /// The device may still be working: an Android phone copies a whole file or folder before
    /// it answers, and nothing can stop it. Until the answer arrives, the next operation on an
    /// Android device first waits for it (under the same deadline) and fails like this again if
    /// it doesn't come; on other devices it cancels the transaction. Not
    /// [retryable](Self::is_retryable): a retry would queue a second copy behind the first.
    #[error("the device took the command but didn't answer in time")]
    NoAnswer,
}

impl Error {
    /// Create an [`Error::InvalidData`] with a message.
    #[must_use]
    pub fn invalid_data(message: impl Into<String>) -> Self {
        Error::InvalidData {
            message: message.into(),
        }
    }

    /// Whether retrying the operation might succeed (transient failures).
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        matches!(self, Error::Busy | Error::Timeout)
    }

    /// Whether the device is gone and this handle is dead.
    ///
    /// The check a long-lived consumer makes most: a daemon tears down the device's mount, a file
    /// manager drops it from the sidebar. Pairs naturally with
    /// [`HotplugEvent::Left`](crate::mtp::HotplugEvent::Left) as the other way to learn the same
    /// thing.
    ///
    /// Deliberately **false** for [`Error::DeviceReset`], which is easy to lump in and shouldn't be:
    /// there the device is still plugged in and reopenable with no replug, and only the session
    /// died. Treating it as a disconnect throws away a device that's sitting right there. Reopen
    /// after a quiet pause instead (see [`Error::DeviceReset`]).
    #[must_use]
    pub fn is_disconnected(&self) -> bool {
        matches!(self, Error::Disconnected)
    }

    /// Whether another process holds the device exclusively.
    ///
    /// Applications can use this to guide users to close the conflicting app (for example, query
    /// IORegistry for `UsbExclusiveOwner` on macOS).
    #[must_use]
    pub fn is_exclusive_access(&self) -> bool {
        matches!(self, Error::ExclusiveAccess)
    }

    /// Whether the OS denied permission to access the device (e.g. missing Linux `udev` rules).
    ///
    /// Distinct from [`is_exclusive_access`](Self::is_exclusive_access): the remedy is to fix
    /// device permissions, not to close a conflicting app.
    #[must_use]
    pub fn is_permission_denied(&self) -> bool {
        matches!(self, Error::PermissionDenied)
    }

    /// Whether this is the Android "re-key" case where re-listing the parent and retrying once is
    /// the correct recovery (rather than treating it as not-found).
    #[must_use]
    pub fn is_stale_handle(&self) -> bool {
        matches!(self, Error::StaleHandle)
    }
}

impl From<crate::error::PtpError> for Error {
    fn from(e: crate::error::PtpError) -> Self {
        use crate::error::PtpError as Low;
        use nusb::ErrorKind as Usb;
        match e {
            Low::Protocol { code, .. } => map_response_code(code),
            // Classify USB faults by nusb's typed ErrorKind, not by message text. `Busy` covers both
            // macOS `kIOReturnExclusiveAccess` and Linux `EBUSY` (the device is held by another app
            // or driver); `EACCES` (missing udev permission) is the distinct `PermissionDenied`.
            Low::Usb(usb) => match usb.kind() {
                Usb::Busy => Error::ExclusiveAccess,
                Usb::PermissionDenied => Error::PermissionDenied,
                Usb::Disconnected | Usb::NotFound => Error::Disconnected,
                Usb::Unsupported => Error::Unsupported,
                _ => Error::Io {
                    message: usb.to_string(),
                },
            },
            Low::Io(io) => match io.kind() {
                std::io::ErrorKind::PermissionDenied => Error::PermissionDenied,
                _ => Error::Io {
                    message: io.to_string(),
                },
            },
            Low::InvalidData { message } => Error::InvalidData { message },
            Low::Timeout => Error::Timeout,
            Low::Disconnected => Error::Disconnected,
            Low::SessionNotOpen => Error::Disconnected,
            Low::NoDevice => Error::NoDevice,
            Low::Cancelled => Error::Cancelled,
            Low::DeviceReset => Error::DeviceReset,
            Low::NoAnswerAfterData => Error::NoAnswerAfterData,
            Low::NoAnswer => Error::NoAnswer,
            // The neutral API only ever sends names, so a too-long string is a too-long name.
            Low::StringTooLong { units } => Error::NameTooLong { units },
        }
    }
}

/// The longest file or folder name MTP can carry, in UTF-16 code units.
///
/// An MTP string's length byte counts the null terminator too, so 254 units is the cap (see
/// [`crate::ptp::MAX_STRING_UNITS`]). Count with `name.encode_utf16().count()`: an emoji or other
/// character outside the Basic Multilingual Plane takes two units.
pub const MAX_NAME_UNITS: usize = crate::ptp::MAX_STRING_UNITS;

/// Refuse a name MTP can't carry, before any backend sees it.
///
/// Checked in the [`Storage`](crate::mtp::Storage) façade so every backend refuses the same names
/// with the same [`Error::NameTooLong`]: the WPD backend's Windows driver speaks the same wire
/// format underneath, and the USB backend's `pack_string` would refuse it anyway, one layer down.
pub(crate) fn check_name_length(name: &str) -> Result<(), Error> {
    let units = name.encode_utf16().count();
    if units > MAX_NAME_UNITS {
        return Err(Error::NameTooLong { units });
    }
    Ok(())
}

/// Map a PTP response code to a neutral [`enum@Error`]. The WPD backend uses it too, for the MTP
/// response codes Windows passes through as `HRESULT`s.
pub(crate) fn map_response_code(code: ResponseCode) -> Error {
    match code {
        // A previously-valid handle/parent going invalid is the Android re-key case (recoverable),
        // not a hard not-found. Callers re-list the parent and retry once.
        ResponseCode::InvalidObjectHandle | ResponseCode::InvalidParentObject => Error::StaleHandle,
        ResponseCode::InvalidStorageId => Error::NotFound,
        ResponseCode::StoreReadOnly
        | ResponseCode::ObjectWriteProtected
        | ResponseCode::AccessDenied => Error::AccessDenied,
        ResponseCode::StoreFull | ResponseCode::ObjectTooLarge => Error::StorageFull,
        ResponseCode::DeviceBusy => Error::Busy,
        ResponseCode::OperationNotSupported | ResponseCode::ParameterNotSupported => {
            Error::Unsupported
        }
        ResponseCode::TransactionCancelled => Error::Cancelled,
        ResponseCode::SessionNotOpen => Error::Disconnected,
        other => Error::Other {
            detail: format!("{other:?}"),
        },
    }
}

/// Error from a high-level upload, carrying the handle of the object the device created during the
/// first phase before the data phase failed.
///
/// Uploads are two-phase: the object is created (returning a handle), then the bytes are streamed.
/// If the data phase fails or is cancelled, the device may keep a partial (empty or truncated)
/// object. This surfaces that handle so the caller owns the cleanup-or-resume decision; the library
/// never auto-deletes it. (Devices and backends differ: Android removes the object itself when an
/// upload is cancelled or its source fails, and the WPD backend commits atomically, so `partial` is
/// `None` in both cases.)
///
/// [`From<UploadError> for Error`] keeps `?` ergonomic; callers drop [`partial`](Self::partial)
/// unless they match on `UploadError` explicitly.
#[derive(Debug, Error)]
#[error("{source}")]
#[non_exhaustive]
pub struct UploadError {
    /// The underlying failure.
    #[source]
    pub source: Error,
    /// The handle of the partially-written object the device may still hold, if any.
    pub partial: Option<ObjectHandle>,
}

impl From<UploadError> for Error {
    fn from(e: UploadError) -> Self {
        e.source
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_disconnected_covers_only_a_device_that_is_actually_gone() {
        assert!(Error::Disconnected.is_disconnected());

        // The distinction that makes the predicate worth having: after a wedged-cancel
        // recovery the device is still plugged in and reopenable, so a consumer must NOT
        // tear down its mount or drop the device from its list. Only the session died.
        assert!(!Error::DeviceReset.is_disconnected());

        assert!(!Error::Busy.is_disconnected());
        assert!(!Error::Timeout.is_disconnected());
    }

    #[test]
    fn no_answer_after_data_is_final_where_a_timeout_is_retryable() {
        // A resend of a file the device already took ends the same way (Cmdr ERR-K5BBD).
        assert!(Error::Timeout.is_retryable());
        assert!(!Error::NoAnswerAfterData.is_retryable());
        assert!(!crate::PtpError::NoAnswerAfterData.is_retryable());
        assert!(matches!(
            Error::from(crate::PtpError::NoAnswerAfterData),
            Error::NoAnswerAfterData
        ));
        // A retry of a copy would queue a second copy behind the one still running (#79).
        assert!(!Error::NoAnswer.is_retryable());
        assert!(!crate::PtpError::NoAnswer.is_retryable());
        assert!(matches!(
            Error::from(crate::PtpError::NoAnswer),
            Error::NoAnswer
        ));
    }
}
