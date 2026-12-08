//! A device that carries out a copy, move, or delete before it answers, the way an Android phone
//! copies a whole 6 GB file or a folder's tree inside the one transaction (#79): the host waits
//! as `AnswerWait` says, and an answer it stopped waiting for is still owed, so the next
//! operation waits for it rather than sending a command the busy phone won't read.
//!
//! Modeled with `VirtualDeviceConfig::long_operation_answer_delay` and a short
//! `MtpDeviceBuilder::timeout`, so the tests take a second or two, not minutes.

use super::config::{VirtualDeviceConfig, VirtualStorageConfig};
use crate::mtp::{AnswerWait, MtpDevice, ObjectHandle, Storage};
use crate::Error;
use std::path::Path;
use std::time::{Duration, Instant};

/// Short enough that every delay below outlasts it, so a single bulk read would time out.
const BULK_TIMEOUT: Duration = Duration::from_millis(200);

fn device(dir: &Path, serial: &str, android: bool, answer_delay: Duration) -> VirtualDeviceConfig {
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
        android,
        long_operation_answer_delay: answer_delay,
        ..Default::default()
    }
}

/// A phone holding `movie.mp4` and an empty `Backup` folder.
async fn phone(
    dir: &Path,
    serial: &str,
    android: bool,
    answer_delay: Duration,
    wait: AnswerWait,
) -> (MtpDevice, Storage, ObjectHandle, ObjectHandle) {
    std::fs::write(dir.join("movie.mp4"), b"frames").unwrap();
    std::fs::create_dir(dir.join("Backup")).unwrap();
    let device = MtpDevice::builder()
        .timeout(BULK_TIMEOUT)
        .answer_wait(wait)
        .open_virtual(device(dir, serial, android, answer_delay))
        .await
        .unwrap();
    let storage = device.storages().await.unwrap().remove(0);
    let root = storage.list_objects(None).await.unwrap();
    let find = |name: &str| root.iter().find(|o| o.filename == name).unwrap().handle;
    let (movie, backup) = (find("movie.mp4"), find("Backup"));
    (device, storage, movie, backup)
}

#[tokio::test]
async fn a_copy_answered_after_the_bulk_timeout_completes_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let (_device, storage, movie, backup) = phone(
        dir.path(),
        "long-op-copy",
        true,
        Duration::from_secs(1),
        AnswerWait::default(),
    )
    .await;

    let started = Instant::now();
    storage
        .copy_object(movie, backup, None)
        .await
        .expect("the default waits while the device is connected");
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(
        std::fs::read(dir.path().join("Backup/movie.mp4")).unwrap(),
        b"frames"
    );
}

#[tokio::test]
async fn a_move_and_a_delete_answered_late_complete_too() {
    let dir = tempfile::tempdir().unwrap();
    let (_device, storage, movie, backup) = phone(
        dir.path(),
        "long-op-move-delete",
        true,
        Duration::from_millis(600),
        AnswerWait::default(),
    )
    .await;

    storage.move_object(movie, backup, None).await.unwrap();
    assert!(dir.path().join("Backup/movie.mp4").exists());
    storage.delete(backup).await.unwrap();
    assert!(!dir.path().join("Backup").exists());
}

#[tokio::test]
async fn scaled_by_size_waits_while_connected_for_a_copy() {
    // A copy sends no data, so there's nothing to scale a deadline by.
    let dir = tempfile::tempdir().unwrap();
    let (_device, storage, movie, backup) = phone(
        dir.path(),
        "long-op-scaled",
        true,
        Duration::from_secs(1),
        AnswerWait::ScaledBySize,
    )
    .await;

    storage.copy_object(movie, backup, None).await.unwrap();
}

#[tokio::test]
async fn a_missed_deadline_leaves_the_answer_owed_to_the_next_operation() {
    let dir = tempfile::tempdir().unwrap();
    let (_device, storage, movie, backup) = phone(
        dir.path(),
        "long-op-deadline",
        true,
        Duration::from_millis(1500),
        AnswerWait::Within(Duration::from_millis(500)),
    )
    .await;

    let started = Instant::now();
    let err = storage.copy_object(movie, backup, None).await.unwrap_err();
    assert!(matches!(err, Error::NoAnswer), "{err:?}");
    assert!(!err.is_retryable());
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(500),
        "gave up early: {waited:?}"
    );
    assert!(
        waited < Duration::from_millis(1500),
        "waited too long: {waited:?}"
    );

    // The phone is still copying: the next operation waits for that answer first, under the
    // same deadline, and fails the same way while it's owed.
    let err = storage.list_objects(None).await.unwrap_err();
    assert!(matches!(err, Error::NoAnswer), "{err:?}");

    // Once the phone answered, the next operation takes the answer and runs.
    let root = storage.list_objects(None).await.unwrap();
    assert!(root.iter().any(|o| o.filename == "Backup"));
    let backup_items = storage.list_objects(Some(backup)).await.unwrap();
    assert_eq!(backup_items.len(), 1);
}

#[tokio::test]
async fn the_operation_after_a_dropped_copy_waits_for_its_answer() {
    // The issue's scenario: the user presses Cancel during a long copy on the phone, the app
    // drops the future, and the phone keeps copying. The next operation must not send its
    // command behind the copy and time out (#79).
    let dir = tempfile::tempdir().unwrap();
    let (_device, storage, movie, backup) = phone(
        dir.path(),
        "long-op-dropped",
        true,
        Duration::from_secs(1),
        AnswerWait::default(),
    )
    .await;

    let started = Instant::now();
    let copy = storage.copy_object(movie, backup, None);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), copy)
            .await
            .is_err(),
        "the copy can't have answered yet"
    );

    let root = storage
        .list_objects(None)
        .await
        .expect("the listing waits for the copy's answer, then runs");
    assert!(root.iter().any(|o| o.filename == "Backup"));
    assert!(started.elapsed() >= Duration::from_secs(1));
    // And the session is in step: no late answer is left to confuse the next one.
    storage.list_objects(Some(backup)).await.unwrap();
}

#[tokio::test]
async fn on_a_camera_a_missed_deadline_cancels_the_transaction() {
    // Off Android a CLASS_CANCEL really stops the device's work, so recovery sends it and the
    // next operation runs at once.
    let dir = tempfile::tempdir().unwrap();
    let (_device, storage, movie, backup) = phone(
        dir.path(),
        "long-op-camera",
        false,
        Duration::from_secs(30),
        AnswerWait::Within(Duration::from_millis(300)),
    )
    .await;

    let err = storage.copy_object(movie, backup, None).await.unwrap_err();
    assert!(matches!(err, Error::NoAnswer), "{err:?}");
    let started = Instant::now();
    storage.list_objects(None).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
}
