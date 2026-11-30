//! PTP session management.
//!
//! This module provides session-level operations for MTP/PTP communication.
//! A session maintains the connection state and serializes concurrent operations.

mod lock;
mod operations;
mod properties;
mod streaming;

pub use streaming::{receive_stream_to_stream, ReceiveStream};

use crate::ptp::{
    container_type, pack_u16, pack_u32, unpack_u32, CommandContainer, ContainerType, DataContainer,
    ObjectHandle, OperationCode, ResponseCode, ResponseContainer, SessionId, TransactionId,
};
use crate::transport::Transport;
use crate::CancelToken;
use crate::PtpError as Error;
pub(crate) use lock::CallGuard;
use lock::OperationLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// The slowest a device may write a file away once it has all the bytes, before the host gives
/// up on its answer: the rate the wait after a data phase grows by (see [`answer_deadline`]).
///
/// A device answers a `SendObject` only once it has stored the file. A phone does that as the
/// bytes come in, so it answers at once. A Garmin Edge 850 took a 3.6 GB file's bytes in about
/// 270 s, and the upload then timed out 35 s after the last of them moved, twice (the user
/// cancelled a third run); a 151 MB file did the same three times after that (macOS/nusb, Cmdr
/// 0.62.0 reports ERR-K5BBD
/// and ERR-2QTNG, 2026-12-01; read from the app's log, which can't tell a late answer from a
/// stalled last transfer). The next operation's recovery then cancelled the transaction, and the
/// device had dropped the file. 4 MiB/s is well under what any USB 2 storage writes, so a device
/// that's working answers inside the deadline; one that doesn't is stuck, and a cancel ends the
/// wait sooner.
pub(crate) const SLOWEST_STORE_BYTES_PER_SEC: u64 = 4 * 1024 * 1024;

/// How often a wait for a late answer checks for a cancel.
pub(crate) const ANSWER_POLL: Duration = Duration::from_secs(1);

/// How long a device may take to answer a data phase of `data_len` bytes once the last of them
/// went out: the transport's own timeout, plus time to store `data_len` bytes at
/// [`SLOWEST_STORE_BYTES_PER_SEC`]. 3.6 GB comes to about 14 minutes over the base.
pub(crate) fn answer_deadline(bulk_timeout: Duration, data_len: u64) -> Duration {
    let store_ms = data_len.saturating_mul(1000) / SLOWEST_STORE_BYTES_PER_SEC;
    bulk_timeout.saturating_add(Duration::from_millis(store_ms))
}

/// How long a session waits for an answer the device gives only once it's done: after an
/// upload's data, and for a copy, move, or delete it carries out on its side. The neutral
/// `mtp::AnswerWait` maps onto this; `ptp` can't name the `mtp` type.
///
/// No progress shows on the wire during such a wait: the bulk pipe is silent until the answer,
/// and an Android phone's MTP server, busy in the copy, doesn't even serve control requests
/// (AOSP `MtpFfsHandle` reads them only in its I/O wait). So the only signals are the answer and
/// a disconnect (#79).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AnswerPolicy {
    /// No deadline: the wait ends on the answer, a disconnect, or the caller dropping it.
    WhileConnected,
    /// At most this long, from the command (or, after a data phase, from its last byte).
    Within(Duration),
    /// After a data phase, [`answer_deadline`] for its size. Without one, no deadline.
    ScaledBySize,
    /// A plain `ptp::` session: [`answer_deadline`] after a data phase, the transport's timeout
    /// otherwise, and an abandoned wait recovers by draining the pipe, as before #79.
    PtpDefault,
}

/// How long [`PtpSession::receive_response_waiting`] waits for an answer, and what stops it.
#[derive(Clone, Copy)]
pub(crate) struct LateAnswer<'a> {
    /// The whole wait, from the first read. `None` waits until the answer or a disconnect.
    pub(crate) deadline: Option<Duration>,
    /// Ends the wait early with `Cancelled`, checked every [`ANSWER_POLL`].
    pub(crate) cancel: Option<&'a CancelToken>,
    /// Whether a data phase came before: picks the error a missed deadline returns.
    pub(crate) after_data: bool,
}

impl LateAnswer<'_> {
    fn missed(&self) -> Error {
        if self.after_data {
            // Not `Timeout`: the data arrived, so a caller that retries timeouts would resend
            // it all to a device that's stuck (Cmdr ERR-K5BBD).
            Error::NoAnswerAfterData
        } else {
            Error::NoAnswer
        }
    }
}

/// Container header size in bytes.
pub(crate) const HEADER_SIZE: usize = 12;

/// Idle timeout for the bulk-pipe drain performed during desync recovery.
/// Matches [`DEFAULT_CANCEL_TIMEOUT`](crate::mtp::DEFAULT_CANCEL_TIMEOUT) (the
/// value libmtp and Windows use); defined here so the `ptp` layer doesn't
/// depend on the higher-level `mtp` module.
const RECOVERY_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(300);

/// Idle timeout for the drain `open` runs when a dead process left a transfer in the pipe.
const OPEN_DRAIN_IDLE_TIMEOUT: std::time::Duration = RECOVERY_DRAIN_TIMEOUT;

/// Cap on that drain. A killed windowed download leaves at most one window (8 MiB by default),
/// which drains in well under a second. A killed held-open download of a multi-GB file can leave
/// more than this clears, and the open then fails as before.
const OPEN_DRAIN_MAX_DURATION: std::time::Duration = std::time::Duration::from_secs(30);

/// How many late replies to earlier transactions one operation skips before it gives up.
pub(crate) const MAX_STALE_REPLIES: u32 = 4;

/// Whether a reply carries the ID of a transaction before `expected`, so it's a late reply to
/// an operation that already gave up on it, and the operation waiting now should skip it and
/// read again (libgphoto2 does the same, "suspecting old reply" in `ptp_transaction_new`).
///
/// Seen on a Xiaomi POCO X6 Pro (#43): it refuses CLASS_CANCEL, and the cancelled download's
/// closing reply arrived after the drain stopped waiting, so the next listing read "got 118"
/// where it expected 119. Each following command then read its predecessor's leftovers.
///
/// Only *earlier* IDs count. A reply from a later transaction is a real desync and still fails.
/// The counter wraps from 0xFFFFFFFF to 1, hence the wrapping distance.
pub(crate) fn is_stale_reply(got: u32, expected: u32) -> bool {
    let behind = expected.wrapping_sub(got);
    behind != 0 && behind < 0x8000_0000
}

/// Whether `operation` may skip a stale reply. A Leica answers `CloseSession` with ID 0
/// (libgphoto2 again), so skipping there would wait for a reply that never comes.
pub(crate) fn may_skip_stale_reply(operation: OperationCode, skipped: u32) -> bool {
    operation != OperationCode::CloseSession && skipped < MAX_STALE_REPLIES
}

pub(crate) fn transaction_mismatch(expected: u32, got: u32) -> Error {
    Error::invalid_data(format!(
        "Transaction ID mismatch: expected {expected}, got {got}"
    ))
}

/// Shared state that tracks whether the bulk IN pipe may hold an undrained
/// response from a transaction that was abandoned mid-flight.
///
/// MTP/PTP is a strictly serial request→(data)→response protocol over one
/// pair of bulk endpoints. If an operation sends its command but its future
/// is dropped (a superseded listing, a cancelled task, a timeout that races
/// the future) or it returns early before reading the response, the device's
/// reply stays in the pipe. Every later operation then reads the *previous*
/// transaction's reply, so the transaction-ID stream is permanently off by
/// one ("Transaction ID mismatch: expected N, got N-1") and the session is
/// dead until reset.
///
/// `Drop` can't run an async drain (this crate is runtime-agnostic), so
/// recovery is lazy: a dropped/early-exited operation flags the state here,
/// and the next operation drains the pipe under the operation lock before it
/// sends, healing the desync transparently. Shared via `Arc` so a
/// [`ReceiveStream`] dropped mid-download can flag it too.
#[derive(Debug, Default)]
pub(crate) struct RecoveryState {
    /// Whether the pipe needs draining before the next operation.
    needed: AtomicBool,
    /// The transaction ID that was in flight when the pipe was poisoned,
    /// passed to `cancel_transfer` so the drain targets the right transaction.
    poisoned_tx_id: AtomicU32,
    /// Whether that transaction stopped inside its data-out phase, so the device may still be
    /// reading bulk OUT as data (see [`Transport::end_send_phase`]).
    send_open: AtomicBool,
    /// Whether that transaction stopped while waiting for an answer the device gives only once
    /// it's done (see [`Owed`]), so recovery waits for it rather than draining.
    owed: AtomicBool,
    /// The owed answer's deadline in milliseconds, [`NO_DEADLINE`] for none.
    owed_deadline_ms: AtomicU64,
    /// Whether the owed answer follows a data phase (picks the error a missed deadline returns).
    owed_after_data: AtomicBool,
}

/// [`RecoveryState::owed_deadline_ms`] for a wait with no deadline.
const NO_DEADLINE: u64 = u64::MAX;

/// An answer a device still owes for a transaction nobody waits on anymore: a copy, move, or
/// delete it carries out before answering, or an upload it stores before answering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Owed {
    deadline: Option<Duration>,
    after_data: bool,
}

/// What [`RecoveryState::take`] found pending.
#[derive(Debug, Clone, Copy)]
struct Pending {
    tx_id: u32,
    send_open: bool,
    owed: Option<Owed>,
}

impl RecoveryState {
    /// Flag the pipe as needing a drain before the next operation, recording
    /// the transaction ID that was in flight.
    fn flag(&self, tx_id: u32) {
        self.flag_with(tx_id, false);
    }

    fn flag_with(&self, tx_id: u32, send_open: bool) {
        self.poisoned_tx_id.store(tx_id, Ordering::SeqCst);
        self.send_open.store(send_open, Ordering::SeqCst);
        self.owed.store(false, Ordering::SeqCst);
        self.needed.store(true, Ordering::SeqCst);
    }

    /// Flag that the device still owes `tx_id`'s answer: the next operation waits for it.
    fn flag_owed(&self, tx_id: u32, owed: Owed) {
        self.poisoned_tx_id.store(tx_id, Ordering::SeqCst);
        self.send_open.store(false, Ordering::SeqCst);
        let ms = owed.deadline.map_or(NO_DEADLINE, |d| {
            u64::try_from(d.as_millis()).unwrap_or(NO_DEADLINE - 1)
        });
        self.owed_deadline_ms.store(ms, Ordering::SeqCst);
        self.owed_after_data
            .store(owed.after_data, Ordering::SeqCst);
        self.owed.store(true, Ordering::SeqCst);
        self.needed.store(true, Ordering::SeqCst);
    }

    /// If recovery is pending, clear the flag and return what's pending. Callers hold the
    /// operation lock, so this is race-free.
    fn take(&self) -> Option<Pending> {
        if !self.needed.swap(false, Ordering::SeqCst) {
            return None;
        }
        let owed = self.owed.load(Ordering::SeqCst).then(|| {
            let ms = self.owed_deadline_ms.load(Ordering::SeqCst);
            Owed {
                deadline: (ms != NO_DEADLINE).then(|| Duration::from_millis(ms)),
                after_data: self.owed_after_data.load(Ordering::SeqCst),
            }
        });
        Some(Pending {
            tx_id: self.poisoned_tx_id.load(Ordering::SeqCst),
            send_open: self.send_open.load(Ordering::SeqCst),
            owed,
        })
    }

    /// Whether a drain is currently pending.
    fn is_needed(&self) -> bool {
        self.needed.load(Ordering::SeqCst)
    }
}

/// An edit to end before the next operation (see [`PtpSession::defer_edit_close`]).
#[derive(Debug, Clone, Copy)]
struct DeferredEditClose {
    handle: ObjectHandle,
    /// Bytes to truncate the object to first.
    keep: u64,
    /// Delete the object afterwards: nobody holds its handle.
    delete: bool,
}

/// RAII guard armed around an operation's command→response cycle. While armed,
/// dropping it (the operation's future was cancelled, or it returned early via
/// `?` before the response was fully drained and verified) flags the session
/// for recovery. A clean completion calls [`disarm`](Self::disarm) first.
struct TransactionScope<'a> {
    recovery: &'a RecoveryState,
    tx_id: u32,
    armed: bool,
    sending: bool,
    owed: Option<Owed>,
}

impl<'a> TransactionScope<'a> {
    fn arm(recovery: &'a RecoveryState, tx_id: u32) -> Self {
        Self {
            recovery,
            tx_id,
            armed: true,
            sending: false,
            owed: None,
        }
    }

    /// Mark the data-out phase as open (the command that expects it went out) or closed (all
    /// of it went out). An exit while it's open makes recovery end it first.
    fn set_sending(&mut self, sending: bool) {
        self.sending = sending;
    }

    /// From here on, the device owes an answer it gives only once it's done, so an exit makes
    /// the next operation wait for it rather than drain the pipe. `None` keeps the drain.
    fn set_owed(&mut self, owed: Option<Owed>) {
        self.owed = owed;
    }

    /// Mark the transaction as cleanly completed (response fully drained and
    /// transaction ID verified), so dropping the guard won't flag recovery.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TransactionScope<'_> {
    fn drop(&mut self) {
        if self.armed {
            match self.owed {
                Some(owed) => self.recovery.flag_owed(self.tx_id, owed),
                None => self.recovery.flag_with(self.tx_id, self.sending),
            }
        }
    }
}

/// A PTP session with a device.
///
/// PtpSession manages the lifecycle of a PTP/MTP session, including:
/// - Opening and closing sessions
/// - Transaction ID management
/// - Serializing concurrent operations (MTP only allows one operation at a time)
/// - Executing operations and receiving responses
///
/// # Example
///
/// ```rust,no_run
/// use mtp_rs::ptp::PtpDevice;
///
/// # async fn example() -> Result<(), mtp_rs::Error> {
/// let device = PtpDevice::open_first().await?;
/// let session = device.open_session().await?;
///
/// // Get device info
/// let device_info = session.get_device_info().await?;
///
/// // Get storage IDs
/// let storage_ids = session.get_storage_ids().await?;
///
/// // Close the session when done
/// session.close().await?;
/// # Ok(())
/// # }
/// ```
pub struct PtpSession {
    /// The transport layer for USB communication.
    pub(crate) transport: Arc<dyn Transport>,
    /// The session ID assigned to this session.
    session_id: SessionId,
    /// Atomic counter for generating transaction IDs.
    transaction_id: AtomicU32,
    /// Serializes operations (MTP only allows one operation at a time); see [`OperationLock`].
    /// Wrapped in Arc so it can be shared with ReceiveStream.
    pub(crate) operation_lock: Arc<OperationLock>,
    /// Whether to send data container headers separately from payloads.
    /// Some devices require the 12-byte PTP header and data payload to arrive
    /// as separate USB bulk transfers.
    split_header_data: AtomicBool,
    /// Tracks whether the bulk pipe needs draining before the next operation
    /// because a prior transaction was abandoned mid-flight. Shared via `Arc`
    /// with [`ReceiveStream`] so a dropped download flags it too.
    recovery: Arc<RecoveryState>,
    /// Edits (handle, bytes to keep) to end before the next operation; see
    /// [`defer_edit_close`](Self::defer_edit_close).
    deferred_edit_closes: std::sync::Mutex<Vec<DeferredEditClose>>,
    /// Whether `deferred_edit_closes` has anything, so the check costs one load per operation.
    edits_deferred: AtomicBool,
    /// How long to wait for an answer the device gives only once it's done, and whether an
    /// abandoned wait leaves it owed; see [`set_answer_policy`](Self::set_answer_policy).
    /// `UsbBackend` sets it at open.
    answer_policy: std::sync::Mutex<(AnswerPolicy, bool)>,
}

impl PtpSession {
    /// Create a new session (internal, use open() to start session).
    fn new(transport: Arc<dyn Transport>, session_id: SessionId) -> Self {
        Self {
            transport,
            session_id,
            transaction_id: AtomicU32::new(TransactionId::FIRST.0),
            operation_lock: Arc::new(OperationLock::default()),
            split_header_data: AtomicBool::new(false),
            recovery: Arc::new(RecoveryState::default()),
            deferred_edit_closes: std::sync::Mutex::new(Vec::new()),
            edits_deferred: AtomicBool::new(false),
            answer_policy: std::sync::Mutex::new((AnswerPolicy::PtpDefault, false)),
        }
    }

    /// Set how long to wait for an answer the device gives only once it's done (see
    /// [`AnswerPolicy`]), and whether a wait that's abandoned leaves the answer owed.
    ///
    /// `wait_owed_answers` is for a device nothing can stop (Android: it gets no CLASS_CANCEL,
    /// #54, and its server wouldn't read one mid-copy anyway): the next operation waits for the
    /// answer. Anywhere else, the next operation's recovery cancels the transaction, which stops
    /// a camera or a GPS unit for real.
    pub(crate) fn set_answer_policy(&self, policy: AnswerPolicy, wait_owed_answers: bool) {
        *self.answer_policy.lock().unwrap() = (policy, wait_owed_answers);
    }

    fn answer_policy(&self) -> (AnswerPolicy, bool) {
        *self.answer_policy.lock().unwrap()
    }

    /// The answer a transaction waits for once its command (and `data_len` bytes of data, if it
    /// has a data phase) went out, and what recovery owes it if the wait is abandoned. `None`
    /// for the owed part means the plain drain ([`AnswerPolicy::PtpDefault`]).
    fn late_answer<'a>(
        &self,
        data_len: Option<u64>,
        cancel: Option<&'a CancelToken>,
    ) -> (LateAnswer<'a>, Option<Owed>) {
        let bulk = self.transport.bulk_timeout();
        let (policy, wait_owed_answers) = self.answer_policy();
        let deadline = match policy {
            AnswerPolicy::WhileConnected => None,
            AnswerPolicy::Within(d) => Some(d),
            AnswerPolicy::ScaledBySize => data_len.map(|n| answer_deadline(bulk, n)),
            AnswerPolicy::PtpDefault => Some(answer_deadline(bulk, data_len.unwrap_or(0))),
        };
        let after_data = data_len.is_some();
        let owed = (wait_owed_answers && policy != AnswerPolicy::PtpDefault).then_some(Owed {
            deadline,
            after_data,
        });
        (
            LateAnswer {
                deadline,
                cancel,
                after_data,
            },
            owed,
        )
    }

    /// Whether the bulk pipe is currently flagged for a drain before the next
    /// operation (a prior transaction was abandoned mid-flight). The next
    /// operation heals this transparently.
    #[must_use]
    pub fn needs_recovery(&self) -> bool {
        self.recovery.is_needed()
    }

    /// Enable or disable split header/data mode for sending data containers.
    ///
    /// When enabled, the 12-byte PTP container header and payload are sent as
    /// separate USB bulk transfers in [`execute_with_send`](Self::execute_with_send).
    /// Required by some devices that don't handle a combined header+data
    /// bulk transfer.
    pub fn set_split_header_data(&self, split: bool) {
        self.split_header_data.store(split, Ordering::Relaxed);
    }

    /// Whether split header/data mode is currently enabled.
    #[must_use]
    pub fn is_split_header_data(&self) -> bool {
        self.split_header_data.load(Ordering::Relaxed)
    }

    /// Open a new session with the device.
    ///
    /// This sends an OpenSession command to the device and establishes a session
    /// with the given session ID.
    ///
    /// # Arguments
    ///
    /// * `transport` - The transport layer for USB communication
    /// * `session_id` - The session ID to use (typically 1)
    ///
    /// # Errors
    ///
    /// Returns an error if the device rejects the session or communication fails.
    ///
    /// Needs the `unstable-raw` feature and is exempt from SemVer, since it takes a raw transport.
    /// To open a session on a USB device, use [`PtpDevice`](crate::ptp::PtpDevice).
    #[cfg(feature = "unstable-raw")]
    pub async fn open(transport: Arc<dyn Transport>, session_id: u32) -> Result<Self, Error> {
        Self::open_with_reuse(transport, session_id, false).await
    }

    #[cfg(not(feature = "unstable-raw"))]
    pub(crate) async fn open(
        transport: Arc<dyn Transport>,
        session_id: u32,
    ) -> Result<Self, Error> {
        Self::open_with_reuse(transport, session_id, false).await
    }

    /// Open a session without closing a matching device-side session that already exists.
    ///
    /// This is for devices that keep a session open across host processes and accept the
    /// transaction counter restarting from one. Unlike [`open`](Self::open), a
    /// [`ResponseCode::SessionAlreadyOpen`] response is treated as success and no `CloseSession`
    /// command is sent.
    ///
    /// Needs the `unstable-raw` feature and is exempt from SemVer, since it takes a raw transport.
    /// [`MtpDeviceBuilder::reuse_existing_session`](crate::MtpDeviceBuilder::reuse_existing_session)
    /// is the stable way to the same behavior.
    #[cfg(feature = "unstable-raw")]
    pub async fn open_reusing_existing(
        transport: Arc<dyn Transport>,
        session_id: u32,
    ) -> Result<Self, Error> {
        Self::open_with_reuse(transport, session_id, true).await
    }

    #[cfg(not(feature = "unstable-raw"))]
    pub(crate) async fn open_reusing_existing(
        transport: Arc<dyn Transport>,
        session_id: u32,
    ) -> Result<Self, Error> {
        Self::open_with_reuse(transport, session_id, true).await
    }

    async fn open_with_reuse(
        transport: Arc<dyn Transport>,
        session_id: u32,
        reuse_existing: bool,
    ) -> Result<Self, Error> {
        let session = Self::new(transport, SessionId(session_id));

        // PTP spec: OpenSession is a session-less operation, so use tx_id=0.
        // Some devices (e.g. Amazon Kindle) enforce this strictly and reject
        // OpenSession with tx_id != 0 as InvalidParameter.
        let response = Self::send_open_session(&session.transport, session_id).await?;

        if response.code == ResponseCode::Ok {
            return Ok(session);
        }

        if response.code == ResponseCode::SessionAlreadyOpen {
            if reuse_existing {
                diag_debug!(
                    "open: device reports SessionAlreadyOpen (id={}); reusing existing session",
                    session_id
                );
                return Ok(session);
            }

            diag_debug!(
                "open: device reports SessionAlreadyOpen (id={}); closing and reopening. \
                 If this persists right after a cancel-wedge reset (#18), the caller reopened \
                 too soon: wait a few seconds quiet, then retry",
                session_id
            );
            // Session already exists with potentially mismatched transaction ID.
            // Close the existing session (ignore errors) and open a fresh one.
            let _ = session.execute(OperationCode::CloseSession, &[]).await;

            // Create a new session instance with reset transaction ID counter
            let fresh_session = Self::new(Arc::clone(&session.transport), SessionId(session_id));

            let retry_response =
                Self::send_open_session(&fresh_session.transport, session_id).await?;

            if retry_response.code != ResponseCode::Ok {
                return Err(Error::Protocol {
                    code: retry_response.code,
                    operation: OperationCode::OpenSession,
                });
            }

            return Ok(fresh_session);
        }

        Err(Error::Protocol {
            code: response.code,
            operation: OperationCode::OpenSession,
        })
    }

    /// Send OpenSession with transaction_id=0 (SESSION_LESS) per the PTP spec.
    ///
    /// A reply that isn't a response container is leftover data from a host process that
    /// died mid-transfer: the device is still sending the rest of that object, and this command
    /// waits behind it (#43). Drain the pipe, which also takes the dead transaction's reply and
    /// the reply to this command, then ask once more. Without this, every later process reads
    /// one more chunk of the object as its reply and fails, until a replug.
    ///
    /// A refusal carrying another transaction's ID is the other direction (#95): a process died
    /// while an upload's data was going out, the phone took this command as the short end of that
    /// data, and answered the dead `SendObject` instead (AOSP's "unexpected short packet": it
    /// drops the file and answers `GeneralError`). Nothing answers this command, so send it again.
    /// Only a refusal: an OK or `SessionAlreadyOpen` with an odd ID is a quirky but working answer.
    async fn send_open_session(
        transport: &Arc<dyn Transport>,
        session_id: u32,
    ) -> Result<ResponseContainer, Error> {
        match Self::send_open_session_once(transport, session_id).await {
            Ok(response)
                if response.transaction_id != TransactionId::SESSION_LESS.0
                    && !matches!(
                        response.code,
                        ResponseCode::Ok | ResponseCode::SessionAlreadyOpen
                    ) =>
            {
                diag_debug!(
                    "open: got {:?} for txn={}, a dead process's upload; sending OpenSession again",
                    response.code,
                    response.transaction_id
                );
                Self::send_open_session_once(transport, session_id).await
            }
            Err(Error::InvalidData { message }) => {
                diag_debug!(
                    "open: OpenSession reply is not a response ({}); draining a dead \
                     process's leftover transfer, then retrying",
                    message
                );
                let drained = transport
                    .drain_bulk_in(OPEN_DRAIN_IDLE_TIMEOUT, OPEN_DRAIN_MAX_DURATION)
                    .await?;
                diag_debug!("open: drained {} leftover bytes", drained);
                Self::send_open_session_once(transport, session_id).await
            }
            other => other,
        }
    }

    async fn send_open_session_once(
        transport: &Arc<dyn Transport>,
        session_id: u32,
    ) -> Result<ResponseContainer, Error> {
        let cmd = CommandContainer {
            code: OperationCode::OpenSession,
            transaction_id: TransactionId::SESSION_LESS.0,
            params: vec![session_id],
        };
        transport.send_bulk(&cmd.to_bytes()).await?;

        let response_bytes = transport.receive_bulk(512).await?;
        ResponseContainer::from_bytes(&response_bytes)
    }

    /// Get the session ID.
    #[must_use]
    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// Close the session.
    ///
    /// This sends a CloseSession command to the device. Errors during close
    /// are ignored since the session is being terminated anyway.
    pub async fn close(self) -> Result<(), Error> {
        let _ = self.execute(OperationCode::CloseSession, &[]).await;
        Ok(())
    }

    /// Get the next transaction ID.
    ///
    /// Transaction IDs start at 1 and wrap correctly, skipping 0 and 0xFFFFFFFF.
    pub(crate) fn next_transaction_id(&self) -> u32 {
        loop {
            let current = self.transaction_id.load(Ordering::SeqCst);
            let next = TransactionId(current).next().0;
            if self
                .transaction_id
                .compare_exchange(current, next, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return current;
            }
        }
    }

    /// Drain the bulk pipe if a prior transaction was abandoned mid-flight,
    /// leaving the session clean before the next command goes out. The caller
    /// must hold the operation lock (so the flag check is race-free). A cheap
    /// no-op when nothing is pending.
    async fn recover_if_needed(&self) -> Result<(), Error> {
        self.drain_if_needed().await?;
        self.close_deferred_edits().await
    }

    /// Between the windows of a paced transfer, with the lock released: let a call that is
    /// waiting for the session take it first. See [`OperationLock::let_waiting_calls_in`].
    pub(crate) async fn let_waiting_calls_in(&self) {
        self.operation_lock.let_waiting_calls_in().await;
    }

    /// Mark a call of several requests as in progress until the guard drops, so a paced
    /// transfer doesn't take a window between its requests. See [`OperationLock::begin_call`].
    pub(crate) fn begin_call(&self) -> CallGuard {
        self.operation_lock.begin_call()
    }

    /// Keep an edit open on the device from being forgotten: the next operation on this session
    /// truncates `handle` to `keep` bytes and ends the edit, then deletes the object if `delete`,
    /// before it runs. For a windowed upload that was dropped (`Drop` can't send anything):
    /// without this the edit stays open on an Android phone until its MTP server restarts,
    /// holding the file open, and a file nobody holds a handle to stays under its real name.
    /// Refusals are harmless (none of the three has a data phase), so an edit that already ended
    /// costs a few `GeneralError` answers.
    pub(crate) fn defer_edit_close(&self, handle: ObjectHandle, keep: u64, delete: bool) {
        let mut closes = self.deferred_edit_closes.lock().unwrap();
        closes.retain(|c| c.handle != handle);
        closes.push(DeferredEditClose {
            handle,
            keep,
            delete,
        });
        self.edits_deferred.store(true, Ordering::SeqCst);
    }

    /// Undo [`defer_edit_close`](Self::defer_edit_close) for `handle`, once its edit was ended
    /// (or never opened) by the code that deferred it.
    pub(crate) fn cancel_deferred_edit_close(&self, handle: ObjectHandle) {
        let mut closes = self.deferred_edit_closes.lock().unwrap();
        closes.retain(|c| c.handle != handle);
        self.edits_deferred
            .store(!closes.is_empty(), Ordering::SeqCst);
    }

    async fn close_deferred_edits(&self) -> Result<(), Error> {
        if !self.edits_deferred.load(Ordering::SeqCst) {
            return Ok(());
        }
        let closes = {
            let mut closes = self.deferred_edit_closes.lock().unwrap();
            self.edits_deferred.store(false, Ordering::SeqCst);
            std::mem::take(&mut *closes)
        };
        for (i, close) in closes.iter().enumerate() {
            let DeferredEditClose {
                handle,
                keep,
                delete,
            } = *close;
            diag_debug!(
                "recover: ending the edit of {:?} a dropped upload left open, at {} bytes{}",
                handle,
                keep,
                if delete { ", and deleting it" } else { "" }
            );
            let mut steps = vec![
                (
                    OperationCode::TruncateObject,
                    vec![handle.0, keep as u32, (keep >> 32) as u32],
                ),
                (OperationCode::EndEditObject, vec![handle.0]),
            ];
            if delete {
                steps.push((OperationCode::DeleteObject, vec![handle.0]));
            }
            for (op, params) in steps {
                if let Err(e) = self.transact(op, &params).await {
                    // The session failed under us: keep what's left for the next operation.
                    for c in &closes[i..] {
                        self.defer_edit_close(c.handle, c.keep, c.delete);
                    }
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    async fn drain_if_needed(&self) -> Result<(), Error> {
        let Some(Pending {
            tx_id,
            send_open,
            owed,
        }) = self.recovery.take()
        else {
            return Ok(());
        };
        if let Some(owed) = owed {
            if self.await_owed_answer(tx_id, owed).await? {
                return Ok(());
            }
            // Something other than an answer came: fall through to the drain.
        }
        diag_debug!(
            "recover_if_needed: draining pipe for abandoned txn={} (data-out open: {}) before next op",
            tx_id,
            send_open
        );
        // An upload stopped mid-data leaves the device reading bulk OUT as data: our next
        // command would go in as file bytes and never get an answer (#62). End that phase
        // first, so the device answers the abandoned transaction and the drain below takes it.
        if send_open {
            if let Err(e) = self.transport.end_send_phase().await {
                self.recovery.flag_with(tx_id, true);
                return Err(e);
            }
        }
        // Drain via the validated SIC cancel path (CLASS_CANCEL, then read the
        // bulk IN and interrupt pipes until idle). After this the session is
        // clean and the transaction-ID stream realigns on the next command.
        if let Err(e) = self
            .transport
            .cancel_transfer(tx_id, RECOVERY_DRAIN_TIMEOUT)
            .await
        {
            // Drain failed, so the pipe is still dirty. Re-flag so the next
            // operation retries recovery rather than sending into a poisoned
            // pipe and desyncing.
            self.recovery.flag(tx_id);
            return Err(e);
        }
        Ok(())
    }

    /// Wait for the answer the device still owes `tx_id` (a copy it was carrying out when its
    /// caller gave up, say), so the next command doesn't queue behind the device's work and time
    /// out. A drain can't do this: an Android phone sends nothing until the copy is done, so the
    /// drain idles out and the answer then lands in the middle of the next operation (#79).
    ///
    /// `Ok(true)` once the answer came. `Ok(false)` when the pipe held something that isn't a
    /// response, so the caller drains. A missed deadline or a transport failure keeps the answer
    /// owed for the operation after, and fails this one.
    async fn await_owed_answer(&self, tx_id: u32, owed: Owed) -> Result<bool, Error> {
        diag_debug!(
            "recover_if_needed: waiting for the answer the device owes txn={} (deadline {:?})",
            tx_id,
            owed.deadline
        );
        let wait = LateAnswer {
            deadline: owed.deadline,
            cancel: None,
            after_data: owed.after_data,
        };
        let mut skipped = 0;
        loop {
            let bytes = match self.receive_late_answer(&"owed answer", &wait).await {
                Ok(bytes) => bytes,
                Err(e) => {
                    self.recovery.flag_owed(tx_id, owed);
                    return Err(e);
                }
            };
            match ResponseContainer::from_bytes(&bytes) {
                Ok(response) if response.transaction_id == tx_id => {
                    diag_debug!(
                        "recover_if_needed: the owed answer for txn={} came: {:?}",
                        tx_id,
                        response.code
                    );
                    return Ok(true);
                }
                Ok(response)
                    if is_stale_reply(response.transaction_id, tx_id)
                        && skipped < MAX_STALE_REPLIES =>
                {
                    skipped += 1;
                }
                _ => return Ok(false),
            }
        }
    }

    // =========================================================================
    // Core operation execution
    // =========================================================================

    /// Execute a PTP operation without a data phase.
    ///
    /// Exposed for vendor-specific or otherwise non-standard PTP operations
    /// that aren't covered by the high-level API. Obtain a session via
    /// [`PtpDevice::open_session()`](crate::ptp::PtpDevice::open_session).
    pub async fn execute(
        &self,
        operation: OperationCode,
        params: &[u32],
    ) -> Result<ResponseContainer, Error> {
        let _guard = self.operation_lock.lock().await;
        self.execute_locked(operation, params).await
    }

    /// [`execute`](Self::execute) for a caller that already holds `operation_lock`.
    pub(crate) async fn execute_locked(
        &self,
        operation: OperationCode,
        params: &[u32],
    ) -> Result<ResponseContainer, Error> {
        self.recover_if_needed().await?;
        self.transact(operation, params).await
    }

    /// One command→response transaction with no data phase and no recovery first. The caller
    /// holds `operation_lock` and has recovered already (or is the recovery).
    async fn transact(
        &self,
        operation: OperationCode,
        params: &[u32],
    ) -> Result<ResponseContainer, Error> {
        let tx_id = self.next_transaction_id();
        // Armed across the whole command→response cycle: any early exit (a
        // dropped future, an I/O error, a transaction-ID mismatch) leaves the
        // pipe potentially dirty and flags the session for recovery.
        let mut scope = TransactionScope::arm(&self.recovery, tx_id);

        // Build and send command
        let cmd = CommandContainer {
            code: operation,
            transaction_id: tx_id,
            params: params.to_vec(),
        };
        self.transport.send_bulk(&cmd.to_bytes()).await?;

        let response = self.receive_response(tx_id, operation).await?;

        diag_trace!(
            "execute: op={:?} txn={} -> {:?}",
            operation,
            tx_id,
            response.code
        );
        scope.disarm();
        Ok(response)
    }

    /// A transaction with no data phase that the device carries out before it answers: a
    /// `CopyObject`, `MoveObject`, or `DeleteObject`, which Android runs whole (a 6 GB copy,
    /// a folder's tree) inside the transaction. Waits for the answer as the session's
    /// [`AnswerPolicy`] says, and if the wait is abandoned (dropped, or past its deadline), the
    /// next operation waits for the answer before it sends anything (#79).
    pub(crate) async fn execute_long(
        &self,
        operation: OperationCode,
        params: &[u32],
    ) -> Result<ResponseContainer, Error> {
        let _guard = self.operation_lock.lock().await;
        self.recover_if_needed().await?;
        let tx_id = self.next_transaction_id();
        let mut scope = TransactionScope::arm(&self.recovery, tx_id);
        let cmd = CommandContainer {
            code: operation,
            transaction_id: tx_id,
            params: params.to_vec(),
        };
        self.transport.send_bulk(&cmd.to_bytes()).await?;
        let (wait, owed) = self.late_answer(None, None);
        scope.set_owed(owed);
        let response = self
            .receive_response_waiting(tx_id, operation, Some(wait))
            .await?;
        diag_trace!(
            "execute_long: op={:?} txn={} -> {:?}",
            operation,
            tx_id,
            response.code
        );
        scope.disarm();
        Ok(response)
    }

    /// Execute a PTP operation with a data receive phase.
    ///
    /// Returns the response container along with the received data payload.
    /// Useful for vendor-specific operations that return data.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use mtp_rs::ptp::{OperationCode, PtpDevice, ResponseCode};
    ///
    /// # async fn example() -> Result<(), mtp_rs::ptp::PtpError> {
    /// let device = PtpDevice::open_first().await?;
    /// let session = device.open_session().await?;
    ///
    /// // Execute a vendor-specific operation (0x9501)
    /// let (response, data) = session
    ///     .execute_with_receive(OperationCode::Unknown(0x9501), &[])
    ///     .await?;
    ///
    /// if response.code == ResponseCode::Ok {
    ///     println!("received {} bytes", data.len());
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn execute_with_receive(
        &self,
        operation: OperationCode,
        params: &[u32],
    ) -> Result<(ResponseContainer, Vec<u8>), Error> {
        let _guard = self.operation_lock.lock().await;
        self.recover_if_needed().await?;

        let tx_id = self.next_transaction_id();
        let mut scope = TransactionScope::arm(&self.recovery, tx_id);

        // Send command
        let cmd = CommandContainer {
            code: operation,
            transaction_id: tx_id,
            params: params.to_vec(),
        };
        self.transport.send_bulk(&cmd.to_bytes()).await?;

        // Receive data container(s), then the response.
        let mut reader = ContainerReader::default();
        let mut data = Vec::new();
        let mut skipped = 0;

        loop {
            let (ct, bytes) = reader.next(self.transport.as_ref()).await?;
            match ct {
                ContainerType::Data => {
                    let container = DataContainer::from_bytes(&bytes)?;
                    data.extend_from_slice(&container.payload);
                    // Continue to receive more containers or response
                }
                ContainerType::Response => {
                    let response = ResponseContainer::from_bytes(&bytes)?;
                    if response.transaction_id != tx_id {
                        if data.is_empty()
                            && is_stale_reply(response.transaction_id, tx_id)
                            && may_skip_stale_reply(operation, skipped)
                        {
                            skipped += 1;
                            diag_debug!(
                                "execute_with_receive: skipping late reply for txn={} (waiting for {})",
                                response.transaction_id,
                                tx_id
                            );
                            continue;
                        }
                        return Err(transaction_mismatch(tx_id, response.transaction_id));
                    }
                    diag_trace!(
                        "execute_with_receive: op={:?} txn={} -> {:?} ({} data bytes)",
                        operation,
                        tx_id,
                        response.code,
                        data.len()
                    );
                    scope.disarm();
                    return Ok((response, data));
                }
                _ => {
                    return Err(Error::invalid_data(format!(
                        "Unexpected container type: {:?}",
                        ct
                    )));
                }
            }
        }
    }

    /// Execute a PTP operation with a data send phase.
    ///
    /// Sends the provided payload to the device as part of the operation.
    /// Useful for vendor-specific operations that require sending data.
    ///
    /// When [`is_split_header_data`](Self::is_split_header_data) is enabled, the
    /// 12-byte PTP container header and the payload are sent as separate USB
    /// bulk transfers.
    pub async fn execute_with_send(
        &self,
        operation: OperationCode,
        params: &[u32],
        data: &[u8],
    ) -> Result<ResponseContainer, Error> {
        let _guard = self.operation_lock.lock().await;
        self.execute_with_send_locked(operation, params, data).await
    }

    /// [`execute_with_send`](Self::execute_with_send) for a caller that already holds
    /// `operation_lock`.
    pub(crate) async fn execute_with_send_locked(
        &self,
        operation: OperationCode,
        params: &[u32],
        data: &[u8],
    ) -> Result<ResponseContainer, Error> {
        self.recover_if_needed().await?;

        let tx_id = self.next_transaction_id();
        let mut scope = TransactionScope::arm(&self.recovery, tx_id);

        // Send command
        let cmd = CommandContainer {
            code: operation,
            transaction_id: tx_id,
            params: params.to_vec(),
        };
        self.transport.send_bulk(&cmd.to_bytes()).await?;
        scope.set_sending(true);

        // Send data container
        if self.split_header_data.load(Ordering::Relaxed) {
            // Split mode: send the 12-byte header and the payload as two
            // separate USB bulk transfers. Required by some devices.
            let total_len = (HEADER_SIZE + data.len()) as u32;
            let mut header = Vec::with_capacity(HEADER_SIZE);
            header.extend_from_slice(&pack_u32(total_len));
            header.extend_from_slice(&pack_u16(ContainerType::Data.to_code()));
            header.extend_from_slice(&pack_u16(operation.into()));
            header.extend_from_slice(&pack_u32(tx_id));
            self.transport.send_bulk(&header).await?;
            if !data.is_empty() {
                self.transport.send_bulk(data).await?;
            }
        } else {
            let data_container = DataContainer {
                code: operation,
                transaction_id: tx_id,
                payload: data.to_vec(),
            };
            self.transport.send_bulk(&data_container.to_bytes()).await?;
        }
        scope.set_sending(false);

        let response = self.receive_response(tx_id, operation).await?;

        diag_trace!(
            "execute_with_send: op={:?} txn={} ({} data bytes) -> {:?}",
            operation,
            tx_id,
            data.len(),
            response.code
        );
        scope.disarm();
        Ok(response)
    }

    // =========================================================================
    // Helper methods
    // =========================================================================

    /// Read the response container for `tx_id`, skipping late replies to earlier transactions.
    async fn receive_response(
        &self,
        tx_id: u32,
        operation: OperationCode,
    ) -> Result<ResponseContainer, Error> {
        self.receive_response_waiting(tx_id, operation, None).await
    }

    /// [`receive_response`](Self::receive_response), with `wait` saying how long the device may
    /// take to answer and what stops the wait early. `None` is one read at the transport's timeout.
    pub(crate) async fn receive_response_waiting(
        &self,
        tx_id: u32,
        operation: OperationCode,
        wait: Option<LateAnswer<'_>>,
    ) -> Result<ResponseContainer, Error> {
        let mut skipped = 0;
        loop {
            let response_bytes = match &wait {
                None => self.transport.receive_bulk(512).await?,
                Some(wait) => self.receive_late_answer(&operation, wait).await?,
            };
            let response = ResponseContainer::from_bytes(&response_bytes)?;
            if response.transaction_id == tx_id {
                return Ok(response);
            }
            if !(is_stale_reply(response.transaction_id, tx_id)
                && may_skip_stale_reply(operation, skipped))
            {
                return Err(transaction_mismatch(tx_id, response.transaction_id));
            }
            skipped += 1;
            diag_debug!(
                "receive_response: skipping late reply for txn={} (waiting for {})",
                response.transaction_id,
                tx_id
            );
        }
    }

    /// Read one answer the device may be slow to send: steps of at most [`ANSWER_POLL`], so the
    /// cancel is checked between them, until `wait.deadline` has passed (then
    /// [`NoAnswerAfterData`](Error::NoAnswerAfterData) or [`NoAnswer`](Error::NoAnswer)), or for
    /// as long as it takes with no deadline. A disconnect fails the read either way. A transport
    /// `Timeout` loses nothing (the read stays in flight), so a late answer still arrives whole.
    async fn receive_late_answer(
        &self,
        what: &(dyn std::fmt::Debug + Sync),
        wait: &LateAnswer<'_>,
    ) -> Result<Vec<u8>, Error> {
        let mut waited = Duration::ZERO;
        let mut said_waiting_on = false;
        loop {
            let step = match wait.deadline {
                Some(deadline) => ANSWER_POLL.min(deadline.saturating_sub(waited)),
                None => ANSWER_POLL,
            };
            let started = std::time::Instant::now();
            match self.transport.receive_bulk_within(512, step).await {
                Err(Error::Timeout) => {
                    // A transport may time out early (the virtual device's wedge answers at
                    // once), so count the step, not the clock: a device that never answers
                    // still ends at the deadline, and a test never waits it out.
                    waited += step;
                    if wait.cancel.is_some_and(CancelToken::is_cancelled) {
                        diag_debug!(
                            "{:?}: cancelled after {:?} waiting for the answer",
                            what,
                            waited
                        );
                        return Err(Error::Cancelled);
                    }
                    match wait.deadline {
                        Some(deadline) if waited >= deadline => {
                            diag_debug!("{:?}: no answer after {:?}, giving up", what, waited);
                            return Err(wait.missed());
                        }
                        Some(_) => {}
                        None => {
                            if waited >= self.transport.bulk_timeout() && !said_waiting_on {
                                said_waiting_on = true;
                                diag_debug!(
                                    "{:?}: no answer after {:?}, waiting on while connected",
                                    what,
                                    waited
                                );
                            }
                            // With no deadline, an early timeout would spin: wait out the step.
                            let early = step.saturating_sub(started.elapsed());
                            if !early.is_zero() {
                                futures_timer::Delay::new(early).await;
                            }
                        }
                    }
                }
                Ok(bytes) => {
                    if waited > self.transport.bulk_timeout() {
                        diag_debug!(
                            "{:?}: answered after {:?}, past the {:?} bulk timeout",
                            what,
                            waited,
                            self.transport.bulk_timeout()
                        );
                    }
                    return Ok(bytes);
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Helper to check response is OK.
    pub(crate) fn check_response(
        response: &ResponseContainer,
        operation: OperationCode,
    ) -> Result<(), Error> {
        if response.code == ResponseCode::Ok {
            Ok(())
        } else {
            Err(Error::Protocol {
                code: response.code,
                operation,
            })
        }
    }
}

/// Bulk IN read size for the buffered receive paths.
const BUFFERED_READ: usize = 64 * 1024;

/// Reads complete containers off bulk IN for buffered receives
/// ([`PtpSession::execute_with_receive`] and `PtpDevice::get_device_info`).
///
/// Accumulates data containers split across bulk transfers (larger than 64 KiB, or a
/// separate 12-byte header transfer), and skips at most one trailing zero-length packet
/// immediately after a `Data` container whose last read filled [`BUFFERED_READ`]. Empty
/// reads anywhere else stay errors.
#[derive(Default)]
pub(crate) struct ContainerReader {
    zero_length_packet_may_follow: bool,
}

impl ContainerReader {
    /// Read the next complete container, data or otherwise.
    pub(crate) async fn next(
        &mut self,
        transport: &dyn Transport,
    ) -> Result<(ContainerType, Vec<u8>), Error> {
        let mut bytes = transport.receive_bulk(BUFFERED_READ).await?;
        if bytes.is_empty() && std::mem::take(&mut self.zero_length_packet_may_follow) {
            bytes = transport.receive_bulk(BUFFERED_READ).await?;
        }
        self.zero_length_packet_may_follow = false;
        if bytes.is_empty() {
            return Err(Error::invalid_data("Empty response"));
        }

        let ct = container_type(&bytes)?;
        if ct == ContainerType::Data {
            let total_length = unpack_u32(&bytes[0..4])? as usize;
            let mut last_read = bytes.len();
            while bytes.len() < total_length {
                let more = transport.receive_bulk(BUFFERED_READ).await?;
                if more.is_empty() {
                    return Err(Error::invalid_data(
                        "Incomplete data container: device stopped sending",
                    ));
                }
                last_read = more.len();
                bytes.extend_from_slice(&more);
            }
            self.zero_length_packet_may_follow = last_read == BUFFERED_READ;
        }
        Ok((ct, bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ptp::{pack_u16, pack_u32, ContainerType, ObjectHandle};
    use crate::transport::mock::MockTransport;

    /// Create a mock transport as Arc<dyn Transport>.
    pub(crate) fn mock_transport() -> (Arc<dyn Transport>, Arc<MockTransport>) {
        let mock = Arc::new(MockTransport::new());
        let transport: Arc<dyn Transport> = Arc::clone(&mock) as Arc<dyn Transport>;
        (transport, mock)
    }

    /// Build an OK response container bytes.
    pub(crate) fn ok_response(tx_id: u32) -> Vec<u8> {
        let mut buf = Vec::with_capacity(12);
        buf.extend_from_slice(&pack_u32(12)); // length
        buf.extend_from_slice(&pack_u16(ContainerType::Response.to_code()));
        buf.extend_from_slice(&pack_u16(ResponseCode::Ok.into()));
        buf.extend_from_slice(&pack_u32(tx_id));
        buf
    }

    /// Build a response container with params.
    pub(crate) fn response_with_params(tx_id: u32, code: ResponseCode, params: &[u32]) -> Vec<u8> {
        let len = 12 + params.len() * 4;
        let mut buf = Vec::with_capacity(len);
        buf.extend_from_slice(&pack_u32(len as u32));
        buf.extend_from_slice(&pack_u16(ContainerType::Response.to_code()));
        buf.extend_from_slice(&pack_u16(code.into()));
        buf.extend_from_slice(&pack_u32(tx_id));
        for p in params {
            buf.extend_from_slice(&pack_u32(*p));
        }
        buf
    }

    /// Build a data container.
    pub(crate) fn data_container(tx_id: u32, code: OperationCode, payload: &[u8]) -> Vec<u8> {
        let len = 12 + payload.len();
        let mut buf = Vec::with_capacity(len);
        buf.extend_from_slice(&pack_u32(len as u32));
        buf.extend_from_slice(&pack_u16(ContainerType::Data.to_code()));
        buf.extend_from_slice(&pack_u16(code.into()));
        buf.extend_from_slice(&pack_u32(tx_id));
        buf.extend_from_slice(payload);
        buf
    }

    #[tokio::test]
    async fn test_open_session() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession is session-less (tx_id=0)

        let session = PtpSession::open(transport, 1).await.unwrap();
        assert_eq!(session.session_id(), SessionId(1));
    }

    /// Dropping an operation's future after it sent its command but before it
    /// drained the response must flag the session for recovery. Without this,
    /// the device's reply stays in the bulk pipe and desyncs every later op.
    #[tokio::test]
    async fn abandoned_receive_flags_session_for_recovery() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        let session = PtpSession::open(transport, 1).await.unwrap();

        // The device's reply is queued, but the op is abandoned before reading
        // it, modeling a superseded/cancelled listing.
        mock.queue_response(data_container(1, OperationCode::GetObjectInfo, &[0u8; 4]));
        mock.queue_response(ok_response(1));
        mock.block_receive();

        let mut fut = Box::pin(session.execute_with_receive(OperationCode::GetObjectInfo, &[42]));
        assert!(
            matches!(futures::poll!(fut.as_mut()), std::task::Poll::Pending),
            "op should suspend at receive_bulk after sending its command",
        );
        drop(fut);

        assert!(
            session.needs_recovery(),
            "abandoning an op mid-receive must flag the session for recovery",
        );
    }

    /// The real-world bug: after an abandoned op leaves its reply in the pipe,
    /// the next op must not inherit it (a permanent transaction-ID desync).
    /// The session drains the pipe first, so the next op starts clean.
    #[tokio::test]
    async fn abandoned_receive_does_not_poison_next_operation() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        let session = PtpSession::open(transport, 1).await.unwrap();

        // Op A (tx=1): queue its reply, then abandon it mid-receive so the
        // reply is left sitting in the pipe.
        mock.queue_response(data_container(1, OperationCode::GetObjectInfo, &[0u8; 4]));
        mock.queue_response(ok_response(1));
        mock.block_receive();
        let mut op_a = Box::pin(session.execute_with_receive(OperationCode::GetObjectInfo, &[1]));
        assert!(matches!(
            futures::poll!(op_a.as_mut()),
            std::task::Poll::Pending
        ));
        drop(op_a);
        mock.unblock_receive();

        // Op B (tx=2). Before the fix it reads op A's leftover tx=1 reply and
        // dies with a transaction-ID mismatch. After the fix, the session
        // drains the pipe first (one cancel_transfer for tx=1), so op B sends
        // into a clean pipe and finds it empty (NoDevice), never a desync.
        let result = session
            .execute_with_receive(OperationCode::GetObjectInfo, &[2])
            .await;

        assert!(
            matches!(result, Err(Error::NoDevice)),
            "op B must not inherit op A's response; got {result:?}",
        );
        assert_eq!(
            mock.get_cancel_calls(),
            vec![1],
            "recovery must drain the pipe for the poisoned transaction (tx=1)",
        );
    }

    /// An upload source that yields one chunk, then fails (a progress callback's
    /// `ControlFlow::Break` arrives this way) or never yields again (`stall`).
    fn upload_stopped_after_one_chunk(
        stall: bool,
    ) -> impl futures::Stream<Item = Result<bytes::Bytes, std::io::Error>> + Unpin + Send {
        let first = futures::stream::iter([Ok(bytes::Bytes::from_static(&[0xAA; 8]))]);
        let rest: std::pin::Pin<Box<dyn futures::Stream<Item = _> + Send>> = if stall {
            Box::pin(futures::stream::pending())
        } else {
            Box::pin(futures::stream::iter([Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "cancelled",
            ))]))
        };
        futures::StreamExt::chain(first, rest)
    }

    /// #62: an upload stopped mid-`SendObject` left Android reading bulk OUT as file data, so
    /// the next command went in as data and its operation timed out. The session now ends the
    /// data phase with a zero-length packet and drains the answer before returning.
    #[tokio::test]
    async fn upload_stopped_by_its_source_ends_the_data_phase_at_once() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        let session = PtpSession::open(transport.clone(), 1).await.unwrap();
        transport.set_drain_on_cancel(true); // Android

        let result = session
            .execute_with_send_stream(
                OperationCode::SendObject,
                &[],
                1024,
                upload_stopped_after_one_chunk(false),
            )
            .await;
        assert!(matches!(result, Err(Error::Io(_))), "{result:?}");

        let sends = mock.get_sends();
        assert_eq!(
            sends.len(),
            3,
            "OpenSession, SendObject, then the ZLP: {sends:?}"
        );
        assert!(sends[2].is_empty(), "the data phase must end with a ZLP");
        assert_eq!(
            mock.get_cancel_calls(),
            vec![1],
            "the answer must be drained"
        );
        assert!(
            !session.needs_recovery(),
            "nothing may be left for the next op"
        );
    }

    /// The same for an upload future dropped while it waits on its source: the next operation
    /// ends the data phase before it sends its own command.
    #[tokio::test]
    async fn upload_dropped_mid_data_phase_is_ended_before_the_next_command() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        let session = PtpSession::open(transport.clone(), 1).await.unwrap();
        transport.set_drain_on_cancel(true); // Android

        let mut upload = Box::pin(session.execute_with_send_stream(
            OperationCode::SendObject,
            &[],
            1024,
            upload_stopped_after_one_chunk(true),
        ));
        assert!(futures::poll!(upload.as_mut()).is_pending());
        drop(upload);

        // The mock's drain discards queued replies, so the op itself finds an empty pipe; what
        // matters is what went out before its command.
        let _ = session.execute(OperationCode::GetStorageIds, &[]).await;

        let sends = mock.get_sends();
        assert_eq!(sends.len(), 4, "{sends:?}");
        assert!(sends[2].is_empty(), "a ZLP must precede the next command");
        assert_eq!(crate::ptp::unpack_u16(&sends[3][6..8]).unwrap(), 0x1004); // GetStorageIDs
        assert_eq!(mock.get_cancel_calls(), vec![1]);
    }

    /// Off Android the CLASS_CANCEL in `cancel_transfer` ends the data phase, so no ZLP goes out.
    #[tokio::test]
    async fn upload_stopped_off_android_sends_no_zlp() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        let session = PtpSession::open(transport, 1).await.unwrap();

        let result = session
            .execute_with_send_stream(
                OperationCode::SendObject,
                &[],
                1024,
                upload_stopped_after_one_chunk(false),
            )
            .await;
        assert!(result.is_err());
        assert!(mock.get_sends().iter().all(|s| !s.is_empty()));
        assert_eq!(mock.get_cancel_calls(), vec![1]);
    }

    #[test]
    fn the_answer_wait_grows_with_the_data_from_the_bulk_timeout() {
        let base = Duration::from_secs(30);
        assert_eq!(answer_deadline(base, 0), base);
        assert_eq!(
            answer_deadline(base, SLOWEST_STORE_BYTES_PER_SEC),
            base + Duration::from_secs(1)
        );
        // The Garmin file from ERR-K5BBD: about 14 minutes over the base.
        let garmin = answer_deadline(base, 3_601_858_560) - base;
        assert!((Duration::from_secs(850)..Duration::from_secs(870)).contains(&garmin));
        // Never overflows.
        assert_eq!(answer_deadline(Duration::MAX, u64::MAX), Duration::MAX);
    }

    #[test]
    fn stale_reply_is_one_from_an_earlier_transaction() {
        assert!(is_stale_reply(118, 119));
        assert!(is_stale_reply(0, 1));
        assert!(!is_stale_reply(119, 119));
        assert!(
            !is_stale_reply(120, 119),
            "a reply from the future is a desync, not a late one"
        );
        // The counter wraps from 0xFFFFFFFF to 1.
        assert!(is_stale_reply(0xFFFF_FFFF, 1));
        assert!(!is_stale_reply(1, 0xFFFF_FFFF));
    }

    /// #43: a phone sent the closing reply of a cancelled download after the drain had stopped
    /// waiting, and the next operation read it as its own ("expected 119, got 118").
    #[tokio::test]
    async fn late_reply_from_an_earlier_transaction_is_skipped() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        mock.queue_response(ok_response(1));
        let session = PtpSession::open(transport, 1).await.unwrap();
        session
            .execute(OperationCode::GetDeviceInfo, &[])
            .await
            .unwrap(); // tx=1

        mock.queue_response(response_with_params(
            1,
            ResponseCode::TransactionCancelled,
            &[],
        ));
        mock.queue_response(ok_response(2));
        let response = session
            .execute(OperationCode::GetStorageIds, &[])
            .await
            .unwrap();
        assert_eq!(response.transaction_id, 2);
    }

    /// A session with `GetPartialObject` (tx 1) about to run, for the zero-length-packet tests.
    async fn session_for_buffered_receive() -> (PtpSession, Arc<MockTransport>) {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        (PtpSession::open(transport, 1).await.unwrap(), mock)
    }

    async fn get_partial_object(session: &PtpSession, max_bytes: u32) -> Result<Vec<u8>, Error> {
        session
            .execute_with_receive(OperationCode::GetPartialObject, &[1, 0, max_bytes])
            .await
            .map(|(_, data)| data)
    }

    fn payload(len: usize) -> Vec<u8> {
        (0..len).map(|i| i as u8).collect()
    }

    /// The next operation must run without a recovery drain (the mock's drain would
    /// swallow its queued reply).
    async fn assert_session_in_sync(session: &PtpSession, mock: &MockTransport, tx_id: u32) {
        mock.queue_response(ok_response(tx_id));
        session
            .execute(OperationCode::GetStorageIds, &[])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn zero_length_packet_after_a_split_header_and_full_read_payload_is_skipped() {
        let (session, mock) = session_for_buffered_receive().await;
        let data = payload(64 * 1024);
        let mut container = data_container(1, OperationCode::GetPartialObject, &data);
        let body = container.split_off(HEADER_SIZE);
        mock.queue_response(container);
        mock.queue_response(body);
        mock.queue_response(Vec::new());
        mock.queue_response(ok_response(1));

        assert_eq!(
            get_partial_object(&session, data.len() as u32)
                .await
                .unwrap(),
            data
        );
        assert_session_in_sync(&session, &mock, 2).await;
    }

    #[tokio::test]
    async fn zero_length_packet_after_a_multi_read_container_ending_on_a_full_read_is_skipped() {
        let (session, mock) = session_for_buffered_receive().await;
        let data = payload(2 * 64 * 1024 - HEADER_SIZE);
        let mut first = data_container(1, OperationCode::GetPartialObject, &data);
        let second = first.split_off(64 * 1024);
        assert_eq!(first.len(), 64 * 1024);
        assert_eq!(second.len(), 64 * 1024);
        mock.queue_response(first);
        mock.queue_response(second);
        mock.queue_response(Vec::new());
        mock.queue_response(ok_response(1));

        assert_eq!(
            get_partial_object(&session, data.len() as u32)
                .await
                .unwrap(),
            data
        );
        assert_session_in_sync(&session, &mock, 2).await;
    }

    #[tokio::test]
    async fn zero_length_packet_after_a_container_filling_the_read_is_skipped() {
        let (session, mock) = session_for_buffered_receive().await;
        let data = payload(64 * 1024 - HEADER_SIZE);
        mock.queue_response(data_container(1, OperationCode::GetPartialObject, &data));
        mock.queue_response(Vec::new());
        mock.queue_response(ok_response(1));

        assert_eq!(
            get_partial_object(&session, data.len() as u32)
                .await
                .unwrap(),
            data
        );
        assert_session_in_sync(&session, &mock, 2).await;
    }

    #[tokio::test]
    async fn empty_read_before_any_data_is_still_an_error() {
        let (session, mock) = session_for_buffered_receive().await;
        mock.queue_response(Vec::new());

        let result = get_partial_object(&session, 64 * 1024).await;
        assert!(
            matches!(&result, Err(Error::InvalidData { message }) if message == "Empty response"),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn empty_read_inside_a_data_container_is_still_an_error() {
        let (session, mock) = session_for_buffered_receive().await;
        let mut container = data_container(1, OperationCode::GetPartialObject, &payload(64 * 1024));
        container.truncate(HEADER_SIZE + 1024);
        mock.queue_response(container);
        mock.queue_response(Vec::new());

        let result = get_partial_object(&session, 64 * 1024).await;
        assert!(
            matches!(&result, Err(Error::InvalidData { message }) if message.starts_with("Incomplete data container")),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn a_second_zero_length_packet_is_an_error() {
        let (session, mock) = session_for_buffered_receive().await;
        let data = payload(64 * 1024 - HEADER_SIZE);
        mock.queue_response(data_container(1, OperationCode::GetPartialObject, &data));
        mock.queue_response(Vec::new());
        mock.queue_response(Vec::new());
        mock.queue_response(ok_response(1));

        let result = get_partial_object(&session, data.len() as u32).await;
        assert!(
            matches!(&result, Err(Error::InvalidData { message }) if message == "Empty response"),
            "{result:?}"
        );
        // It failed on the second empty read, not the first: the response is still queued.
        assert_eq!(mock.receive_bulk(512).await.unwrap(), ok_response(1));
    }

    #[tokio::test]
    async fn a_full_read_may_be_followed_directly_by_the_response() {
        let (session, mock) = session_for_buffered_receive().await;
        let data = payload(64 * 1024 - HEADER_SIZE);
        mock.queue_response(data_container(1, OperationCode::GetPartialObject, &data));
        mock.queue_response(ok_response(1));

        assert_eq!(
            get_partial_object(&session, data.len() as u32)
                .await
                .unwrap(),
            data
        );
        assert_session_in_sync(&session, &mock, 2).await;
    }

    #[tokio::test]
    async fn empty_read_after_a_container_ending_on_a_short_read_is_an_error() {
        let (session, mock) = session_for_buffered_receive().await;
        mock.queue_response(data_container(
            1,
            OperationCode::GetPartialObject,
            &payload(1000),
        ));
        mock.queue_response(Vec::new());

        let result = get_partial_object(&session, 1000).await;
        assert!(
            matches!(&result, Err(Error::InvalidData { message }) if message == "Empty response"),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn late_reply_before_a_data_phase_is_skipped() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        mock.queue_response(ok_response(1));
        let session = PtpSession::open(transport, 1).await.unwrap();
        session
            .execute(OperationCode::GetDeviceInfo, &[])
            .await
            .unwrap(); // tx=1

        mock.queue_response(ok_response(1)); // late duplicate of tx=1's reply
        mock.queue_response(data_container(2, OperationCode::GetObjectHandles, &[7, 8]));
        mock.queue_response(ok_response(2));
        let (response, data) = session
            .execute_with_receive(OperationCode::GetObjectHandles, &[])
            .await
            .unwrap();
        assert_eq!(response.transaction_id, 2);
        assert_eq!(data, vec![7, 8]);
    }

    #[tokio::test]
    async fn reply_from_a_later_transaction_is_still_a_mismatch() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        mock.queue_response(ok_response(5));
        let session = PtpSession::open(transport, 1).await.unwrap();
        let result = session.execute(OperationCode::GetStorageIds, &[]).await;
        assert!(
            matches!(result, Err(Error::InvalidData { .. })),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn skipping_late_replies_is_bounded() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        let session = PtpSession::open(transport, 1).await.unwrap();
        for tx in 1..=3 {
            mock.queue_response(ok_response(tx));
            session
                .execute(OperationCode::GetDeviceInfo, &[])
                .await
                .unwrap();
        }
        for _ in 0..=MAX_STALE_REPLIES {
            mock.queue_response(ok_response(1));
        }
        mock.queue_response(ok_response(4));
        let result = session.execute(OperationCode::GetStorageIds, &[]).await;
        assert!(
            matches!(result, Err(Error::InvalidData { .. })),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn test_open_session_already_open_recovers() {
        let (transport, mock) = mock_transport();

        // First OpenSession returns SessionAlreadyOpen (session-less, tx_id=0)
        mock.queue_response(response_with_params(
            0,
            ResponseCode::SessionAlreadyOpen,
            &[],
        ));
        // CloseSession (tx_id=1, first counter value)
        mock.queue_response(ok_response(1));
        // Second OpenSession on fresh session (session-less, tx_id=0)
        mock.queue_response(ok_response(0));

        // Should succeed by closing and reopening
        let session = PtpSession::open(transport, 1).await.unwrap();
        assert_eq!(session.session_id(), SessionId(1));
    }

    #[tokio::test]
    async fn test_open_session_already_open_reuses_without_close() {
        let (transport, mock) = mock_transport();
        mock.queue_response(response_with_params(
            0,
            ResponseCode::SessionAlreadyOpen,
            &[],
        ));

        let session = PtpSession::open_reusing_existing(transport, 0xBAAA_AAAD)
            .await
            .unwrap();

        assert_eq!(session.session_id(), SessionId(0xBAAA_AAAD));
        assert_eq!(mock.get_sends().len(), 1, "must not send CloseSession");
    }

    #[tokio::test]
    async fn test_open_session_already_open_transaction_id_reset() {
        let (transport, mock) = mock_transport();

        // First OpenSession returns SessionAlreadyOpen (session-less, tx_id=0)
        mock.queue_response(response_with_params(
            0,
            ResponseCode::SessionAlreadyOpen,
            &[],
        ));
        // CloseSession uses tx_id=1 (first counter value, OpenSession didn't consume one)
        mock.queue_response(ok_response(1));
        // Second OpenSession on fresh session (session-less, tx_id=0)
        mock.queue_response(ok_response(0));
        // First operation on fresh session uses tx_id=1
        mock.queue_response(ok_response(1));

        let session = PtpSession::open(transport, 1).await.unwrap();

        // Verify the fresh session's counter starts at 1
        session.delete_object(ObjectHandle(1)).await.unwrap();
    }

    #[tokio::test]
    async fn test_open_session_already_open_close_error_ignored() {
        let (transport, mock) = mock_transport();

        // First OpenSession returns SessionAlreadyOpen (session-less, tx_id=0)
        mock.queue_response(response_with_params(
            0,
            ResponseCode::SessionAlreadyOpen,
            &[],
        ));
        // CloseSession returns an error (tx_id=1, should be ignored)
        mock.queue_response(response_with_params(1, ResponseCode::GeneralError, &[]));
        // Second OpenSession succeeds (session-less, tx_id=0)
        mock.queue_response(ok_response(0));

        // Should succeed even if CloseSession fails
        let session = PtpSession::open(transport, 1).await.unwrap();
        assert_eq!(session.session_id(), SessionId(1));
    }

    /// #43: a host process died mid-download, and the phone kept sending the rest of the
    /// object. The next process's OpenSession read a chunk of the file as its reply ("expected
    /// Response container type (3), got 36735"), and every later process ate one more chunk and
    /// failed the same way until a replug.
    #[tokio::test]
    async fn open_drains_a_dead_process_leftover_transfer_and_retries() {
        let (transport, mock) = mock_transport();
        mock.queue_response(vec![0xFF; 512]); // file bytes where the OpenSession reply should be
        mock.queue_response(vec![0xFF; 512]);
        mock.queue_response(ok_response(0)); // our first OpenSession, answered after the data
        mock.queue_response_after_drain(response_with_params(
            0,
            ResponseCode::SessionAlreadyOpen,
            &[],
        ));
        mock.queue_response_after_drain(ok_response(1)); // CloseSession
        mock.queue_response_after_drain(ok_response(0)); // OpenSession on the fresh session

        let session = PtpSession::open(transport, 1).await.unwrap();

        assert_eq!(session.session_id(), SessionId(1));
        assert_eq!(mock.drain_calls(), 1);
        mock.verify().unwrap();
    }

    #[tokio::test]
    async fn open_gives_up_when_the_retry_still_reads_leftover_data() {
        let (transport, mock) = mock_transport();
        mock.queue_response(vec![0xFF; 512]);
        mock.queue_response_after_drain(vec![0xFF; 512]);

        let result = PtpSession::open(transport, 1).await.map(|_| ());

        assert!(
            matches!(result, Err(Error::InvalidData { .. })),
            "{result:?}"
        );
        assert_eq!(mock.drain_calls(), 1, "drains once, not in a loop");
    }

    /// #95: a host process died while an upload's data was going out, and the phone kept
    /// reading bulk OUT as file data. The next process's OpenSession went in as that data's
    /// short end, so the phone answered the dead `SendObject` (`GeneralError`, its transaction
    /// ID) and never our command. The open failed with `GeneralError`; the one after it worked
    /// (Pixel 9 Pro XL, macOS/nusb, 2026-12-08, `mtp-rs put` killed mid-upload).
    #[tokio::test]
    async fn open_retries_once_after_a_dead_process_upload_answers_instead() {
        let (transport, mock) = mock_transport();
        // The dead process's SendObject, answered when our OpenSession ended its data.
        mock.queue_response(response_with_params(57, ResponseCode::GeneralError, &[]));
        mock.queue_response(ok_response(0)); // the OpenSession we send again

        let session = PtpSession::open(transport, 1).await.unwrap();

        assert_eq!(session.session_id(), SessionId(1));
        assert_eq!(mock.drain_calls(), 0);
        mock.verify().unwrap();
    }

    /// A refusal of our own OpenSession (transaction ID 0) is final: no second try.
    #[tokio::test]
    async fn open_refused_with_its_own_transaction_id_fails_at_once() {
        let (transport, mock) = mock_transport();
        mock.queue_response(response_with_params(0, ResponseCode::GeneralError, &[]));

        let result = PtpSession::open(transport, 1).await.map(|_| ());

        assert!(
            matches!(
                result,
                Err(Error::Protocol {
                    code: ResponseCode::GeneralError,
                    operation: OperationCode::OpenSession,
                })
            ),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn healthy_open_does_not_drain() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0));

        PtpSession::open(transport, 1).await.unwrap();

        assert_eq!(mock.drain_calls(), 0);
    }

    #[tokio::test]
    async fn test_open_session_error() {
        let (transport, mock) = mock_transport();
        mock.queue_response(response_with_params(0, ResponseCode::GeneralError, &[]));

        let result = PtpSession::open(transport, 1).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_transaction_id_increment() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession (session-less, tx_id=0)
        mock.queue_response(ok_response(1)); // First operation
        mock.queue_response(ok_response(2)); // Second operation

        let session = PtpSession::open(transport, 1).await.unwrap();

        // First post-open operation uses tx_id=1, second uses tx_id=2
        session.delete_object(ObjectHandle(1)).await.unwrap();
        session.delete_object(ObjectHandle(2)).await.unwrap();
    }

    #[tokio::test]
    async fn test_transaction_id_mismatch() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession (session-less, tx_id=0)
        mock.queue_response(ok_response(999)); // Wrong transaction ID

        let session = PtpSession::open(transport, 1).await.unwrap();
        let result = session.delete_object(ObjectHandle(1)).await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_execute_with_send_combined_default() {
        // By default, command + combined data container = 2 bulk sends.
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        mock.queue_response(ok_response(1)); // operation response

        let session = PtpSession::open(transport, 1).await.unwrap();
        assert!(!session.is_split_header_data());

        let payload = vec![0xAA, 0xBB, 0xCC, 0xDD];
        session
            .execute_with_send(OperationCode::SendObject, &[], &payload)
            .await
            .unwrap();

        // 1 send for OpenSession command + 2 here = 3 total.
        let sends = mock.get_sends();
        assert_eq!(sends.len(), 3);

        // Third send is the combined data container: 12-byte header + 4-byte payload.
        let data = &sends[2];
        assert_eq!(data.len(), HEADER_SIZE + payload.len());
        assert_eq!(unpack_u32(&data[0..4]).unwrap() as usize, data.len());
        assert_eq!(&data[HEADER_SIZE..], payload.as_slice());
    }

    #[tokio::test]
    async fn test_execute_with_send_split_header_data() {
        // With split mode enabled, header and payload are sent as 2 separate transfers.
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        mock.queue_response(ok_response(1)); // operation response

        let session = PtpSession::open(transport, 1).await.unwrap();
        session.set_split_header_data(true);
        assert!(session.is_split_header_data());

        let payload = vec![0xAA, 0xBB, 0xCC, 0xDD];
        session
            .execute_with_send(OperationCode::SendObject, &[], &payload)
            .await
            .unwrap();

        // OpenSession (1) + command (1) + header (1) + payload (1) = 4 sends.
        let sends = mock.get_sends();
        assert_eq!(sends.len(), 4);

        // Third send is the bare 12-byte header reporting the full container length.
        let header = &sends[2];
        assert_eq!(header.len(), HEADER_SIZE);
        assert_eq!(
            unpack_u32(&header[0..4]).unwrap() as usize,
            HEADER_SIZE + payload.len()
        );

        // Fourth send is the raw payload, no extra framing.
        assert_eq!(sends[3], payload);
    }

    #[tokio::test]
    async fn test_execute_with_send_split_empty_payload() {
        // With split mode and an empty payload, only the header is sent (no second transfer).
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0));
        mock.queue_response(ok_response(1));

        let session = PtpSession::open(transport, 1).await.unwrap();
        session.set_split_header_data(true);

        session
            .execute_with_send(OperationCode::SendObject, &[], &[])
            .await
            .unwrap();

        // OpenSession + command + header only = 3.
        let sends = mock.get_sends();
        assert_eq!(sends.len(), 3);
        assert_eq!(sends[2].len(), HEADER_SIZE);
    }

    #[tokio::test]
    async fn test_execute_with_send_stream_combined_default() {
        // Combined mode batches header + data into 1 MB USB transfers.
        // A small payload fits entirely in one batch.
        use bytes::Bytes;
        use futures::stream;

        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        mock.queue_response(ok_response(1)); // operation response

        let session = PtpSession::open(transport, 1).await.unwrap();
        assert!(!session.is_split_header_data());

        let chunks: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from_static(&[0xAA, 0xBB])),
            Ok(Bytes::from_static(&[0xCC, 0xDD])),
        ];
        let total_size = 4u64;

        session
            .execute_with_send_stream(
                OperationCode::SendObject,
                &[],
                total_size,
                stream::iter(chunks),
            )
            .await
            .unwrap();

        // OpenSession (1) + command (1) + one batch with header+all data (1) = 3 sends.
        let sends = mock.get_sends();
        assert_eq!(sends.len(), 3);

        let data = &sends[2];
        assert_eq!(data.len(), HEADER_SIZE + total_size as usize);
        assert_eq!(unpack_u32(&data[0..4]).unwrap() as usize, data.len());
        assert_eq!(&data[HEADER_SIZE..], &[0xAA, 0xBB, 0xCC, 0xDD]);
    }

    #[tokio::test]
    async fn test_execute_with_send_stream_combined_large_multichunk() {
        // Verify combined mode works with a large payload (3 MB across 48
        // chunks of 64KB each). The mock transport uses the default
        // send_bulk_streaming which buffers everything into one send_bulk
        // call, so we get a single data send. Real USB transports stream
        // in 256KB transfers.
        use bytes::Bytes;
        use futures::stream;

        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        mock.queue_response(ok_response(1)); // operation response

        let session = PtpSession::open(transport, 1).await.unwrap();

        let chunk_size = 64 * 1024;
        let num_chunks = 48; // 3 MB total
        let total_size = (chunk_size * num_chunks) as u64;
        let chunks: Vec<Result<Bytes, std::io::Error>> = (0..num_chunks)
            .map(|i| Ok(Bytes::from(vec![(i % 256) as u8; chunk_size])))
            .collect();

        session
            .execute_with_send_stream(
                OperationCode::SendObject,
                &[],
                total_size,
                stream::iter(chunks),
            )
            .await
            .unwrap();

        // Verify all data arrived (mock buffers everything into one send).
        let sends = mock.get_sends();
        // Skip first 2 sends (OpenSession command + SendObject command).
        let data_sends: Vec<u8> = sends[2..].iter().flat_map(|s| s.clone()).collect();
        assert_eq!(data_sends.len(), HEADER_SIZE + total_size as usize);

        let payload = &data_sends[HEADER_SIZE..];
        for i in 0..num_chunks {
            let chunk_start = i * chunk_size;
            let chunk_end = chunk_start + chunk_size;
            assert!(
                payload[chunk_start..chunk_end]
                    .iter()
                    .all(|&b| b == (i % 256) as u8),
                "chunk {i} data mismatch"
            );
        }
    }

    #[tokio::test]
    async fn test_execute_with_send_stream_split_header_data() {
        // With split mode enabled, the header is sent first as its own bulk
        // transfer and the payload follows through `send_bulk_streaming`.
        use bytes::Bytes;
        use futures::stream;

        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        mock.queue_response(ok_response(1)); // operation response

        let session = PtpSession::open(transport, 1).await.unwrap();
        session.set_split_header_data(true);

        let chunks: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from_static(&[0xAA, 0xBB])),
            Ok(Bytes::from_static(&[0xCC, 0xDD])),
        ];
        let total_size = 4u64;

        session
            .execute_with_send_stream(
                OperationCode::SendObject,
                &[],
                total_size,
                stream::iter(chunks),
            )
            .await
            .unwrap();

        // OpenSession (1) + command (1) + header (1) + streamed payload (1) = 4.
        let sends = mock.get_sends();
        assert_eq!(sends.len(), 4);

        // Third send is the bare 12-byte header reporting the full container length.
        let header = &sends[2];
        assert_eq!(header.len(), HEADER_SIZE);
        assert_eq!(
            unpack_u32(&header[0..4]).unwrap() as usize,
            HEADER_SIZE + total_size as usize
        );

        // Fourth send is the combined raw payload from send_bulk_streaming, no extra framing.
        assert_eq!(sends[3], &[0xAA, 0xBB, 0xCC, 0xDD]);
    }

    #[tokio::test]
    async fn test_execute_with_send_stream_split_skips_empty_chunks() {
        // Empty chunks in split mode must not produce spurious zero-length bulk
        // transfers (which devices treat as end-of-transfer markers).
        use bytes::Bytes;
        use futures::stream;

        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0));
        mock.queue_response(ok_response(1));

        let session = PtpSession::open(transport, 1).await.unwrap();
        session.set_split_header_data(true);

        let chunks: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from_static(&[0xAA])),
            Ok(Bytes::new()), // empty, should be ignored
            Ok(Bytes::from_static(&[0xBB])),
        ];
        let total_size = 2u64;

        session
            .execute_with_send_stream(
                OperationCode::SendObject,
                &[],
                total_size,
                stream::iter(chunks),
            )
            .await
            .unwrap();

        // OpenSession + command + header + continuous payload = 4.
        let sends = mock.get_sends();
        assert_eq!(sends.len(), 4);
        assert_eq!(sends[2].len(), HEADER_SIZE);
        assert_eq!(sends[3], &[0xAA, 0xBB]);
    }

    #[tokio::test]
    async fn test_execute_with_send_stream_split_empty_stream() {
        use bytes::Bytes;
        use futures::stream;

        // With the default `Transport::send_bulk_streaming` implementation (`MockTransport`),
        // an empty stream sends only the 12-byte header and skips `send_bulk(&[])`.
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession
        mock.queue_response(ok_response(1)); // 0-byte split send

        let session = PtpSession::open(transport, 1).await.unwrap();
        session.set_split_header_data(true);

        session
            .execute_with_send_stream(OperationCode::SendObject, &[], 0, stream::empty())
            .await
            .unwrap();

        // OpenSession + SendObject cmd + 12-byte header = 3 (no empty payload send).
        let sends = mock.get_sends();
        assert_eq!(sends.len(), 3);
        assert_eq!(sends[2].len(), HEADER_SIZE);
        assert_eq!(unpack_u32(&sends[2][0..4]).unwrap(), HEADER_SIZE as u32);

        // A `total_size == 0` stream that yields a cancellation/source error must still fail
        // rather than silently succeeding after the header.
        let err_stream: Vec<Result<Bytes, std::io::Error>> = vec![Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "cancelled",
        ))];
        let err = session
            .execute_with_send_stream(OperationCode::SendObject, &[], 0, stream::iter(err_stream))
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::Io(ref io_err) if io_err.kind() == std::io::ErrorKind::Interrupted),
            "expected Io(Interrupted), got {err:?}"
        );
    }

    #[tokio::test]
    async fn test_close_session() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession (session-less, tx_id=0)
        mock.queue_response(ok_response(1)); // CloseSession (tx_id=1)

        let session = PtpSession::open(transport, 1).await.unwrap();
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn test_close_session_ignores_errors() {
        let (transport, mock) = mock_transport();
        mock.queue_response(ok_response(0)); // OpenSession (session-less, tx_id=0)
        mock.queue_response(response_with_params(1, ResponseCode::GeneralError, &[])); // CloseSession error (tx_id=1)

        let session = PtpSession::open(transport, 1).await.unwrap();
        // Should succeed even if close fails
        session.close().await.unwrap();
    }
}
