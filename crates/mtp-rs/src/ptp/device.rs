//! Low-level PTP device API.

use crate::mtp::MtpDeviceInfo;
use crate::ptp::session::ContainerReader;
use crate::ptp::{
    CommandContainer, ContainerType, DataContainer, DeviceInfo, OperationCode, PtpSession,
    ResponseCode, ResponseContainer,
};
use crate::transport::{NusbTransport, Transport};
use crate::PtpError as Error;
use std::sync::Arc;
use std::time::Duration;

/// A low-level PTP device connection.
///
/// Use this for camera support or when you need raw PTP operations.
/// For typical MTP usage with Android devices, prefer `MtpDevice` instead.
///
/// Enumerate with [`list_devices`](Self::list_devices), then open what you picked with
/// [`open_by_serial`](Self::open_by_serial) or [`open_by_location`](Self::open_by_location).
/// For devices with non-standard USB descriptors, enumerate with
/// [`list_devices_with_known`](Self::list_devices_with_known) and open through
/// [`builder`](Self::builder) with the same VID/PID list.
pub struct PtpDevice {
    transport: Arc<dyn Transport>,
}

impl PtpDevice {
    /// Create a builder for configuring device discovery and connection options.
    #[must_use]
    pub fn builder() -> PtpDeviceBuilder {
        PtpDeviceBuilder::new()
    }

    /// List the USB devices this type can open, without opening them.
    ///
    /// Unlike [`MtpDevice::list_devices`](crate::mtp::MtpDevice::list_devices), this never
    /// includes virtual devices: they have no USB transport, so `PtpDevice` can't open them.
    pub fn list_devices() -> Result<Vec<MtpDeviceInfo>, Error> {
        Self::list_devices_with_known(&[])
    }

    /// List the USB devices this type can open, including additional devices identified by
    /// the given VID/PID pairs.
    ///
    /// Matching devices are included even when default USB discovery would not match them.
    /// Pair this with [`PtpDeviceBuilder::known_devices`] using the same list to open what
    /// you enumerated.
    ///
    /// Like [`list_devices`](Self::list_devices), this never includes virtual devices.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use mtp_rs::ptp::PtpDevice;
    ///
    /// # async fn example() -> Result<(), mtp_rs::ptp::PtpError> {
    /// let known = [(0x1234, 0x5678)]; // custom VID/PID
    /// let devices = PtpDevice::list_devices_with_known(&known)?;
    /// if let Some(dev) = devices.first() {
    ///     let ptp = PtpDevice::builder()
    ///         .known_devices(&known)
    ///         .open_by_location(dev.location_id)
    ///         .await?;
    ///     let _info = ptp.get_device_info().await?;
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn list_devices_with_known(known: &[(u16, u16)]) -> Result<Vec<MtpDeviceInfo>, Error> {
        Ok(NusbTransport::list_mtp_devices_with_known(known)?
            .into_iter()
            .map(MtpDeviceInfo::from_usb)
            .collect())
    }

    /// Open a PTP device at a specific USB location (port).
    pub async fn open_by_location(location_id: u64) -> Result<Self, Error> {
        Self::builder().open_by_location(location_id).await
    }

    /// Open by location with custom timeout.
    #[deprecated(
        since = "0.41.0",
        note = "use `PtpDevice::builder().timeout(timeout).open_by_location(location_id)`"
    )]
    pub async fn open_by_location_with_timeout(
        location_id: u64,
        timeout: Duration,
    ) -> Result<Self, Error> {
        Self::builder()
            .timeout(timeout)
            .open_by_location(location_id)
            .await
    }

    /// Open a PTP device by its serial number.
    pub async fn open_by_serial(serial: &str) -> Result<Self, Error> {
        Self::builder().open_by_serial(serial).await
    }

    /// Open by serial with custom timeout.
    #[deprecated(
        since = "0.41.0",
        note = "use `PtpDevice::builder().timeout(timeout).open_by_serial(serial)`"
    )]
    pub async fn open_by_serial_with_timeout(
        serial: &str,
        timeout: Duration,
    ) -> Result<Self, Error> {
        Self::builder()
            .timeout(timeout)
            .open_by_serial(serial)
            .await
    }

    /// Open the first available PTP device.
    pub async fn open_first() -> Result<Self, Error> {
        Self::builder().open_first().await
    }

    /// Open the first available device with custom timeout.
    #[deprecated(
        since = "0.41.0",
        note = "use `PtpDevice::builder().timeout(timeout).open_first()`"
    )]
    pub async fn open_first_with_timeout(timeout: Duration) -> Result<Self, Error> {
        Self::builder().timeout(timeout).open_first().await
    }

    async fn open_device(
        device_info: crate::transport::UsbDeviceInfo,
        timeout: Duration,
    ) -> Result<Self, Error> {
        let device = device_info.open().map_err(Error::from_nusb)?;
        let transport = NusbTransport::open_with_timeout(device, timeout).await?;
        Ok(Self {
            transport: Arc::new(transport) as Arc<dyn Transport>,
        })
    }

    /// Reset the device's USB transport state without opening a session.
    ///
    /// Sends the USB Still Image Class Device Reset request (`bRequest=0x66`),
    /// clears halted bulk endpoints, and drains stale bulk data. Use this to
    /// recover a device whose PTP state machine is stuck, for example after
    /// a host process died mid-transfer, when every operation fails with
    /// "Transaction ID mismatch" or "expected Response container type"
    /// errors.
    ///
    /// This is the USB transport-level reset, not the in-session
    /// `ResetDevice` (0x1010) PTP operation: it works precisely when the
    /// device is too confused for PTP traffic.
    ///
    /// # Warning: a last resort on Android
    ///
    /// Sending this to a *healthy* Pixel 9 Pro XL permanently killed its MTP
    /// function: Android's `MtpServer` lost its endpoint read (`ECANCELED`, then
    /// `EPIPE`) and never re-armed, while the USB device controller stayed
    /// `configured`, so the phone kept enumerating and answered nothing. Only a
    /// physical replug brought it back (verified on a Pixel 9 Pro XL, with
    /// macOS/nusb and `adb logcat`, 2026-07-21). Reach for it only after spaced
    /// reopens have failed, or on a device that's already unreachable. See
    /// `docs/notes/android-wedges-and-the-reset-kill-switch.md`.
    pub async fn reset_device(&self) -> Result<(), Error> {
        self.transport.reset_device().await
    }

    /// Get device info without opening a session.
    ///
    /// This is the only operation that can be performed without a session.
    pub async fn get_device_info(&self) -> Result<DeviceInfo, Error> {
        // Build GetDeviceInfo command (transaction ID 0 for session-less)
        let cmd = CommandContainer {
            code: OperationCode::GetDeviceInfo,
            transaction_id: 0,
            params: vec![],
        };
        self.transport.send_bulk(&cmd.to_bytes()).await?;

        // Receive the data container(s), then the response. `ContainerReader` handles a
        // container split across bulk transfers and the zero-length packet that can follow it.
        let mut reader = ContainerReader::default();
        let mut data_payload = Vec::new();
        loop {
            let (ct, bytes) = reader.next(self.transport.as_ref()).await?;
            match ct {
                ContainerType::Data => {
                    let container = DataContainer::from_bytes(&bytes)?;
                    data_payload.extend_from_slice(&container.payload);
                }
                ContainerType::Response => {
                    let response = ResponseContainer::from_bytes(&bytes)?;
                    if response.code != ResponseCode::Ok {
                        return Err(Error::Protocol {
                            code: response.code,
                            operation: OperationCode::GetDeviceInfo,
                        });
                    }
                    break;
                }
                _ => {
                    return Err(Error::invalid_data(format!(
                        "Unexpected container type: {:?}",
                        ct
                    )));
                }
            }
        }

        let info = DeviceInfo::from_bytes(&data_payload)?;
        // A session opened from this device shares the transport, so it cancels the same way.
        self.transport
            .set_drain_on_cancel(info.runs_android_mtp_server());
        Ok(info)
    }

    /// Open a PTP session.
    ///
    /// Most operations require a session to be open first.
    pub async fn open_session(&self) -> Result<PtpSession, Error> {
        self.open_session_with_id(1).await
    }

    /// Open a session with a specific session ID.
    pub async fn open_session_with_id(&self, session_id: u32) -> Result<PtpSession, Error> {
        PtpSession::open(Arc::clone(&self.transport), session_id).await
    }
}

/// Builder for configuring and opening a [`PtpDevice`].
///
/// Mirrors [`MtpDeviceBuilder`](crate::mtp::MtpDeviceBuilder) for the USB-only PTP layer:
/// set a custom transfer timeout or extra VID/PID pairs to extend default USB discovery,
/// then open by first device, location, or serial.
#[derive(Debug, Clone)]
pub struct PtpDeviceBuilder {
    timeout: Duration,
    known_devices: Vec<(u16, u16)>,
}

impl PtpDeviceBuilder {
    /// Create a builder with default settings.
    #[must_use]
    pub fn new() -> Self {
        Self {
            timeout: NusbTransport::DEFAULT_TIMEOUT,
            known_devices: Vec::new(),
        }
    }

    /// Set bulk transfer timeout (default: 30 seconds).
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Include additional devices identified by VID/PID pairs in the open-time device scan.
    ///
    /// Extends default USB discovery so `open_first` / `open_by_serial` / `open_by_location`
    /// also accept matching devices with non-standard descriptors. Calling this again replaces
    /// any previously set list. Pair with [`PtpDevice::list_devices_with_known`] using the
    /// same list.
    #[must_use]
    pub fn known_devices(mut self, known: &[(u16, u16)]) -> Self {
        self.known_devices = known.to_vec();
        self
    }

    /// Open the first available PTP device.
    pub async fn open_first(self) -> Result<PtpDevice, Error> {
        let devices = NusbTransport::list_mtp_devices_with_known(&self.known_devices)?;
        let device_info = devices.into_iter().next().ok_or(Error::NoDevice)?;
        PtpDevice::open_device(device_info, self.timeout).await
    }

    /// Open a PTP device at a specific USB location (port).
    pub async fn open_by_location(self, location_id: u64) -> Result<PtpDevice, Error> {
        let devices = NusbTransport::list_mtp_devices_with_known(&self.known_devices)?;
        let device_info = devices
            .into_iter()
            .find(|d| d.location_id == location_id)
            .ok_or(Error::NoDevice)?;
        PtpDevice::open_device(device_info, self.timeout).await
    }

    /// Open a PTP device by its serial number.
    pub async fn open_by_serial(self, serial: &str) -> Result<PtpDevice, Error> {
        let devices = NusbTransport::list_mtp_devices_with_known(&self.known_devices)?;
        let device_info = devices
            .into_iter()
            .find(|d| d.serial_number.as_deref() == Some(serial))
            .ok_or(Error::NoDevice)?;
        PtpDevice::open_device(device_info, self.timeout).await
    }
}

impl Default for PtpDeviceBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ptp::pack::{pack_u16, pack_u16_array, pack_u32};
    use crate::transport::mock::MockTransport;

    #[test]
    fn builder_defaults_and_options() {
        let default = PtpDeviceBuilder::default();
        assert_eq!(default.timeout, NusbTransport::DEFAULT_TIMEOUT);
        assert!(default.known_devices.is_empty());

        let custom = PtpDevice::builder()
            .timeout(Duration::from_secs(45))
            .known_devices(&[(0x1234, 0x5678), (0xABCD, 0xEF01)]);
        assert_eq!(custom.timeout, Duration::from_secs(45));
        assert_eq!(
            custom.known_devices,
            vec![(0x1234, 0x5678), (0xABCD, 0xEF01)]
        );

        let replaced = custom.known_devices(&[(0x9999, 0x0001)]);
        assert_eq!(replaced.known_devices, vec![(0x9999, 0x0001)]);
    }

    #[tokio::test]
    async fn builder_open_absent_device_reports_no_device() {
        let err = PtpDevice::builder()
            .open_by_serial("no-such-device-serial")
            .await
            .err()
            .expect("no USB device has that serial");
        assert!(matches!(err, Error::NoDevice), "got {err:?}");

        let err = PtpDevice::builder()
            .open_by_location(u64::MAX)
            .await
            .err()
            .expect("no USB device has that location");
        assert!(matches!(err, Error::NoDevice), "got {err:?}");
    }

    #[tokio::test]
    #[ignore] // Requires real device
    async fn test_open_first() {
        let device = PtpDevice::open_first().await.unwrap();
        let info = device.get_device_info().await.unwrap();
        println!("Model: {}", info.model);
    }

    #[tokio::test]
    #[ignore] // Requires real device
    async fn test_open_session() {
        let device = PtpDevice::open_first().await.unwrap();
        let session = device.open_session().await.unwrap();

        let info = session.get_device_info().await.unwrap();
        println!("Model: {}", info.model);

        session.close().await.unwrap();
    }

    /// Build a minimal valid DeviceInfo payload (no header).
    fn minimal_device_info_payload() -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&pack_u16(100)); // StandardVersion
        buf.extend_from_slice(&pack_u32(0)); // VendorExtensionID
        buf.extend_from_slice(&pack_u16(0)); // VendorExtensionVersion
        buf.push(0x00); // VendorExtensionDesc (empty string)
        buf.extend_from_slice(&pack_u16(0)); // FunctionalMode
        buf.extend_from_slice(&pack_u16_array(&[])); // OperationsSupported
        buf.extend_from_slice(&pack_u16_array(&[])); // EventsSupported
        buf.extend_from_slice(&pack_u16_array(&[])); // DevicePropertiesSupported
        buf.extend_from_slice(&pack_u16_array(&[])); // CaptureFormats
        buf.extend_from_slice(&pack_u16_array(&[])); // PlaybackFormats
        buf.push(0x00); // Manufacturer (empty)
        buf.push(0x00); // Model (empty)
        buf.push(0x00); // DeviceVersion (empty)
        buf.push(0x00); // SerialNumber (empty)
        buf
    }

    /// Build a 12-byte data container header for GetDeviceInfo.
    fn data_container_header(total_length: u32) -> Vec<u8> {
        let mut buf = Vec::with_capacity(12);
        buf.extend_from_slice(&pack_u32(total_length));
        buf.extend_from_slice(&pack_u16(ContainerType::Data.to_code()));
        buf.extend_from_slice(&pack_u16(OperationCode::GetDeviceInfo.into()));
        buf.extend_from_slice(&pack_u32(0)); // tx_id 0 (session-less)
        buf
    }

    /// Build a 12-byte OK response for GetDeviceInfo (tx_id 0).
    fn ok_response_session_less() -> Vec<u8> {
        let mut buf = Vec::with_capacity(12);
        buf.extend_from_slice(&pack_u32(12));
        buf.extend_from_slice(&pack_u16(ContainerType::Response.to_code()));
        buf.extend_from_slice(&pack_u16(ResponseCode::Ok.into()));
        buf.extend_from_slice(&pack_u32(0));
        buf
    }

    #[tokio::test]
    async fn get_device_info_handles_split_header_and_data() {
        // Regression test: some devices (Garmin Forerunner 955, observed) send
        // the 12-byte container header in one bulk transfer and the payload in
        // a follow-up transfer. The session-less GetDeviceInfo path must
        // accumulate transfers until the full container is received.
        let mock = Arc::new(MockTransport::new());

        let payload = minimal_device_info_payload();
        let total_length = 12 + payload.len() as u32;

        // Split: header in one transfer, payload in another.
        mock.queue_response(data_container_header(total_length));
        mock.queue_response(payload);
        mock.queue_response(ok_response_session_less());

        let device = PtpDevice {
            transport: mock as Arc<dyn Transport>,
        };

        let info = device.get_device_info().await.unwrap();
        assert_eq!(info.standard_version, 100);
    }

    #[tokio::test]
    async fn get_device_info_skips_the_zero_length_packet_after_a_full_read() {
        let mock = Arc::new(MockTransport::new());

        let mut payload = minimal_device_info_payload();
        payload.resize(64 * 1024 - 12, 0);
        let mut container = data_container_header(64 * 1024);
        container.extend_from_slice(&payload);
        mock.queue_response(container);
        mock.queue_response(Vec::new());
        mock.queue_response(ok_response_session_less());

        let device = PtpDevice {
            transport: mock as Arc<dyn Transport>,
        };

        let info = device.get_device_info().await.unwrap();
        assert_eq!(info.standard_version, 100);
    }

    #[tokio::test]
    async fn get_device_info_handles_combined_header_and_data() {
        // Happy path: device sends header and payload as a single bulk transfer.
        let mock = Arc::new(MockTransport::new());

        let payload = minimal_device_info_payload();
        let total_length = 12 + payload.len() as u32;

        let mut combined = data_container_header(total_length);
        combined.extend_from_slice(&payload);
        mock.queue_response(combined);
        mock.queue_response(ok_response_session_less());

        let device = PtpDevice {
            transport: mock as Arc<dyn Transport>,
        };

        let info = device.get_device_info().await.unwrap();
        assert_eq!(info.standard_version, 100);
    }
}
