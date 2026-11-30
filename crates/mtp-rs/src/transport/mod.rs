//! USB transport abstraction layer. **Exempt from SemVer.**
//!
//! This module is public only with the `unstable-raw` feature, and anything in it can change in
//! any release: it exposes `nusb` types, so a `nusb` bump alone can change it. Most callers don't
//! need it. To pick a device, enumerate with [`MtpDevice::list_devices`](crate::MtpDevice::list_devices)
//! or [`PtpDevice::list_devices`](crate::ptp::PtpDevice::list_devices), then open by serial or
//! location. Reach for this when you enumerate with `nusb` yourself or run PTP over your own
//! transport.

#[cfg(test)]
pub mod mock;
pub mod nusb;

#[cfg(feature = "virtual-device")]
pub mod virtual_device;

pub use self::nusb::{MtpMatchReason, NusbTransport, UsbDeviceInfo, UsbSpeed};

use async_trait::async_trait;
use bytes::Bytes;
use futures::Stream;
use std::pin::Pin;
use std::time::Duration;

/// A boxed stream of byte chunks used by [`Transport::send_bulk_streaming`].
pub type BulkStream<'a> = Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send + 'a>>;

/// Transport trait for MTP/PTP communication.
///
/// Abstracts USB communication to enable testing with mock transport.
#[async_trait]
pub trait Transport: Send + Sync {
    /// Send one complete bulk OUT transfer.
    ///
    /// USB transports terminate a non-empty transfer whose length is an exact
    /// multiple of `wMaxPacketSize` with a trailing zero-length packet (ZLP).
    /// Passing an empty slice sends a single ZLP (used by [`end_send_phase`](Self::end_send_phase)).
    async fn send_bulk(&self, data: &[u8]) -> Result<(), crate::PtpError>;

    /// Send data as a continuous bulk transfer from a stream of chunks.
    ///
    /// All chunks are sent as one logical USB transfer, properly terminated
    /// with a short packet or ZLP. An empty stream sends nothing. This avoids
    /// buffering the entire payload in memory.
    ///
    /// The default implementation collects all chunks and calls `send_bulk`
    /// when non-empty. USB transports should override this to use native
    /// streaming writes.
    async fn send_bulk_streaming(&self, chunks: BulkStream<'_>) -> Result<(), crate::PtpError> {
        use futures::StreamExt;
        let mut buffer = Vec::new();
        let mut stream = chunks;
        while let Some(chunk_result) = stream.next().await {
            let chunk = chunk_result.map_err(crate::PtpError::Io)?;
            buffer.extend_from_slice(&chunk);
        }
        if !buffer.is_empty() {
            self.send_bulk(&buffer).await?;
        }
        Ok(())
    }

    /// Receive data from the bulk IN endpoint.
    ///
    /// `max_size` is the maximum bytes to receive in one call.
    async fn receive_bulk(&self, max_size: usize) -> Result<Vec<u8>, crate::PtpError>;

    /// [`receive_bulk`](Self::receive_bulk), waiting at most `timeout` instead of the transport's
    /// own [`bulk_timeout`](Self::bulk_timeout).
    ///
    /// A `Timeout` must lose nothing: a transfer still in flight stays in flight, so the next call
    /// gets its data. That's what lets the session wait for a late answer in short steps and check
    /// for a cancel between them.
    ///
    /// The default implementation ignores `timeout` and calls `receive_bulk`.
    async fn receive_bulk_within(
        &self,
        max_size: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>, crate::PtpError> {
        let _ = timeout;
        self.receive_bulk(max_size).await
    }

    /// How long one bulk transfer may take before it times out: the base the session scales its
    /// wait for an answer after a data phase from.
    ///
    /// The default is 30 seconds, the USB transport's default.
    fn bulk_timeout(&self) -> Duration {
        Duration::from_secs(30)
    }

    /// Receive event data from the interrupt IN endpoint.
    ///
    /// This may block until an event is available.
    async fn receive_interrupt(&self) -> Result<Vec<u8>, crate::PtpError>;

    /// Cancel an in-progress transfer using the USB Still Image Class mechanism.
    ///
    /// Sends a CLASS_CANCEL control request (`bRequest=0x64`), then drains
    /// remaining data from the bulk IN and interrupt pipes. After this call,
    /// the session is clean and ready for the next operation.
    ///
    /// `idle_timeout` controls how long to wait during drain steps before
    /// assuming each pipe is clear. 300ms (matching libmtp / Windows) is
    /// the recommended default; see [`mtp::DEFAULT_CANCEL_TIMEOUT`](crate::mtp::DEFAULT_CANCEL_TIMEOUT).
    async fn cancel_transfer(
        &self,
        transaction_id: u32,
        idle_timeout: Duration,
    ) -> Result<(), crate::PtpError>;

    /// Make [`cancel_transfer`](Self::cancel_transfer) skip the CLASS_CANCEL request and read
    /// the rest of the transfer instead, up to the closing Response.
    ///
    /// The session turns this on when `GetDeviceInfo` shows Android's `MtpServer`: there a
    /// CLASS_CANCEL races the server's own cancel and, about one time in ten, ends `MtpServer`
    /// until a replug (#54). The cost is that a cancel waits for the rest of the object.
    ///
    /// The default implementation ignores it, for transports with no USB pipe.
    fn set_drain_on_cancel(&self, _enabled: bool) {}

    /// End a bulk OUT data phase the host stopped partway (an upload whose source failed or
    /// whose future was dropped), so the device stops reading the bulk OUT pipe as data.
    ///
    /// On Android (see [`set_drain_on_cancel`](Self::set_drain_on_cancel)) this sends a
    /// zero-length packet. `MtpServer` reads it as a short packet, gives up on the object
    /// (deletes it), and answers the transaction with `GeneralError`;
    /// [`cancel_transfer`](Self::cancel_transfer) then drains that answer. Without it, the next
    /// command went in as file data, so its operation never got an answer and timed out
    /// (Pixel 9 Pro XL, #62). Elsewhere it does nothing: the CLASS_CANCEL that
    /// `cancel_transfer` sends is how PTP ends a data phase.
    ///
    /// The default implementation is a no-op for transports with no USB pipe.
    async fn end_send_phase(&self) -> Result<(), crate::PtpError> {
        Ok(())
    }

    /// Read and discard whatever the device has queued on the bulk IN pipe, until it stays
    /// quiet for `idle_timeout` or `max_duration` passes. Returns the bytes discarded.
    ///
    /// Unlike [`cancel_transfer`](Self::cancel_transfer), this sends nothing to the device.
    /// [`PtpSession::open`](crate::ptp::PtpSession::open) uses it when the reply to
    /// `OpenSession` turns out to be leftover data from a host process that died mid-transfer.
    ///
    /// The default implementation is a no-op for transports with no USB pipe.
    async fn drain_bulk_in(
        &self,
        _idle_timeout: Duration,
        _max_duration: Duration,
    ) -> Result<usize, crate::PtpError> {
        Ok(0)
    }

    /// Reset the device to its idle state using the USB Still Image Class
    /// Device Reset request (`bRequest=0x66`), then clear stale transport
    /// state (halted endpoints, leftover bulk IN data).
    ///
    /// This is the recovery tool for a device whose PTP state machine is
    /// stuck: a host process died mid-transfer and leftover data poisons the
    /// next session ("Transaction ID mismatch", "expected Response container
    /// type (3), got 2"), or the device stopped answering after an
    /// interrupted listing. No PTP session is needed.
    ///
    /// The default implementation is a no-op success for transports that
    /// have no USB-level state (mock, virtual device).
    async fn reset_device(&self) -> Result<(), crate::PtpError> {
        Ok(())
    }
}
