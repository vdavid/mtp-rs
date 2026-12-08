//! A device that answers `SendObject` long after the last byte, the way a Garmin GPS unit did
//! with a 3.6 GB file (Cmdr report ERR-K5BBD): the host waits for the answer past its bulk
//! timeout (while connected by default, or as `AnswerWait` says), and a cancel still ends the
//! wait.
//!
//! Modeled with `VirtualDeviceConfig::send_object_answer_delay` and a short
//! `MtpDeviceBuilder::timeout`, so the tests take a second or two, not minutes.

use super::config::{VirtualDeviceConfig, VirtualStorageConfig};
use crate::mtp::{AnswerWait, MtpDevice, NewObjectInfo, Storage, UploadPacing};
use crate::virtual_device::virtual_device_wedged;
use crate::Error;
use bytes::Bytes;
use std::ops::ControlFlow;
use std::path::Path;
use std::time::{Duration, Instant};

const MIB: usize = 1024 * 1024;

/// A device that isn't Android (no edit operations, CLASS_CANCEL to stop), like a GPS unit.
fn gps_unit(dir: &Path, serial: &str, answer_delay: Duration) -> VirtualDeviceConfig {
    VirtualDeviceConfig {
        serial: serial.into(),
        storages: vec![VirtualStorageConfig {
            description: "Internal Storage".into(),
            capacity: 1024 * 1024 * 1024,
            backing_dir: dir.to_path_buf(),
            read_only: false,
        }],
        event_poll_interval: Duration::ZERO,
        watch_backing_dirs: false,
        android: false,
        send_object_answer_delay: answer_delay,
        ..Default::default()
    }
}

async fn open(config: VirtualDeviceConfig, bulk_timeout: Duration) -> (MtpDevice, Storage) {
    open_waiting(config, bulk_timeout, AnswerWait::default()).await
}

async fn open_waiting(
    config: VirtualDeviceConfig,
    bulk_timeout: Duration,
    wait: AnswerWait,
) -> (MtpDevice, Storage) {
    let device = MtpDevice::builder()
        .timeout(bulk_timeout)
        .answer_wait(wait)
        .open_virtual(config)
        .await
        .unwrap();
    let storage = device.storages().await.unwrap().remove(0);
    (device, storage)
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

fn chunks(data: &[u8]) -> impl futures::Stream<Item = std::io::Result<Bytes>> + Unpin + Send {
    let chunks: Vec<_> = data
        .chunks(256 * 1024)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    futures::stream::iter(chunks)
}

#[tokio::test]
async fn an_answer_after_the_bulk_timeout_still_completes_the_upload() {
    let dir = tempfile::tempdir().unwrap();
    let serial = "late-answer-ok";
    // 8 MiB buys two seconds over the 200 ms base; the device answers after one.
    let config = gps_unit(dir.path(), serial, Duration::from_secs(1));
    let (_device, storage) = open(config, Duration::from_millis(200)).await;
    let data = pattern(8 * MIB);

    let handle = storage
        .upload(
            None,
            NewObjectInfo::file("track.img", data.len() as u64),
            chunks(&data),
        )
        .await
        .expect("the device answered inside the size-scaled wait");

    assert_eq!(std::fs::read(dir.path().join("track.img")).unwrap(), data);
    assert_eq!(
        storage.get_object_info(handle).await.unwrap().size,
        8 * MIB as u64
    );
    assert_eq!(virtual_device_wedged(serial), Some(false));
}

#[tokio::test]
async fn a_device_that_never_answers_ends_with_no_answer_after_data_at_the_size_scaled_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let serial = "late-answer-timeout";
    // 1 MiB buys 250 ms over the 100 ms base, far short of the device's 30 s.
    let config = gps_unit(dir.path(), serial, Duration::from_secs(30));
    let (_device, storage) =
        open_waiting(config, Duration::from_millis(100), AnswerWait::ScaledBySize).await;
    let data = pattern(MIB);

    let started = Instant::now();
    let err = storage
        .upload(
            None,
            NewObjectInfo::file("stuck.img", data.len() as u64),
            chunks(&data),
        )
        .await
        .unwrap_err();

    // Not a plain `Timeout`: every byte went out, so sending them again is no cure.
    assert!(
        matches!(err.source, Error::NoAnswerAfterData),
        "{:?}",
        err.source
    );
    assert!(!err.source.is_retryable());
    assert!(
        err.partial.is_some(),
        "the object exists, so the caller can delete it"
    );
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(350),
        "gave up early: {waited:?}"
    );
    assert!(
        waited < Duration::from_secs(5),
        "waited past the deadline: {waited:?}"
    );
    // The next operation ends the transaction and works.
    storage.list_objects(None).await.unwrap();
}

#[tokio::test]
async fn a_break_while_the_device_stores_the_file_cancels_the_upload() {
    let dir = tempfile::tempdir().unwrap();
    let serial = "late-answer-cancel";
    let config = gps_unit(dir.path(), serial, Duration::from_secs(30));
    let (_device, storage) = open(config, Duration::from_secs(30)).await;
    let data = pattern(MIB);
    let total = data.len() as u64;

    let mut calls_at_the_end = 0;
    let started = Instant::now();
    let err = storage
        .upload_with_progress(
            None,
            NewObjectInfo::file("cancelled.img", total),
            chunks(&data),
            move |p| {
                if p.bytes_transferred < total {
                    return ControlFlow::Continue(());
                }
                // The first call at the end comes with the last chunk; the next one is the
                // wait for the answer asking whether to go on.
                calls_at_the_end += 1;
                if calls_at_the_end > 1 {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
        )
        .await
        .unwrap_err();

    assert!(matches!(err.source, Error::Cancelled), "{:?}", err.source);
    assert!(err.partial.is_some());
    let waited = started.elapsed();
    assert!(
        waited < Duration::from_secs(5),
        "the cancel waited for the device: {waited:?}"
    );
    // The transaction was ended, so the session is clean.
    storage.list_objects(None).await.unwrap();
    assert_eq!(virtual_device_wedged(serial), Some(false));
}

#[tokio::test]
async fn a_stream_that_stops_itself_as_interrupted_is_a_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let config = gps_unit(dir.path(), "late-answer-interrupted", Duration::ZERO);
    let (_device, storage) = open(config, Duration::from_secs(30)).await;
    let stream = futures::stream::iter(vec![
        Ok(Bytes::from_static(b"first")),
        Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "stopped by the caller",
        )),
    ]);

    let err = storage
        .upload_with_pacing(
            None,
            NewObjectInfo::file("stopped.img", 10),
            stream,
            UploadPacing::HeldOpen,
            |_| ControlFlow::Continue(()),
        )
        .await
        .unwrap_err();

    assert!(matches!(err.source, Error::Cancelled), "{:?}", err.source);
}
