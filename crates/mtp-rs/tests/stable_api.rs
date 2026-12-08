//! Pins what a consumer can do with the stable API from outside the crate, with no features on.
//!
//! `#[non_exhaustive]` only bites across a crate boundary, so in-crate unit tests can't notice a
//! caller-built type that lost its way to be built. If a change here is needed to make this
//! compile, it's a breaking change for consumers too.

use mtp_rs::ptp::{self, PtpDevice, PtpDeviceBuilder, PtpError};
use mtp_rs::{
    AnswerWait, Backend, ByteRange, CancelToken, DateTime, DeviceEvent, DownloadPacing, Error,
    FileUpload, HotplugEvent, ListingItem, MtpDevice, MtpDeviceInfo, MtpMatchReason, NewObjectInfo,
    ObjectFormat, ObjectHandle, ObjectInfo, StorageId, UploadPacing, UsbSpeed, UtcOffset,
    DEFAULT_MAX_CANCEL_DELAY, DEFAULT_UPLOAD_WINDOW_TIME,
};

#[test]
fn new_object_info_is_buildable_through_its_constructors() {
    let date = DateTime::new(2026, 10, 30, 12, 0, 0).expect("a real date");

    let file = NewObjectInfo::file("photo.jpg", 1024).with_modified(date);
    assert_eq!(file.modified, Some(date));

    let folder = NewObjectInfo::folder("Pictures");
    assert_eq!(folder.format, Some(ObjectFormat::ASSOCIATION));

    let raw = NewObjectInfo::with_format("data.bin", 1, ObjectFormat::UNDEFINED);
    assert_eq!(raw.size, 1);
}

#[test]
fn date_time_is_buildable_and_settable() {
    let utc = DateTime::from_unix_seconds(1_791_376_200, UtcOffset::UTC).expect("in range");
    assert_eq!(utc.offset, Some(UtcOffset::UTC));

    let mut date = DateTime::new(2026, 10, 30, 12, 0, 0).expect("a real date");
    date.offset = UtcOffset::from_minutes(120);
    assert_eq!(date.to_unix_seconds(), Some(1_793_354_400));
}

#[test]
fn ptp_object_info_is_buildable_from_its_default() {
    // `PtpSession::send_object_info` takes one of these, so camera users have to be able to make it.
    let mut info = ptp::ObjectInfo::default();
    info.filename = "photo.jpg".into();
    info.size = 1024;
    assert!(info.is_file());
}

#[test]
fn id_newtypes_and_input_enums_are_buildable() {
    assert_eq!(ObjectHandle(7).0, 7);
    assert_eq!(StorageId(7).0, 7);
    assert_eq!(ptp::ObjectHandle(7).0, 7);

    let ranges = [
        ByteRange::Full,
        ByteRange::From(1),
        ByteRange::Range { offset: 1, len: 2 },
    ];
    assert_eq!(ranges.len(), 3);

    let pacings = [
        DownloadPacing::HeldOpen,
        DownloadPacing::MaxCancelDelay(std::time::Duration::from_millis(500)),
        DownloadPacing::FixedWindow(1 << 20),
    ];
    assert_eq!(pacings.len(), 3);
    assert_eq!(
        DownloadPacing::default(),
        DownloadPacing::MaxCancelDelay(DEFAULT_MAX_CANCEL_DELAY)
    );

    let upload_pacings = [
        UploadPacing::KeepDates(DEFAULT_UPLOAD_WINDOW_TIME),
        UploadPacing::HeldOpen,
        UploadPacing::MaxWindowTime(std::time::Duration::from_millis(500)),
        UploadPacing::FixedWindow(1 << 20),
    ];
    assert_eq!(upload_pacings.len(), 4);
    // Held open where that keeps the date, windows otherwise (#68).
    assert_eq!(
        UploadPacing::default(),
        UploadPacing::KeepDates(DEFAULT_UPLOAD_WINDOW_TIME)
    );

    let answer_waits = [
        AnswerWait::WhileConnected,
        AnswerWait::Within(std::time::Duration::from_secs(600)),
        AnswerWait::ScaledBySize,
    ];
    assert_eq!(answer_waits.len(), 3);
    // No deadline: a phone copying 6 GB answers when it's done (#79).
    assert_eq!(AnswerWait::default(), AnswerWait::WhileConnected);

    let _ = MtpDevice::builder()
        .backend(Backend::Usb)
        .upload_pacing(UploadPacing::MaxWindowTime(DEFAULT_UPLOAD_WINDOW_TIME))
        .answer_wait(AnswerWait::Within(std::time::Duration::from_secs(600)));

    // The step-by-step upload, used the way a consumer with its own device lock would.
    let _drive = |storage: mtp_rs::Storage, chunk: bytes::Bytes| async move {
        let info = NewObjectInfo::file("a.bin", chunk.len() as u64);
        let mut upload: FileUpload = storage
            .start_upload(None, info, UploadPacing::FixedWindow(1 << 20))
            .await?;
        let _ = (upload.size(), upload.bytes_written(), upload.handle());
        let _ = (upload.holds_session(), upload.is_windowed());
        upload.write_chunk(chunk).await?;
        let handle: ObjectHandle = upload.finish().await?;
        Ok::<_, mtp_rs::UploadError>(handle)
    };
    let _cancel = |upload: FileUpload| async move {
        let partial: Option<ObjectHandle> = upload.cancel().await;
        partial
    };
    assert!(!CancelToken::new().is_cancelled());
}

#[test]
fn output_types_are_readable_through_root_paths() {
    let info = ObjectInfo::default();
    assert!(info.filename.is_empty());

    let caps = mtp_rs::Capabilities::default();
    assert!(!caps.supports_windowed_upload);

    let item = ListingItem::Object(info);
    assert!(item.object().is_some());

    // These two stay exhaustive on purpose: a new variant must be a compile error here. See their
    // doc comments for why.
    let _describe_item = |item: ListingItem| match item {
        ListingItem::Object(_) => "object",
        ListingItem::Skipped(_) => "skipped",
    };
    let _describe_hotplug = |event: HotplugEvent| match event {
        HotplugEvent::Arrived(_) => "arrived",
        HotplugEvent::Left(_) => "left",
    };

    // Exhaustive-looking matches need the wildcard: new variants aren't a break.
    let _describe_event = |event: DeviceEvent| match event {
        DeviceEvent::DeviceReset => "reset",
        _ => "other",
    };
    let _describe_speed = |speed: UsbSpeed| match speed {
        UsbSpeed::High => "USB 2",
        _ => "other",
    };
    assert_eq!(MtpMatchReason::KnownVidPid.as_str(), "known_vid_pid");
}

/// Both layers enumerate into the same type, then open by what it reports, with no raw types.
#[test]
fn enumerate_then_open_needs_no_raw_types() {
    fn pick(devices: &[MtpDeviceInfo]) -> Option<u64> {
        devices.first().map(|d| d.location_id)
    }
    assert!(MtpDevice::list_devices().is_ok());
    let devices = PtpDevice::list_devices().expect("enumerating works without a device");
    let _ = pick(&devices);

    let known = [(0x1234, 0x5678)];
    let known_devices =
        PtpDevice::list_devices_with_known(&known).expect("enumerating with known VID/PIDs works");
    let _ = pick(&known_devices);

    let _mtp_open = |location_id: u64| MtpDevice::builder().open_by_location(location_id);
    let _ptp_open = |location_id: u64| PtpDevice::open_by_location(location_id);
    let _ptp_builder_open = |location_id: u64| {
        PtpDevice::builder()
            .known_devices(&known)
            .timeout(std::time::Duration::from_secs(10))
            .open_by_location(location_id)
    };
    let _ptp_builder_serial = |serial: &'static str| {
        PtpDeviceBuilder::default()
            .known_devices(&known)
            .open_by_serial(serial)
    };
    let _ptp_builder_first = || PtpDevice::builder().known_devices(&known).open_first();
}

#[test]
fn a_low_level_error_converts_to_the_neutral_one() {
    let neutral: Error = PtpError::Timeout.into();
    assert!(matches!(neutral, Error::Timeout));
}
