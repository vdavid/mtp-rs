//! Integration tests for mtp-rs.
//!
//! Requires a real MTP device (Android phone, Kindle, Garmin watch, etc.)
//! connected via USB. MTP only supports one operation at a time, so use
//! `--test-threads=1`.
//!
//! ```sh
//! # Read-only tests (safe):
//! cargo test --test integration readonly -- --ignored --nocapture --test-threads=1
//!
//! # Destructive tests (writes to device):
//! cargo test --test integration destructive -- --ignored --nocapture --test-threads=1
//!
//! # All tests (skip slow ones):
//! cargo test --test integration -- --ignored --nocapture --test-threads=1 --skip slow
//! ```
//!
//! A test skips on a timeout or a missing device only until the device has
//! answered once in the run. After that the same error fails the test, since it
//! means an earlier test left the device wedged (#43). Another app holding the
//! device always skips.
//!
//! One test is opt-in: `test_drop_mid_stream_then_software_reconnect` poisons
//! the session on purpose and can wedge some camera firmware until a USB
//! replug, so it only runs with `MTP_RUN_DROP_RECOVERY=1`.
//!
//! ## Picking a writable folder
//!
//! Destructive tests need a folder they can write into. By default they walk a
//! priority list of common folder names (`Download`, `Downloads`, `Music`,
//! `Documents`, `documents`, `Pictures`, `Audiobooks`, `Podcasts`) and use the
//! first one that exists in the storage root. If your device exposes a
//! differently-named folder, override the list with `MTP_TEST_FOLDER`:
//!
//! ```sh
//! MTP_TEST_FOLDER=Internal cargo test --test integration destructive -- --ignored ...
//! ```
//!
//! A value with a `/` is a path from the storage root, so a run can stay in a folder of its own:
//! `MTP_TEST_FOLDER=Download/mtprs-test` (create it first).
//!
//! When no match is found on a writable storage, destructive tests fail and name the root's
//! folders, since a skip would count as a pass (#93). A read-only storage skips.
//!
//! `test_ptp_device` opens the device over raw PTP. On Windows that needs a WinUSB-bound device
//! (a camera bound with Zadig), so with a phone on WPD it skips and says why.
//!
//! ## Picking a file for download tests
//!
//! Download tests search for a file in a size range: common folders first,
//! then a recursive streaming search that stops at the first match. The find
//! is cached across tests in the run. On devices where even that is slow, or
//! to pin a specific file, set `MTP_TEST_READFILE` to a `/`-separated path
//! from the storage root and no searching happens at all:
//!
//! ```sh
//! MTP_TEST_READFILE=/DCIM/111_PANA/P1110001.JPG cargo test --test integration -- --ignored ...
//! ```
//!
//! ## Comparing the two listing paths
//!
//! `test_prop_list_listing_matches_per_handle` lists one folder with
//! `GetObjectPropList` and again with one `GetObjectInfo` per child (two
//! sessions), checks both agree field by field, and prints both timings. It
//! reads only. It lists `DCIM/Camera` when there is one, else the writable test
//! folder; pick another with `MTP_TEST_LIST_FOLDER`, a `/`-separated path from
//! the storage root:
//!
//! ```sh
//! MTP_TEST_LIST_FOLDER=/Pictures/Screenshots cargo test --test integration prop_list -- --ignored --nocapture
//! ```
//!
//! ## The >4 GiB round trip
//!
//! `test_big_file_over_4gib_round_trip` needs a second gate on top of
//! `#[ignore]`: `MTP_TEST_BIG_FILE=1`. Without it the test returns early, so a
//! plain `--ignored` sweep never writes gigabytes to someone's phone. It
//! defaults to 4 GiB + 64 MiB, overridable in bytes via
//! `MTP_TEST_BIG_FILE_SIZE`:
//!
//! ```sh
//! MTP_TEST_BIG_FILE=1 cargo test --test integration -- --ignored --nocapture big_file
//! ```

use mtp_rs::mtp::Storage;
use mtp_rs::{ByteRange, DownloadPacing, ListingItem, ObjectHandle};

/// Whether an opt-in env flag is enabled. True only for truthy values
/// (`1`/`true`/`yes`/`on`, case-insensitive), so `VAR=0` means off, not "defined
/// so on" (which is what a bare presence check would wrongly do).
fn env_enabled(name: &str) -> bool {
    matches!(
        std::env::var(name)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Bulk-transfer timeout for E2E device opens, read from `MTP_TEST_TIMEOUT_SECS`
/// (default 30). Set it low (for example `MTP_TEST_TIMEOUT_SECS=2`) so a wedged
/// or absent device skips fast instead of stalling 30s per operation. The
/// library default is unchanged, so consumers and CI keep 30s unless they opt in.
fn test_timeout() -> std::time::Duration {
    let secs = std::env::var("MTP_TEST_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&s| s > 0)
        .unwrap_or(30);
    std::time::Duration::from_secs(secs)
}

/// Open the first MTP device with the E2E test timeout (see [`test_timeout`]).
///
/// Logs when the open starts and how long it took, so a stall between two tests shows whether
/// it's the open or the previous test's device closing (#43: a ~3.5-minute wait on Windows).
async fn open_test_mtp() -> Result<mtp_rs::mtp::MtpDevice, mtp_rs::Error> {
    println!("{} Opening device...", elapsed_timestamp());
    let started = Instant::now();
    let result = mtp_rs::mtp::MtpDevice::builder()
        .timeout(test_timeout())
        .open_first()
        .await;
    println!(
        "{} Open took {:.2} s ({})",
        elapsed_timestamp(),
        started.elapsed().as_secs_f64(),
        if result.is_ok() { "ok" } else { "failed" }
    );
    note_device_seen(&result);
    result
}

/// Open the first PTP device with the E2E test timeout (see [`test_timeout`]).
async fn open_test_ptp() -> Result<mtp_rs::ptp::PtpDevice, mtp_rs::ptp::PtpError> {
    let result = mtp_rs::ptp::PtpDevice::builder()
        .timeout(test_timeout())
        .open_first()
        .await;
    note_device_seen(&result);
    result
}
use serial_test::serial;
use std::time::Instant;

/// Global test start time - initialized lazily on first use
static TEST_START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Get the elapsed time since tests started, formatted as [HH:MM:SS.mmm]
fn elapsed_timestamp() -> String {
    let start = TEST_START.get_or_init(Instant::now);
    let elapsed = start.elapsed();
    let total_secs = elapsed.as_secs();
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    let millis = elapsed.subsec_millis();
    format!("[{:02}:{:02}:{:02}.{:03}]", hours, minutes, seconds, millis)
}

/// Timestamped logging macro
macro_rules! tlog {
    ($($arg:tt)*) => {{
        // Initialize start time on first log
        let _ = TEST_START.get_or_init(Instant::now);
        println!("{} {}", $crate::elapsed_timestamp(), format_args!($($arg)*));
    }};
}

/// Handle device errors gracefully: skip the test on a setup problem, panic on others
/// (see [`should_skip`]).
macro_rules! try_device {
    ($expr:expr, $context:expr) => {
        match $expr {
            Ok(v) => v,
            Err(e) => {
                // Normalize to the neutral error so the helpers work for both
                // high-level (`mtp::Error`) and low-level (`ptp::PtpError`) calls.
                let e: mtp_rs::Error = e.into();
                skip_or_fail($context, &e);
                return;
            }
        }
    };
}

/// Borrow the first storage, or skip the test cleanly when the device reports
/// none. An opened device with zero storages is a half-authorized or still-
/// settling phone (unlock it and grant "Allow access to phone data"), not a test
/// failure, so skip like a hardware error instead of panicking on `storages[0]`.
macro_rules! first_storage {
    (mut $storages:expr) => {
        match $storages.first_mut() {
            Some(s) => s,
            None => {
                tlog!("SKIPPING: device reports no storages (unlock the phone and grant 'Allow access to phone data')");
                return;
            }
        }
    };
    ($storages:expr) => {
        match $storages.first() {
            Some(s) => s,
            None => {
                tlog!("SKIPPING: device reports no storages (unlock the phone and grant 'Allow access to phone data')");
                return;
            }
        }
    };
}

fn is_hardware_error(e: &mtp_rs::Error) -> bool {
    use mtp_rs::Error;
    matches!(e, Error::Timeout | Error::NoDevice | Error::Disconnected) || e.is_exclusive_access()
}

/// Set once any test in this run opens the device.
static DEVICE_SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn note_device_seen<T, E>(result: &Result<T, E>) {
    if result.is_ok() {
        DEVICE_SEEN.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Whether a device error skips the test rather than failing it.
///
/// A timeout or a missing device is a setup problem (phone locked, cable out) only until the
/// device has answered once in this run. After that it means an earlier test wedged the phone,
/// and skipping would report the rest of the run as passed (#43). Another app holding the
/// device stays a skip either way: on macOS `ptpcamerad` can grab it between tests.
fn should_skip(e: &mtp_rs::Error, device_seen: bool) -> bool {
    e.is_exclusive_access() || (is_hardware_error(e) && !device_seen)
}

/// Skip on a setup problem (see [`should_skip`]), panic on anything else.
fn skip_or_fail(context: &str, e: &mtp_rs::Error) {
    if should_skip(e, DEVICE_SEEN.load(std::sync::atomic::Ordering::Relaxed)) {
        tlog!("SKIPPING: {} - {:?}", context, e);
        print_device_help(e);
    } else if is_hardware_error(e) {
        panic!(
            "{context} failed: {e:?}. The device answered earlier in this run, so an earlier test \
             probably left it wedged"
        );
    } else {
        panic!("{context} failed: {e:?}");
    }
}

#[test]
fn hardware_errors_skip_until_the_device_has_answered() {
    use mtp_rs::Error;
    for e in [Error::Timeout, Error::NoDevice, Error::Disconnected] {
        assert!(should_skip(&e, false), "{e:?} before any open");
        assert!(!should_skip(&e, true), "{e:?} after a successful open");
    }
}

#[test]
fn exclusive_access_always_skips_and_other_errors_never_do() {
    use mtp_rs::Error;
    assert!(should_skip(&Error::ExclusiveAccess, false));
    assert!(should_skip(&Error::ExclusiveAccess, true));
    let other = Error::invalid_data("expected Response container type (3), got 45616");
    assert!(!should_skip(&other, false));
    assert!(!should_skip(&other, true));
}

/// Whether a raw PTP open failed because the OS driver owns the device. On Windows a phone is
/// bound to WPD's MTP driver, so nusb can't claim its interface and the open fails `Unsupported`;
/// only a WinUSB-bound device (a camera bound with Zadig) speaks raw PTP there.
fn raw_ptp_unreachable(e: &mtp_rs::Error) -> bool {
    cfg!(windows) && matches!(e, mtp_rs::Error::Unsupported)
}

#[test]
fn only_an_unsupported_open_on_windows_means_raw_ptp_is_unreachable() {
    use mtp_rs::Error;
    assert_eq!(raw_ptp_unreachable(&Error::Unsupported), cfg!(windows));
    assert!(!raw_ptp_unreachable(&Error::Timeout));
    assert!(!raw_ptp_unreachable(&Error::NoDevice));
}

fn print_device_help(e: &mtp_rs::Error) {
    use mtp_rs::Error;
    match e {
        Error::Timeout => {
            tlog!("  Check: phone unlocked? USB authorized? Cable connected?");
        }
        Error::NoDevice => {
            tlog!("  Check: phone connected? Set to MTP/File Transfer mode?");
        }
        Error::Disconnected => {
            tlog!("  Check: cable secure? Phone didn't sleep?");
        }
        _ if e.is_exclusive_access() => {
            tlog!("  Close other apps (file managers, Photos, Android File Transfer)");
        }
        _ => {}
    }
}

/// Search common Android folders for a file in the given size range.
/// Returns (handle, size, filename) if found.
async fn find_file_in_common_folders(
    storage: &Storage,
    min_size: u64,
    max_size: u64,
) -> Option<(ObjectHandle, u64, String)> {
    let root_objects = storage.list_objects(None).await.ok()?;

    let common_folders = [
        "Download",
        "Downloads",
        "DCIM",
        "Pictures",
        "Music",
        "Documents",
    ];

    for folder_name in &common_folders {
        let Some(folder) = root_objects
            .iter()
            .find(|o| o.is_folder() && o.filename == *folder_name)
        else {
            continue;
        };

        let objects = storage
            .list_objects(Some(folder.handle))
            .await
            .unwrap_or_default();

        // For DCIM, also check Camera subfolder
        let objects_to_check = if *folder_name == "DCIM" {
            if let Some(camera) = objects
                .iter()
                .find(|o| o.is_folder() && o.filename == "Camera")
            {
                storage
                    .list_objects(Some(camera.handle))
                    .await
                    .unwrap_or_default()
            } else {
                objects
            }
        } else {
            objects
        };

        if let Some(f) = objects_to_check
            .iter()
            .find(|o| o.is_file() && o.size > min_size && o.size < max_size)
        {
            return Some((f.handle, f.size, f.filename.clone()));
        }
    }
    None
}

/// Cache of the last file found by [`find_suitable_file`], shared across
/// tests in one suite run. Searching can take 10+ minutes on devices with
/// slow per-object metadata fetches (PTP cameras), so doing it once is a big
/// win. The handle is re-verified against the device before reuse, since
/// every test opens its own session.
static FOUND_FILE_CACHE: std::sync::Mutex<Option<(ObjectHandle, u64, String)>> =
    std::sync::Mutex::new(None);

/// Resolve the `MTP_TEST_READFILE` override: a `/`-separated path from the
/// storage root, for example `/DCIM/111_PANA/P1110001.JPG`. Skips all
/// searching. Returns `None` (with a log line) when the path doesn't resolve.
async fn resolve_readfile_override(
    storage: &Storage,
    path: &str,
) -> Option<(ObjectHandle, u64, String)> {
    let mut parent: Option<ObjectHandle> = None;
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let (last, folders) = segments.split_last()?;

    for segment in folders {
        let objects = match storage.list_objects(parent).await {
            Ok(o) => o,
            Err(e) => {
                tlog!("MTP_TEST_READFILE: listing '{}' failed: {:?}", segment, e);
                return None;
            }
        };
        let Some(folder) = objects
            .iter()
            .find(|o| o.is_folder() && o.filename == *segment)
        else {
            tlog!("MTP_TEST_READFILE: folder '{}' not found", segment);
            return None;
        };
        parent = Some(folder.handle);
    }

    // Stream the final folder so we can stop at the name match instead of
    // fetching metadata for every sibling.
    let mut listing = match storage.list_objects_stream(parent).await {
        Ok(l) => l,
        Err(e) => {
            tlog!("MTP_TEST_READFILE: listing final folder failed: {:?}", e);
            return None;
        }
    };
    while let Some(result) = listing.next().await {
        match result {
            Ok(ListingItem::Object(obj)) if obj.is_file() && obj.filename == *last => {
                return Some((obj.handle, obj.size, obj.filename));
            }
            Ok(ListingItem::Object(_)) => {}
            Ok(ListingItem::Skipped(skipped)) => {
                tlog!(
                    "MTP_TEST_READFILE: handle {} unreadable: {}",
                    skipped.handle.0,
                    skipped.error
                );
            }
            Err(e) => {
                tlog!("MTP_TEST_READFILE: object fetch failed: {:?}", e);
                return None;
            }
        }
    }
    tlog!("MTP_TEST_READFILE: file '{}' not found", last);
    None
}

/// Breadth-first streaming search with early exit: returns the first file in
/// the size range, checking objects as their metadata arrives instead of
/// listing the whole storage first. On cameras with hundreds of photos this
/// returns in seconds where a full recursive listing takes 10+ minutes.
async fn find_file_recursive_early_exit(
    storage: &Storage,
    min_size: u64,
    max_size: u64,
) -> Option<(ObjectHandle, u64, String)> {
    let mut to_visit: std::collections::VecDeque<Option<ObjectHandle>> =
        std::collections::VecDeque::from([None]);

    while let Some(parent) = to_visit.pop_front() {
        let mut listing = match storage.list_objects_stream(parent).await {
            Ok(l) => l,
            Err(e) => {
                tlog!("Listing folder failed: {:?}", e);
                continue;
            }
        };
        while let Some(result) = listing.next().await {
            match result {
                Ok(ListingItem::Object(obj)) => {
                    if obj.is_file() && obj.size > min_size && obj.size < max_size {
                        return Some((obj.handle, obj.size, obj.filename));
                    }
                    if obj.is_folder() {
                        to_visit.push_back(Some(obj.handle));
                    }
                }
                Ok(ListingItem::Skipped(skipped)) => {
                    tlog!("Handle {} unreadable: {}", skipped.handle.0, skipped.error);
                }
                Err(e) => {
                    tlog!("Object fetch failed: {:?}", e);
                    return None;
                }
            }
        }
    }
    None
}

/// Find a suitable file for download tests.
///
/// Resolution order:
/// 1. `MTP_TEST_READFILE` env override (exact path, no searching)
/// 2. Cache from an earlier test in this run (re-verified against the device)
/// 3. Common folders (fast)
/// 4. Recursive streaming search with early exit (slow, but stops at the
///    first match)
async fn find_suitable_file(
    storage: &Storage,
    min_size: u64,
    max_size: u64,
) -> Option<(ObjectHandle, u64, String)> {
    if let Ok(path) = std::env::var("MTP_TEST_READFILE") {
        tlog!("Using MTP_TEST_READFILE={}", path);
        let found = resolve_readfile_override(storage, &path).await?;
        if found.1 > min_size && found.1 < max_size {
            return Some(found);
        }
        tlog!(
            "MTP_TEST_READFILE file is {} bytes, outside the {}-{} range, skipping",
            found.1,
            min_size,
            max_size
        );
        return None;
    }

    // Reuse an earlier find if it fits this test's range and still resolves.
    let cached = FOUND_FILE_CACHE.lock().unwrap().clone();
    if let Some((handle, size, name)) = cached {
        if size > min_size && size < max_size {
            if let Ok(info) = storage.get_object_info(handle).await {
                if info.size == size && info.filename == name {
                    tlog!("Reusing cached file: {} ({} bytes)", name, size);
                    return Some((handle, size, name));
                }
            }
        }
    }

    let found = if let Some(result) = find_file_in_common_folders(storage, min_size, max_size).await
    {
        Some(result)
    } else {
        tlog!("No file in common folders, trying recursive search (early-exit)...");
        find_file_recursive_early_exit(storage, min_size, max_size).await
    };

    if let Some(f) = &found {
        *FOUND_FILE_CACHE.lock().unwrap() = Some(f.clone());
    }
    found
}

/// Find a writable folder at storage root for destructive tests.
///
/// If `MTP_TEST_FOLDER` is set, look for that folder name only. A value with a `/` is a path
/// from the storage root (`Download/mtprs-test`), so destructive runs can stay in a folder of
/// their own. Otherwise walk a priority list covering Android, Kindle, and Garmin
/// devices and return the first match. Returns `(handle, name)`.
async fn find_writable_folder(storage: &Storage) -> Option<(ObjectHandle, String)> {
    let override_name = std::env::var("MTP_TEST_FOLDER").ok();
    if let Some(path) = override_name.as_deref().filter(|p| p.contains('/')) {
        let handle = resolve_folder(storage, path).await;
        if handle.is_none() {
            tlog!(
                "MTP_TEST_FOLDER='{}' is set, but no folder at that path",
                path
            );
        }
        return handle.map(|h| (h, path.to_string()));
    }

    let root_objects = storage.list_objects(None).await.ok()?;

    let candidates: Vec<String> = if let Some(name) = &override_name {
        vec![name.clone()]
    } else {
        [
            "Download",   // Android (most common)
            "Downloads",  // Android (alt)
            "Music",      // Android, Garmin music-capable watches
            "Documents",  // Android (capitalized)
            "documents",  // Kindle (lowercase)
            "Pictures",   // Android
            "Audiobooks", // Garmin
            "Podcasts",   // Garmin
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect()
    };

    for name in &candidates {
        if let Some(folder) = root_objects
            .iter()
            .find(|o| o.is_folder() && o.filename == *name)
        {
            return Some((folder.handle, folder.filename.clone()));
        }
    }

    if let Some(name) = &override_name {
        tlog!(
            "MTP_TEST_FOLDER='{}' is set, but no folder by that name at storage root",
            name
        );
    }
    None
}

/// [`find_writable_folder`] for a destructive test, which can't check anything without one.
///
/// A read-only storage skips. A writable one with no matching folder fails the test: a skip there
/// counts as a pass, and a whole destructive run of them once hid that the suite had opened the
/// wrong device (#93). The panic names the root's folders so the fix (`MTP_TEST_FOLDER`) is one
/// look away.
async fn require_writable_folder(storage: &Storage) -> Option<(ObjectHandle, String)> {
    if let Some(found) = find_writable_folder(storage).await {
        tlog!("Using writable folder: {}", found.1);
        return Some(found);
    }
    if !storage.info().is_writable {
        tlog!("SKIPPING: the first storage is read-only");
        return None;
    }
    let root_folders: Vec<String> = match storage.list_objects(None).await {
        Ok(objects) => objects
            .into_iter()
            .filter(|o| o.is_folder())
            .map(|o| o.filename)
            .collect(),
        Err(e) => vec![format!("(listing the root failed: {e:?})")],
    };
    panic!(
        "no writable test folder on a writable storage, so this destructive test can't run. \
         Set MTP_TEST_FOLDER to one of the root's folders: {root_folders:?}"
    );
}

/// Resolve a `/`-separated folder path from the storage root to its handle.
async fn resolve_folder(storage: &Storage, path: &str) -> Option<ObjectHandle> {
    let mut parent = None;
    for segment in path.split('/').filter(|s| !s.is_empty()) {
        let objects = storage.list_objects(parent).await.ok()?;
        let folder = objects
            .iter()
            .find(|o| o.is_folder() && o.filename == segment)?;
        parent = Some(folder.handle);
    }
    parent
}

/// The folder the prop-list comparison lists: `MTP_TEST_LIST_FOLDER` (a `/`-separated path
/// from the storage root) if set, else `DCIM/Camera`, else the writable test folder.
async fn pick_listing_folder(storage: &Storage) -> Option<(ObjectHandle, String)> {
    if let Ok(path) = std::env::var("MTP_TEST_LIST_FOLDER") {
        let handle = resolve_folder(storage, &path).await;
        if handle.is_none() {
            tlog!(
                "MTP_TEST_LIST_FOLDER='{}' doesn't resolve to a folder",
                path
            );
        }
        return handle.map(|h| (h, path));
    }
    if let Some(handle) = resolve_folder(storage, "DCIM/Camera").await {
        return Some((handle, "DCIM/Camera".to_string()));
    }
    find_writable_folder(storage).await
}

/// Read-only tests that don't modify the device.
mod readonly {
    use super::*;
    use mtp_rs::mtp::MtpDevice;
    use std::time::Duration;

    #[test]
    #[serial]
    fn test_list_devices() {
        let devices = MtpDevice::list_devices().expect("USB subsystem error");
        tlog!("Found {} MTP device(s)", devices.len());
        for dev in &devices {
            tlog!(
                "  {} {} ({:04x}:{:04x}) location={:08x}",
                dev.manufacturer.as_deref().unwrap_or("?"),
                dev.product.as_deref().unwrap_or("?"),
                dev.vendor_id,
                dev.product_id,
                dev.location_id
            );
        }
    }

    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_device_connection() {
        let device = try_device!(crate::open_test_mtp().await, "open device");
        let info = device.device_info();
        tlog!(
            "Connected: {} {} ({})",
            info.manufacturer,
            info.model,
            info.serial_number
        );
        assert!(!info.manufacturer.is_empty());
        assert!(!info.model.is_empty());
        device.close().await.expect("close failed");
    }

    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_list_storages() {
        let device = try_device!(crate::open_test_mtp().await, "open device");
        let storages = try_device!(device.storages().await, "get storages");
        tlog!("Found {} storage(s)", storages.len());
        // Skip cleanly rather than fail on a half-authorized/settling phone.
        let _ = first_storage!(storages);

        for storage in &storages {
            let info = storage.info();
            tlog!(
                "  {} - {:.2} GB free / {:.2} GB total",
                info.description,
                info.free_space as f64 / 1e9,
                info.total_capacity as f64 / 1e9
            );
        }
    }

    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_list_root_folder() {
        let device = try_device!(crate::open_test_mtp().await, "open device");
        let storages = try_device!(device.storages().await, "get storages");
        let storage = first_storage!(storages);

        let objects = try_device!(storage.list_objects(None).await, "list root");
        tlog!("Root contains {} objects", objects.len());

        for obj in objects.iter().take(20) {
            let kind = if obj.is_folder() { "DIR " } else { "FILE" };
            let size = if obj.is_folder() {
                "-".to_string()
            } else {
                format!("{}", obj.size)
            };
            tlog!("  {} {:>12} {}", kind, size, obj.filename);
        }
        if objects.len() > 20 {
            tlog!("  ... and {} more", objects.len() - 20);
        }

        assert!(objects.iter().any(|o| o.is_folder()));
    }

    /// One session's listing of the comparison folder: the folder's handle in that session,
    /// what it listed, and how long the listing took.
    async fn list_folder_once(
        use_prop_list: bool,
    ) -> Option<(ObjectHandle, Vec<mtp_rs::ObjectInfo>, Duration)> {
        let device = MtpDevice::builder()
            .timeout(crate::test_timeout())
            .use_object_prop_list(use_prop_list)
            .open_first()
            .await
            .map_err(|e| tlog!("SKIPPING: open device - {:?}", e))
            .ok()?;
        let storages = device
            .storages()
            .await
            .map_err(|e| tlog!("SKIPPING: get storages - {:?}", e))
            .ok()?;
        let storage = storages.first()?;
        let Some((folder, path)) = pick_listing_folder(storage).await else {
            tlog!("SKIPPING: no folder to list (set MTP_TEST_LIST_FOLDER)");
            return None;
        };
        if !use_prop_list {
            // Asks only GetObjectHandles: warms the device's directory cache, so the timed
            // listing below isn't charged for the device's first scan of the folder.
            drop(storage.list_objects_stream(Some(folder)).await);
        }
        let started = Instant::now();
        let objects = storage
            .list_objects(Some(folder))
            .await
            .unwrap_or_else(|e| panic!("listing {path} failed: {e:?}"));
        let elapsed = started.elapsed();
        tlog!(
            "{}: {} objects in {path} in {:.2?}",
            if use_prop_list {
                "GetObjectPropList"
            } else {
                "per handle"
            },
            objects.len(),
            elapsed
        );
        device.close().await.ok();
        Some((folder, objects, elapsed))
    }

    /// Lists one folder with and without `GetObjectPropList` and checks both report the
    /// same objects field by field. Prints both timings. Read-only.
    ///
    /// `created` is compared only where the prop-list listing has one: Android serves no
    /// `DateCreated` in a prop list (its `GetObjectInfo` reports the modified time there), so
    /// a `None` on that side is reported, not failed. Image dimensions aren't compared, since
    /// prop-list listings leave them at 0 by design.
    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_prop_list_listing_matches_per_handle() {
        let Some((per_handle_folder, per_handle, slow)) = list_folder_once(false).await else {
            return;
        };
        let Some((prop_list_folder, prop_list, fast)) = list_folder_once(true).await else {
            return;
        };
        tlog!(
            "Speedup: {:.1}x",
            slow.as_secs_f64() / fast.as_secs_f64().max(1e-6)
        );

        let by_name = |objects: &[mtp_rs::ObjectInfo]| {
            let mut map = std::collections::BTreeMap::new();
            for o in objects {
                assert!(
                    map.insert(o.filename.clone(), o.clone()).is_none(),
                    "duplicate name {} in one listing",
                    o.filename
                );
            }
            map
        };
        let (a, b) = (by_name(&per_handle), by_name(&prop_list));
        let only_a: Vec<_> = a.keys().filter(|k| !b.contains_key(*k)).collect();
        let only_b: Vec<_> = b.keys().filter(|k| !a.contains_key(*k)).collect();
        assert!(
            only_a.is_empty() && only_b.is_empty(),
            "only per handle: {only_a:?}; only prop list: {only_b:?}"
        );

        let mut differences = Vec::new();
        let mut created_missing = 0;
        for (name, x) in &a {
            let y = &b[name];
            let mut differ = |field: &str, same: bool, detail: String| {
                if !same {
                    differences.push(format!("{name}: {field} {detail}"));
                }
            };
            differ(
                "size",
                x.size == y.size,
                format!("{} vs {}", x.size, y.size),
            );
            differ(
                "format",
                x.format == y.format,
                format!("{:?} vs {:?}", x.format, y.format),
            );
            differ(
                "folder",
                x.is_folder() == y.is_folder(),
                format!("{} vs {}", x.is_folder(), y.is_folder()),
            );
            differ(
                "parent",
                x.parent == per_handle_folder && y.parent == prop_list_folder,
                format!("{:?} vs {:?}", x.parent, y.parent),
            );
            differ(
                "storage",
                x.storage_id == y.storage_id,
                format!("{:?} vs {:?}", x.storage_id, y.storage_id),
            );
            differ(
                "modified",
                x.modified == y.modified,
                format!("{:?} vs {:?}", x.modified, y.modified),
            );
            match (&x.created, &y.created) {
                (Some(_), None) => created_missing += 1,
                (x_created, y_created) => differ(
                    "created",
                    x_created == y_created,
                    format!("{x_created:?} vs {y_created:?}"),
                ),
            }
        }
        if created_missing > 0 {
            tlog!(
                "{created_missing} object(s) have a creation date per handle but none via \
                 GetObjectPropList (expected on Android)"
            );
        }
        for difference in differences.iter().take(20) {
            tlog!("  DIFF {difference}");
        }
        assert!(
            differences.is_empty(),
            "{} field difference(s) between the two listings",
            differences.len()
        );
    }

    /// SLOW: Lists ALL objects recursively. Set MTP_RUN_SLOW_TESTS=1 to run.
    #[tokio::test]
    #[ignore]
    #[serial]
    async fn slow_test_list_recursive() {
        if !env_enabled("MTP_RUN_SLOW_TESTS") {
            tlog!("SKIPPING slow_test_list_recursive (set MTP_RUN_SLOW_TESTS=1 to run)");
            return;
        }

        let device = try_device!(crate::open_test_mtp().await, "open device");
        let storages = try_device!(device.storages().await, "get storages");
        let storage = first_storage!(storages);

        tlog!("Starting recursive listing (may take several minutes)...");
        let objects = try_device!(storage.list_objects_recursive(None).await, "recursive list");

        let folders = objects.iter().filter(|o| o.is_folder()).count();
        let files = objects.iter().filter(|o| o.is_file()).count();
        tlog!(
            "Total: {} objects ({} folders, {} files)",
            objects.len(),
            folders,
            files
        );
    }

    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_download_with_progress() {
        let device = try_device!(crate::open_test_mtp().await, "open device");
        let storages = try_device!(device.storages().await, "get storages");
        let storage = first_storage!(storages);

        tlog!("Searching for file (100KB-10MB)...");
        let Some((handle, file_size, file_name)) =
            find_suitable_file(storage, 100_000, 10_000_000).await
        else {
            tlog!("No suitable file found, skipping");
            return;
        };
        tlog!("Downloading {} ({} bytes)", file_name, file_size);

        let mut download = try_device!(
            storage.download(handle, ByteRange::Full).await,
            "start download"
        );
        let total = download.size();
        let mut last_percent = 0u64;

        while let Some(result) = download.next_chunk().await {
            result.expect("download error");
            let percent = download.bytes_received() * 100 / total;
            if percent >= last_percent + 10 {
                tlog!("  {}%", percent);
                last_percent = percent;
            }
        }
        tlog!("Download complete");
    }

    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_custom_timeout() {
        let device = try_device!(
            MtpDevice::builder()
                .timeout(Duration::from_secs(60))
                .open_first()
                .await,
            "open with timeout"
        );
        tlog!("Opened with 60s timeout: {}", device.device_info().model);
        device.close().await.expect("close failed");
    }

    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_ptp_device() {
        let device = match crate::open_test_ptp().await {
            Ok(device) => device,
            Err(e) => {
                let e: mtp_rs::Error = e.into();
                if crate::raw_ptp_unreachable(&e) {
                    tlog!(
                        "SKIPPING: raw PTP can't reach this device: Windows binds it to its MTP \
                         driver (WPD), and raw PTP needs a WinUSB-bound device (a camera bound \
                         with Zadig). The MTP tests cover it through WPD."
                    );
                } else {
                    crate::skip_or_fail("open PTP device", &e);
                }
                return;
            }
        };
        let info = try_device!(device.get_device_info().await, "get device info");
        tlog!("PTP Device: {} {}", info.manufacturer, info.model);

        let session = try_device!(device.open_session().await, "open session");
        let storage_ids = try_device!(session.get_storage_ids().await, "get storage IDs");
        tlog!("Storage IDs: {:?}", storage_ids);
        session.close().await.expect("close failed");
    }

    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_refresh_storage() {
        let device = try_device!(crate::open_test_mtp().await, "open device");
        let mut storages = try_device!(device.storages().await, "get storages");
        let storage = first_storage!(mut storages);

        let before = storage.info().free_space;
        try_device!(storage.refresh().await, "refresh storage");
        let after = storage.info().free_space;
        tlog!("Free space: {} -> {} bytes", before, after);
    }

    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_cancel_download_then_reuse_session() {
        // A cancel has two valid outcomes on real hardware:
        //  - the session stays healthy (most devices, and warm Samsung sessions):
        //    listing and a second download work immediately, or
        //  - a large in-flight backlog wedges the device (Samsung, #18): the
        //    library issues a USB DEVICE_RESET and returns `Error::DeviceReset`,
        //    and the caller must reopen (no physical replug).
        // Phase 1 runs the cancel and reports whether the device wedged.
        let wedged = {
            let device = try_device!(crate::open_test_mtp().await, "open device");
            let storages = try_device!(device.storages().await, "get storages");
            let storage = first_storage!(storages);

            tlog!("Searching for file (100KB-10MB) to cancel...");
            let Some((handle, file_size, file_name)) =
                find_suitable_file(storage, 100_000, 10_000_000).await
            else {
                tlog!("No suitable file found, skipping");
                return;
            };
            tlog!("Starting download of {} ({} bytes)", file_name, file_size);

            let mut download = try_device!(
                storage.download(handle, ByteRange::Full).await,
                "start download"
            );

            // Read just one chunk, then cancel
            let chunk = download.next_chunk().await.expect("expected a chunk");
            let bytes = chunk.expect("chunk error");
            tlog!(
                "Read {} bytes ({:.1}%), now cancelling...",
                bytes.len(),
                download.progress() * 100.0
            );

            let cancel_result = download.cancel(std::time::Duration::from_millis(300)).await;
            // Drop the download to release the session operation lock
            drop(download);

            match cancel_result {
                Ok(()) => {
                    tlog!("Cancel succeeded");

                    // Prove the session is still healthy by doing another operation
                    let objects =
                        try_device!(storage.list_objects(None).await, "list root after cancel");
                    tlog!(
                        "Session healthy: listed {} root objects after cancel",
                        objects.len()
                    );
                    assert!(!objects.is_empty());

                    // Do a second download to prove streaming still works
                    let mut download2 = try_device!(
                        storage.download(handle, ByteRange::Full).await,
                        "second download"
                    );
                    let mut total = 0u64;
                    while let Some(result) = download2.next_chunk().await {
                        total += result.expect("download2 error").len() as u64;
                    }
                    assert_eq!(total, file_size);
                    tlog!(
                        "Second full download succeeded ({} bytes). Cancel test PASSED",
                        total
                    );
                    false
                }
                Err(mtp_rs::Error::DeviceReset) => {
                    // The cancel wedged the device and the library auto-reset it
                    // (#18). The session is gone; Phase 2 verifies reopen works.
                    tlog!("Cancel wedged the device; library auto-reset it (#18). Verifying reopen...");
                    true
                }
                Err(e) => panic!("cancel returned an unexpected error: {e:?}"),
            }
        };

        if wedged {
            // Contract (design C): the library detected the wedge, reset the
            // transport to un-stick it, and returned DeviceReset. Reopening is
            // the caller's job and must be QUIET: post-reset the device needs a
            // beat with no traffic to finish tearing the old session down, so
            // wait, then reopen with idle-spaced retries (no hammering). This is
            // the documented consumer recovery, exercised here end-to-end.
            const QUIET: std::time::Duration = std::time::Duration::from_secs(3);
            const ATTEMPTS: u32 = 10;

            let mut recovered = false;
            for attempt in 1..=ATTEMPTS {
                tokio::time::sleep(QUIET).await;
                let objects = async {
                    let device = crate::open_test_mtp().await.ok()?;
                    let storages = device.storages().await.ok()?;
                    storages.first()?.list_objects(None).await.ok()
                }
                .await;
                match objects {
                    Some(objects) => {
                        tlog!(
                            "Recovered via reset + quiet reopen (attempt {attempt}): listed {} root objects, no replug. Cancel test PASSED",
                            objects.len()
                        );
                        assert!(!objects.is_empty());
                        recovered = true;
                        break;
                    }
                    None => tlog!(
                        "Reopen attempt {attempt}/{ATTEMPTS} not ready yet, waiting quietly..."
                    ),
                }
            }
            assert!(
                recovered,
                "device did not recover after reset within {ATTEMPTS} quiet reopen attempts; it may need a physical replug"
            );
        }
    }

    /// Test whether a session poisoned by a mid-stream drop can be recovered.
    /// This intentionally corrupts the session by dropping without cancel/drain,
    /// then tries a plain reopen and a transport-level `reset_device()`.
    ///
    /// **Opt-in only: this test can wedge the device.** Some camera firmware
    /// (Panasonic Lumix DMC-TZ61, #12) gets so stuck by a mid-stream drop that
    /// *no* software recovery reaches it: a reopen desyncs, and even the
    /// session-less SIC reset times out (libgphoto2 times out on it too). The
    /// only cure is physically unplugging and replugging the USB cable. On such
    /// a device this test leaves the session poisoned, which cascades into the
    /// rest of the suite. It is therefore excluded from default runs and only
    /// runs when `MTP_RUN_DROP_RECOVERY=1` is set, so you opt in knowing you may
    /// have to replug afterward.
    ///
    /// Run it with the opt-in flag:
    /// ```sh
    /// MTP_RUN_DROP_RECOVERY=1 cargo test --test integration test_drop_mid_stream -- --ignored --nocapture --test-threads=1
    /// ```
    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_drop_mid_stream_then_software_reconnect() {
        // Opt-in: this test can wedge the device past software recovery on some
        // firmware (see the doc comment), so it stays out of default runs.
        if !env_enabled("MTP_RUN_DROP_RECOVERY") {
            tlog!("SKIPPING: set MTP_RUN_DROP_RECOVERY=1 to run (can wedge the device until a USB replug)");
            return;
        }

        // Phase 1: Open device, start download, drop everything mid-stream.
        {
            let device = try_device!(crate::open_test_mtp().await, "open device");
            let storages = try_device!(device.storages().await, "get storages");
            let storage = first_storage!(storages);

            tlog!("Searching for file (100KB-10MB)...");
            let Some((handle, _file_size, file_name)) =
                find_suitable_file(storage, 100_000, 10_000_000).await
            else {
                tlog!("No suitable file found, skipping");
                return;
            };
            tlog!("Starting download of {} ({} bytes)", file_name, _file_size);

            let mut download = try_device!(
                storage.download(handle, ByteRange::Full).await,
                "start download"
            );

            // Read one chunk
            let chunk = download.next_chunk().await.expect("expected a chunk");
            let bytes = chunk.expect("chunk error");
            tlog!(
                "Read {} bytes ({:.1}%), now dropping without cancel...",
                bytes.len(),
                download.progress() * 100.0
            );

            // download drops here, which flags the old session for recovery and
            // releases the USB interface. The fresh open below doesn't inherit
            // that flag, so the pipe still holds stale data (intentionally).
        }
        tlog!("Dropped mid-stream (no cancel, no drain)");

        // Phase 2: Try a plain software reconnect (close + reopen the handle).
        // This is informative, not asserted: on Android a reopen often
        // recovers, but on PTP cameras (Panasonic Lumix DMC-TZ61, #12) it does
        // NOT: the device still has the abandoned transaction's data queued,
        // so the fresh session reads it as a desync ("expected Response
        // container type (3), got ..."). Either outcome is fine to observe.
        tlog!("Attempting software reconnect (plain reopen)...");
        match crate::open_test_mtp().await {
            Ok(device2) => {
                tlog!("Reconnected: {}", device2.device_info().model);
                match device2.storages().await {
                    Ok(storages2) => {
                        let storage2 = first_storage!(storages2);
                        match storage2.list_objects(None).await {
                            Ok(objects) => {
                                tlog!("Plain reopen WORKS: listed {} root objects", objects.len());
                            }
                            Err(e) => {
                                tlog!("Plain reopen FAILED at list: {:?}", e);
                            }
                        }
                    }
                    Err(e) => {
                        tlog!("Plain reopen FAILED at storages: {:?}", e);
                    }
                }
            }
            Err(e) => {
                tlog!("Plain reopen FAILED at open: {:?}", e);
            }
        }

        // Phase 3: Attempt recovery via a transport-level reset.
        //
        // When a plain reopen can't clear the device's stuck transaction, the
        // session-less SIC DEVICE_RESET usually can (PtpDevice opens without a
        // session, so it works precisely when MtpDevice::open can't). On most
        // devices this cleans up the poisoned session so the rest of the suite
        // runs. But on firmware that wedges hard on a mid-stream drop (Lumix
        // DMC-TZ61, #12), even this reset times out: at that point only a
        // physical USB replug recovers the device, which is why the test is
        // opt-in.
        let mut recovered = false;
        tlog!("Recovering with a transport-level reset...");
        match crate::open_test_ptp().await {
            Ok(ptp) => match ptp.reset_device().await {
                Ok(()) => match ptp.get_device_info().await {
                    Ok(info) => {
                        recovered = true;
                        tlog!("Reset recovered the device: {}", info.model);
                    }
                    Err(e) => tlog!(
                        "Reset sent; device not answering yet (it may need a moment): {:?}",
                        e
                    ),
                },
                Err(e) => tlog!("Reset failed: {:?}", e),
            },
            Err(e) => tlog!("Could not open device to reset: {:?}", e),
        }

        if !recovered {
            tlog!(
                "Device is still wedged: this firmware can't recover a mid-stream drop in \
                 software. Unplug and replug the USB cable to reset it; later tests in this \
                 run will fail until you do."
            );
        }

        // Some cameras need a beat of idle time between USB sessions (the Lumix
        // returns Timeout on an immediately-following open). Give the device
        // breathing room so the next test starts from a clean slate.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }

    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_streaming_download() {
        let device = try_device!(crate::open_test_mtp().await, "open device");
        let storages = try_device!(device.storages().await, "get storages");
        let storage = first_storage!(storages);

        tlog!("Searching for file (100KB-5MB)...");
        let Some((handle, file_size, file_name)) =
            find_suitable_file(storage, 100_000, 5_000_000).await
        else {
            tlog!("No suitable file found, skipping");
            return;
        };
        tlog!("Streaming {} ({} bytes)", file_name, file_size);

        let mut download = try_device!(
            storage.download(handle, ByteRange::Full).await,
            "start download"
        );
        assert_eq!(download.size(), file_size);

        let mut total_received = 0u64;
        let mut chunk_count = 0u64;

        while let Some(result) = download.next_chunk().await {
            let chunk = result.expect("download error");
            total_received += chunk.len() as u64;
            chunk_count += 1;
        }

        tlog!(
            "Received {} bytes in {} chunks",
            total_received,
            chunk_count
        );
        assert_eq!(total_received, file_size);
    }

    /// Paced download against a real device: read a large file with the default pacing (windows of
    /// about two seconds), checksum it against a held-open download of the same file, and prove
    /// the PTP session is free between windows by listing the root whenever no window is in
    /// flight. Logs both speeds, so a run also shows what the windows cost on this device.
    ///
    /// Run it (with the phone connected and unlocked):
    ///
    /// ```sh
    /// cargo test -p mtp-rs --test integration -- --ignored paced
    /// ```
    ///
    /// Set `MTP_TEST_READFILE=/DCIM/.../big.mp4` to pin a specific large file;
    /// otherwise it searches for one in the 5–200 MB range.
    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_paced_download_matches_held_open_and_frees_session() {
        let device = try_device!(crate::open_test_mtp().await, "open device");
        let storages = try_device!(device.storages().await, "get storages");
        let storage = first_storage!(storages);

        tlog!("Searching for file (5MB-200MB)...");
        let Some((handle, file_size, file_name)) =
            find_suitable_file(storage, 5_000_000, 200_000_000).await
        else {
            tlog!("No suitable file found, skipping");
            return;
        };
        tlog!("Reading {} ({} bytes)", file_name, file_size);

        // Reference: one held-open transfer, reduced to a 64-bit FNV-1a checksum so we don't
        // hold the whole file in RAM twice.
        let started = Instant::now();
        let mut reference = try_device!(
            storage
                .download_with_pacing(handle, ByteRange::Full, DownloadPacing::HeldOpen)
                .await,
            "start held-open download"
        );
        assert_eq!(reference.size(), file_size);
        let mut ref_hash = FNV_OFFSET;
        let mut ref_len = 0u64;
        while let Some(result) = reference.next_chunk().await {
            let bytes = result.expect("held-open chunk error");
            ref_len += bytes.len() as u64;
            ref_hash = fnv1a_update(ref_hash, &bytes);
        }
        let held_open_time = started.elapsed();
        assert_eq!(ref_len, file_size, "held-open length mismatch");
        drop(reference);

        // The default pacing, listing the storage root between windows.
        let started = Instant::now();
        let mut paced = try_device!(
            storage.download(handle, ByteRange::Full).await,
            "start paced download"
        );
        assert_eq!(
            paced.size(),
            file_size,
            "size() must report the full object size"
        );
        let mut win_hash = FNV_OFFSET;
        let mut win_len = 0u64;
        let mut windows = 0u64;
        let mut listings_between = 0u64;
        let mut listing_time = std::time::Duration::ZERO;
        while let Some(result) = paced.next_chunk().await {
            let bytes = result.expect("paced chunk error");
            win_len += bytes.len() as u64;
            win_hash = fnv1a_update(win_hash, &bytes);
            if !paced.holds_session() && win_len < file_size {
                windows += 1;
                if listings_between < 3 {
                    let listed_at = Instant::now();
                    let listed = try_device!(
                        storage.list_objects(None).await,
                        "list root between windows"
                    );
                    listing_time += listed_at.elapsed();
                    listings_between += 1;
                    tlog!(
                        "Between windows at {} bytes: listed {} root object(s).",
                        win_len,
                        listed.len()
                    );
                }
            }
        }
        let paced_time = started.elapsed() - listing_time;

        let mb_per_s = |t: std::time::Duration| file_size as f64 / 1e6 / t.as_secs_f64();
        tlog!(
            "Held-open: {:.0} MB/s. Paced: {:.0} MB/s over {} window(s), {} listing(s) between.",
            mb_per_s(held_open_time),
            mb_per_s(paced_time),
            windows + 1,
            listings_between
        );
        assert_eq!(win_len, file_size, "paced length mismatch");
        assert_eq!(
            win_hash, ref_hash,
            "paced download checksum must equal the held-open one"
        );
        // A file that fits the first 8 MiB window has no "between".
        if file_size > 8 * 1024 * 1024 {
            assert!(
                listings_between > 0,
                "at least one listing must have run between windows"
            );
        }
    }

    /// A cancel mid-window must return while the app waits for events (#79).
    ///
    /// A pending `next_event` holds the interrupt pipe until an event comes, and the cancel's
    /// interrupt drain used to wait for it: `cancel` never returned and nothing else ran. Reads,
    /// so it's safe on any device. Needs a file over 8 MiB, so the cancel lands mid-window.
    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_cancel_mid_window_while_listening_for_events() {
        let device = try_device!(crate::open_test_mtp().await, "open device");
        let storages = try_device!(device.storages().await, "get storages");
        let storage = first_storage!(storages);

        tlog!("Searching for file (20MB-4GB)...");
        let Some((handle, file_size, file_name)) =
            find_suitable_file(storage, 20_000_000, 4_000_000_000).await
        else {
            tlog!("No suitable file found, skipping");
            return;
        };
        tlog!("Reading {} ({} bytes)", file_name, file_size);

        // Polled first by `select!`, so it holds the interrupt pipe before the download starts.
        let events = async {
            loop {
                match device.next_event().await {
                    Ok(event) => tlog!("Event: {:?}", event),
                    Err(e) => tlog!("Event error: {e}"),
                }
            }
        };
        let work = async {
            let mut download = try_device!(
                storage
                    .download_with_pacing(
                        handle,
                        ByteRange::Full,
                        DownloadPacing::MaxCancelDelay(Duration::from_millis(500)),
                    )
                    .await,
                "start paced download"
            );
            let started = Instant::now();
            while let Some(result) = download.next_chunk().await {
                result.expect("chunk error");
                if started.elapsed() > Duration::from_secs(1) && download.holds_session() {
                    break;
                }
            }
            assert!(
                download.holds_session(),
                "the file ended before a cancel mid-window"
            );
            tlog!("Cancelling mid-window at {} bytes...", download.offset());
            let cancel_started = Instant::now();
            let cancelled = download.cancel(mtp_rs::DEFAULT_CANCEL_TIMEOUT).await;
            tlog!(
                "Cancel returned in {:.2} s: {:?}",
                cancel_started.elapsed().as_secs_f64(),
                cancelled
            );
            drop(download);
            if let Err(mtp_rs::Error::DeviceReset) = cancelled {
                tlog!("The device wedged and was reset (#18); the listing below can't run");
                return;
            }
            cancelled.expect("cancel failed");
            let listed_at = Instant::now();
            let listed = try_device!(storage.list_objects(None).await, "list after cancel");
            tlog!(
                "Listed {} root object(s) in {:.2} s after the cancel",
                listed.len(),
                listed_at.elapsed().as_secs_f64()
            );
        };
        tokio::select! {
            _ = events => unreachable!("the event loop never ends"),
            done = tokio::time::timeout(Duration::from_secs(60), work) => {
                done.expect("cancel or the listing after it hung while events were being read");
            }
        }
    }
}

/// FNV-1a 64-bit offset basis, for the integration checksum.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// FNV-1a 64-bit incremental update. Lets the windowed integration test compare
/// a multi-hundred-MB download against a full stream without buffering it twice.
fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// SplitMix64, the pattern generator behind the >4 GiB round trip.
///
/// Every 8-byte word of the test payload is `splitmix64(byte_offset / 8)`, so
/// the expected bytes at any offset can be regenerated without keeping the file
/// anywhere. Position-dependent on purpose: a constant fill or a repeated block
/// would survive an offset shift, a dropped chunk, or a duplicated one.
fn splitmix64(seed: u64) -> u64 {
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Fill `buf` with the [`splitmix64`] pattern for the byte range starting at
/// `start_offset`. Word-aligned or not, the bytes only depend on their absolute
/// offset, so any chunking of the stream produces the same file.
fn fill_pattern(buf: &mut [u8], start_offset: u64) {
    let mut pos = 0usize;
    while pos < buf.len() {
        let abs = start_offset + pos as u64;
        let within = (abs % 8) as usize;
        let word = splitmix64(abs / 8).to_le_bytes();
        let n = (8 - within).min(buf.len() - pos);
        buf[pos..pos + n].copy_from_slice(&word[within..within + n]);
        pos += n;
    }
}

/// A generated upload source: yields the [`fill_pattern`] bytes chunk by chunk
/// and never holds more than one chunk, so a multi-GB upload costs no disk and
/// a megabyte of RAM. Hand-rolled rather than `stream::unfold` because
/// `Storage::upload` wants `Unpin`.
struct PatternStream {
    offset: u64,
    total: u64,
    chunk_size: usize,
}

impl futures::Stream for PatternStream {
    type Item = Result<bytes::Bytes, std::io::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        if self.offset >= self.total {
            return std::task::Poll::Ready(None);
        }
        let n = (self.total - self.offset).min(self.chunk_size as u64) as usize;
        let mut buf = vec![0u8; n];
        fill_pattern(&mut buf, self.offset);
        self.offset += n as u64;
        std::task::Poll::Ready(Some(Ok(bytes::Bytes::from(buf))))
    }
}

// Camera control tests disabled - need PtpSession device property methods.

/// Destructive tests - these write to the device.
mod destructive {
    use super::*;
    use bytes::Bytes;
    use mtp_rs::mtp::{MtpDevice, NewObjectInfo};
    use mtp_rs::Error;

    /// Helper to get device, storage, and a writable folder handle.
    ///
    /// Walks a priority list of common folder names (or the
    /// `MTP_TEST_FOLDER` override). Logs which folder was selected so test
    /// output is unambiguous on devices with non-standard layouts.
    ///
    /// Returns `None` after logging the reason when the test should skip:
    /// no device, device doesn't advertise upload support (read-only
    /// devices like PTP cameras), or no writable folder found.
    async fn setup_with_writable_folder() -> Option<(MtpDevice, mtp_rs::mtp::Storage, ObjectHandle)>
    {
        let device = match crate::open_test_mtp().await {
            Ok(d) => d,
            Err(e) => {
                crate::skip_or_fail("open device", &e);
                return None;
            }
        };
        if !device.supports_upload() {
            tlog!("Device doesn't support upload (no SendObjectInfo/SendObject), skipping");
            return None;
        }
        let storages = match device.storages().await {
            Ok(s) => s,
            Err(e) => {
                crate::skip_or_fail("get storages", &e);
                return None;
            }
        };
        let Some(storage) = storages.into_iter().next() else {
            tlog!("SKIPPING: device reports no storages (unlock the phone and grant 'Allow access to phone data')");
            return None;
        };
        let (handle, _) = crate::require_writable_folder(&storage).await?;
        Some((device, storage, handle))
    }

    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_upload_download_delete() {
        let Some((_device, storage, folder_handle)) = setup_with_writable_folder().await else {
            // setup_with_writable_folder() already logged the skip reason
            return;
        };

        let content = format!("Test file at {:?}", std::time::SystemTime::now());
        let content_bytes = content.as_bytes();

        tlog!("Uploading {} bytes...", content_bytes.len());
        let info = NewObjectInfo::file("mtp-rs-test.txt", content_bytes.len() as u64);
        let stream = futures::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(
            content_bytes.to_vec(),
        ))]);
        let handle = storage
            .upload(Some(folder_handle), info, Box::pin(stream))
            .await
            .expect("upload failed");

        // Verify
        let obj_info = storage
            .get_object_info(handle)
            .await
            .expect("get info failed");
        assert_eq!(obj_info.filename, "mtp-rs-test.txt");
        assert_eq!(obj_info.size, content_bytes.len() as u64);

        // Download and verify content
        let downloaded = storage
            .download_to_vec(handle)
            .await
            .expect("download failed");
        assert_eq!(downloaded, content_bytes);
        tlog!("Content verified");

        // Delete and verify
        storage.delete(handle).await.expect("delete failed");
        let result = storage.get_object_info(handle).await;
        assert!(matches!(result, Err(Error::StaleHandle | Error::NotFound)));
        tlog!("Upload/download/delete PASSED");
    }

    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_create_delete_folder() {
        let Some((_device, storage, folder_handle)) = setup_with_writable_folder().await else {
            // setup_with_writable_folder() already logged the skip reason
            return;
        };

        let folder_name = format!("mtp-rs-test-{}", std::process::id());
        tlog!("Creating folder: {}", folder_name);

        let handle = storage
            .create_folder(Some(folder_handle), &folder_name)
            .await
            .expect("create failed");

        let info = storage
            .get_object_info(handle)
            .await
            .expect("get info failed");
        assert!(info.is_folder());
        assert_eq!(info.filename, folder_name);

        storage.delete(handle).await.expect("delete failed");
        tlog!("Create/delete folder PASSED");
    }

    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_rename_file() {
        let device = try_device!(crate::open_test_mtp().await, "open device");

        if !device.supports_rename() {
            tlog!("Device doesn't support rename, skipping");
            return;
        }

        if !device.supports_upload() {
            tlog!("Device doesn't support upload (no SendObjectInfo/SendObject), skipping");
            return;
        }

        let storages = try_device!(device.storages().await, "get storages");
        let storage = first_storage!(storages);
        let Some((folder_handle, _)) = crate::require_writable_folder(storage).await else {
            return;
        };

        let original = format!("mtp-rs-rename-{}.txt", std::process::id());
        let renamed = format!("mtp-rs-renamed-{}.txt", std::process::id());
        let content = b"rename test";

        let info = NewObjectInfo::file(&original, content.len() as u64);
        let stream =
            futures::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(content.to_vec()))]);
        let handle = storage
            .upload(Some(folder_handle), info, Box::pin(stream))
            .await
            .expect("upload failed");

        tlog!("Renaming {} -> {}", original, renamed);
        match storage.rename(handle, &renamed).await {
            Ok(()) => {
                let info = storage
                    .get_object_info(handle)
                    .await
                    .expect("get info failed");
                assert_eq!(info.filename, renamed);
                tlog!("Rename verified");
            }
            Err(Error::Unsupported) => {
                tlog!("Rename not actually supported (device lied)");
            }
            Err(e) => {
                storage.delete(handle).await.ok();
                panic!("Rename failed: {:?}", e);
            }
        }

        storage.delete(handle).await.expect("cleanup failed");
        tlog!("Rename test PASSED");
    }

    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_streaming_upload() {
        let Some((_device, storage, folder_handle)) = setup_with_writable_folder().await else {
            // setup_with_writable_folder() already logged the skip reason
            return;
        };

        let chunk_size = 64 * 1024;
        let num_chunks = 48; // 3 MB -- exercises multi-batch streaming
        let total_size = chunk_size * num_chunks;

        tlog!("Uploading {} bytes in {} chunks", total_size, num_chunks);

        let chunks: Vec<Result<Bytes, std::io::Error>> = (0..num_chunks)
            .map(|i| Ok(Bytes::from(vec![i as u8; chunk_size])))
            .collect();

        let filename = format!("mtp-rs-stream-{}.bin", std::process::id());
        let info = NewObjectInfo::file(&filename, total_size as u64);
        let handle = storage
            .upload(Some(folder_handle), info, futures::stream::iter(chunks))
            .await
            .expect("upload failed");

        // Verify
        let obj_info = storage
            .get_object_info(handle)
            .await
            .expect("get info failed");
        assert_eq!(obj_info.size, total_size as u64);

        let downloaded = storage
            .download_to_vec(handle)
            .await
            .expect("download failed");
        for i in 0..num_chunks {
            let start = i * chunk_size;
            assert!(downloaded[start..start + chunk_size]
                .iter()
                .all(|&b| b == i as u8));
        }

        storage.delete(handle).await.expect("cleanup failed");
        tlog!("Streaming upload PASSED");
    }

    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_streaming_copy() {
        let Some((_device, storage, folder_handle)) = setup_with_writable_folder().await else {
            // setup_with_writable_folder() already logged the skip reason
            return;
        };

        // Find a file to copy
        let objects = storage
            .list_objects(Some(folder_handle))
            .await
            .unwrap_or_default();
        let Some(source) = objects
            .iter()
            .find(|o| o.is_file() && o.size > 50_000 && o.size < 500_000)
        else {
            tlog!("No suitable source file (50KB-500KB), skipping");
            return;
        };

        let source_handle = source.handle;
        let source_size = source.size;
        tlog!("Copying {} ({} bytes)", source.filename, source_size);

        // Download
        let download = storage
            .download(source_handle, ByteRange::Full)
            .await
            .expect("download failed");
        let data = download.collect().await.expect("collect failed");

        // Upload copy
        let dest_name = format!("mtp-rs-copy-{}.bin", std::process::id());
        let info = NewObjectInfo::file(&dest_name, source_size);
        let stream =
            futures::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(data.clone()))]);
        let dest_handle = storage
            .upload(Some(folder_handle), info, stream)
            .await
            .expect("upload failed");

        // Verify
        let copy_data = storage
            .download_to_vec(dest_handle)
            .await
            .expect("download copy failed");
        assert_eq!(copy_data, data);

        storage.delete(dest_handle).await.expect("cleanup failed");
        tlog!("Streaming copy PASSED");
    }

    /// Round-trips an object larger than 4 GiB against real hardware.
    ///
    /// What it guards: an object past 4 GiB doesn't fit a 32-bit PTP
    /// `ContainerLength`, so responders send the `0xFFFFFFFF` sentinel instead
    /// (MTP 1.1 appendix H.1) and the real length comes from `ObjectSize`. The
    /// `receive_stream_*` unit tests pin that contract against a synthetic
    /// transport; only this test proves a real responder is read correctly.
    /// Read the sentinel as a literal byte count and the download dies with a
    /// bogus container type partway in.
    ///
    /// Cost: about 25 seconds each way on a Pixel 9 Pro XL over SuperSpeed USB,
    /// plus a few seconds of pattern generation. Needs the payload size (4 GiB +
    /// 64 MiB by default) free on the device, and the test skips if the storage
    /// reports less than that plus a 512 MiB margin. Nothing touches local disk:
    /// the payload is generated on the fly and verified against a regenerated
    /// copy as chunks arrive.
    ///
    /// Double-gated: `#[ignore]` plus `MTP_TEST_BIG_FILE=1`, because the
    /// documented way to run this file is `-- --ignored`, and this test has no
    /// business joining every hardware sweep. Size override:
    /// `MTP_TEST_BIG_FILE_SIZE` in bytes.
    ///
    /// Warning: if it fails mid-transfer, the device may be wedged badly enough
    /// that `mtp-rs reset` won't clear it and it needs a physical replug before
    /// anything can talk to it again. Cleanup runs on the panic path, but it
    /// talks to the same wedged device, so it logs `couldn't delete ...` and
    /// gives up rather than hanging. Expect to replug and then remove the
    /// multi-GB payload by hand (`mtp-rs rm --yes /Download/mtp-rs-bigfile-*`).
    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_big_file_over_4gib_round_trip() {
        use futures::FutureExt;
        use std::panic::AssertUnwindSafe;
        use std::sync::{Arc, Mutex};

        const FOUR_GIB: u64 = 4 * 1024 * 1024 * 1024;
        /// Headroom we leave on the device on top of the payload.
        const FREE_SPACE_MARGIN: u64 = 512 * 1024 * 1024;
        /// Upload chunk size. Big enough to keep the USB pipe busy, small
        /// enough that one chunk is a rounding error in RAM.
        const CHUNK_SIZE: usize = 1024 * 1024;

        if !env_enabled("MTP_TEST_BIG_FILE") {
            tlog!("SKIPPING test_big_file_over_4gib_round_trip: set MTP_TEST_BIG_FILE=1 to run it");
            tlog!("  It writes 4 GiB + 64 MiB to the device and takes about a minute.");
            return;
        }

        let size = std::env::var("MTP_TEST_BIG_FILE_SIZE")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&s| s > 0)
            .unwrap_or(FOUR_GIB + 64 * 1024 * 1024);
        if size <= FOUR_GIB {
            tlog!(
                "WARNING: MTP_TEST_BIG_FILE_SIZE={} is not past 4 GiB, so the 0xFFFFFFFF",
                size
            );
            tlog!("  container-length sentinel will NOT be exercised. This run proves nothing");
            tlog!("  about the >4 GiB path.");
        }

        let Some((_device, mut storage, folder_handle)) = setup_with_writable_folder().await else {
            // setup_with_writable_folder() already logged the skip reason
            return;
        };

        if let Err(e) = storage.refresh().await {
            tlog!("SKIPPING: couldn't refresh storage info - {:?}", e);
            return;
        }
        let free = storage.info().free_space;
        let needed = size.saturating_add(FREE_SPACE_MARGIN);
        if free < needed {
            tlog!(
                "SKIPPING: device has {:.2} GB free, needs {:.2} GB (payload + 512 MiB margin)",
                free as f64 / 1e9,
                needed as f64 / 1e9
            );
            return;
        }
        tlog!(
            "Payload {} bytes ({:.2} GB); device has {:.2} GB free",
            size,
            size as f64 / 1e9,
            free as f64 / 1e9
        );

        let filename = format!("mtp-rs-bigfile-{}.bin", std::process::id());
        // Set as soon as the object exists on the device, so cleanup below can
        // remove it whether the body finished, returned early, or panicked.
        let uploaded: Arc<Mutex<Option<ObjectHandle>>> = Arc::new(Mutex::new(None));

        let body = {
            let uploaded = Arc::clone(&uploaded);
            let storage = &storage;
            let filename = filename.as_str();
            async move {
                tlog!("Uploading {} from a generated stream...", filename);
                let upload_start = Instant::now();
                let info = NewObjectInfo::file(filename, size);
                let source = PatternStream {
                    offset: 0,
                    total: size,
                    chunk_size: CHUNK_SIZE,
                };
                let handle = match storage.upload(Some(folder_handle), info, source).await {
                    Ok(h) => h,
                    Err(e) => {
                        // A failed data phase can still leave a partial object;
                        // hand it to the cleanup path before panicking.
                        if let Some(partial) = e.partial {
                            *uploaded.lock().unwrap() = Some(partial);
                        }
                        panic!("upload failed: {e:?}");
                    }
                };
                *uploaded.lock().unwrap() = Some(handle);
                let upload_secs = upload_start.elapsed().as_secs_f64();
                tlog!(
                    "Uploaded in {:.1}s ({:.1} MB/s)",
                    upload_secs,
                    size as f64 / 1e6 / upload_secs
                );

                let obj_info = storage
                    .get_object_info(handle)
                    .await
                    .expect("get info failed");
                assert_eq!(obj_info.filename, filename);
                assert_eq!(
                    obj_info.size, size,
                    "device reports a different size than we sent"
                );

                tlog!("Downloading and verifying against the regenerated pattern...");
                let download_start = Instant::now();
                let mut download = storage
                    .download(handle, ByteRange::Full)
                    .await
                    .expect("start download failed");
                assert_eq!(
                    download.size(),
                    size,
                    "download must report the full object size, not a 32-bit truncation"
                );

                let mut received = 0u64;
                let mut sent_hash = FNV_OFFSET;
                let mut recv_hash = FNV_OFFSET;
                let mut expected = Vec::new();
                let mut last_logged_percent = 0u64;
                while let Some(result) = download.next_chunk().await {
                    let bytes = result.expect("download chunk error");
                    assert!(
                        received + bytes.len() as u64 <= size,
                        "device sent more than {size} bytes"
                    );
                    expected.resize(bytes.len(), 0);
                    fill_pattern(&mut expected, received);
                    // Byte-exact, so a 12-byte injection or a dropped chunk
                    // fails here with the offset instead of only at the end.
                    assert!(
                        expected[..] == bytes[..],
                        "payload mismatch in the chunk starting at offset {received}"
                    );
                    sent_hash = fnv1a_update(sent_hash, &expected);
                    recv_hash = fnv1a_update(recv_hash, &bytes);
                    received += bytes.len() as u64;

                    let percent = received * 100 / size;
                    if percent >= last_logged_percent + 10 {
                        tlog!("  {}%", percent);
                        last_logged_percent = percent;
                    }
                }
                let download_secs = download_start.elapsed().as_secs_f64();

                // Catches a truncation, which per-chunk comparison alone can't.
                assert_eq!(received, size, "downloaded byte count mismatch");
                assert_eq!(recv_hash, sent_hash, "payload checksum mismatch");
                tlog!(
                    "Downloaded {} bytes in {:.1}s ({:.1} MB/s), FNV-1a {:#018x}, byte-identical",
                    received,
                    download_secs,
                    size as f64 / 1e6 / download_secs,
                    recv_hash
                );
            }
        };

        let outcome = AssertUnwindSafe(body).catch_unwind().await;

        // Cleanup runs on both paths: a panicking assertion must not strand
        // 4+ GB on someone's phone.
        let handle = uploaded.lock().unwrap().take();
        if let Some(handle) = handle {
            match storage.delete(handle).await {
                Ok(()) => tlog!("Deleted {}", filename),
                Err(e) => tlog!("WARNING: couldn't delete {}: {:?}", filename, e),
            }
        }

        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
        tlog!("Big-file (>4 GiB) round trip PASSED");
    }

    /// An upload source that yields the [`fill_pattern`] bytes until `stall_at`, then never
    /// yields again. Dropping the upload future while it waits here is a drop mid-`SendObject`:
    /// the transport waits for every USB transfer it submits, so the stream's `next` is where an
    /// upload future can be dropped.
    struct StallingStream {
        offset: u64,
        stall_at: u64,
        chunk_size: usize,
    }

    impl futures::Stream for StallingStream {
        type Item = Result<Bytes, std::io::Error>;

        fn poll_next(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            if self.offset >= self.stall_at {
                return std::task::Poll::Pending;
            }
            let n = (self.stall_at - self.offset).min(self.chunk_size as u64) as usize;
            let mut buf = vec![0u8; n];
            fill_pattern(&mut buf, self.offset);
            self.offset += n as u64;
            std::task::Poll::Ready(Some(Ok(Bytes::from(buf))))
        }
    }

    /// Runs `op` with a hang guard, so a Pixel-style silent wedge reads as a failure with a
    /// timing instead of stalling the run. Returns the result (or `None` on a hang) and seconds.
    async fn timed<T>(
        label: &str,
        op: impl std::future::Future<Output = Result<T, Error>>,
    ) -> (Option<Result<T, Error>>, f64) {
        const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(90);
        let started = Instant::now();
        let result = tokio::time::timeout(HANG_GUARD, op).await.ok();
        let secs = started.elapsed().as_secs_f64();
        match &result {
            Some(Ok(_)) => tlog!("  {label}: ok in {secs:.2} s"),
            Some(Err(e)) => tlog!("  {label}: {e:?} in {secs:.2} s"),
            None => tlog!("  {label}: HUNG (no answer in {secs:.0} s)"),
        }
        (result, secs)
    }

    /// What the session looks like after an upload stops partway (#62's open question).
    ///
    /// Each run uploads a generated file into the writable folder and stops it at 10% or 50%,
    /// alternating, then times the next operations: list the folder, read the partial object's
    /// info, delete it. `MTP_UPLOAD_STOP=break` (default) stops through the progress callback
    /// (`ControlFlow::Break`); `MTP_UPLOAD_STOP=drop` drops the upload future while it waits on
    /// its source. `MTP_UPLOAD_STOP=timeout` feeds a source that never waits and drops the upload
    /// after `MTP_UPLOAD_STOP_AFTER_MS` (default 300), so the drop lands while a USB transfer is
    /// in flight, which only works because bulk OUT waits are async (the 10%/50% stop point
    /// doesn't apply there). `MTP_UPLOAD_STOP_RUNS` (default 10) and `MTP_UPLOAD_STOP_SIZE`
    /// (bytes, default 256 MiB) tune it. Any file the test made that's still listed at the end is
    /// deleted.
    ///
    /// Uploads are held open unless asked; `MTP_UPLOAD_PACING=time:2000` sends them in
    /// windows of about 2 s where the device supports it (see [`upload_pacing_from_env`]). A
    /// dropped windowed upload (`drop`, `timeout`) must be gone by the time the next listing
    /// answers: nobody holds its handle, so the library deletes it. After any other windowed stop
    /// the partial object must hold a clean prefix of the file (the windows the phone
    /// acknowledged, never the stopped window's tail), which the test reads back and checks.
    ///
    /// ```sh
    /// MTP_UPLOAD_STOP=drop cargo test -p mtp-rs --test integration upload_stopped -- --ignored --nocapture
    /// ```
    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_upload_stopped_midway_then_session_works() {
        use std::ops::ControlFlow;

        let stop_mode = std::env::var("MTP_UPLOAD_STOP").unwrap_or_default();
        let drop_mode = stop_mode.trim() == "drop";
        let timeout_mode = stop_mode.trim() == "timeout";
        let stop_after = std::time::Duration::from_millis(
            std::env::var("MTP_UPLOAD_STOP_AFTER_MS")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(300),
        );
        let runs = std::env::var("MTP_UPLOAD_STOP_RUNS")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(10);
        let size = std::env::var("MTP_UPLOAD_STOP_SIZE")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&s| s > 0)
            .unwrap_or(256 * 1024 * 1024);
        let prefix = format!("mtp-rs-upload-stop-{}-", std::process::id());

        let Some((device, storage, folder)) = setup_with_writable_folder().await else {
            return;
        };
        let pacing = upload_pacing_from_env(mtp_rs::UploadPacing::HeldOpen);
        let windowed = device.capabilities().supports_windowed_upload
            && pacing != mtp_rs::UploadPacing::HeldOpen;
        tlog!("Pacing {pacing:?}, windowed: {windowed}");
        tlog!(
            "{} runs, {} MB each, stopping by {}",
            runs,
            size / 1_000_000,
            if drop_mode {
                "dropping the future"
            } else if timeout_mode {
                "dropping the future mid-transfer"
            } else {
                "ControlFlow::Break"
            }
        );

        let mut failures = Vec::new();
        for run in 0..runs {
            let percent = if run % 2 == 0 { 10 } else { 50 };
            let stop_at = size * percent / 100;
            let name = format!("{prefix}{run}.bin");
            tlog!("Run {run}: {name}, stopping at {percent}%");

            let started = Instant::now();
            let info = NewObjectInfo::file(&name, size);
            let outcome = if drop_mode {
                let source = StallingStream {
                    offset: 0,
                    stall_at: stop_at,
                    chunk_size: 1024 * 1024,
                };
                // The source stalls at `stop_at`; the timeout then drops the future there.
                let upload = storage.upload_with_pacing(Some(folder), info, source, pacing, |_| {
                    ControlFlow::Continue(())
                });
                match tokio::time::timeout(std::time::Duration::from_secs(3), upload).await {
                    Ok(result) => format!("finished on its own: {:?}", result.map(|_| ())),
                    Err(_) => "dropped".to_string(),
                }
            } else if timeout_mode {
                let source = PatternStream {
                    offset: 0,
                    total: size,
                    chunk_size: 1024 * 1024,
                };
                // The source is always ready, so the upload only yields while a USB transfer is
                // in flight (or between windows): that's where the timeout drops it.
                let upload = storage.upload_with_pacing(Some(folder), info, source, pacing, |_| {
                    ControlFlow::Continue(())
                });
                match tokio::time::timeout(stop_after, upload).await {
                    Ok(result) => format!("finished on its own: {:?}", result.map(|_| ())),
                    Err(_) => "dropped mid-transfer".to_string(),
                }
            } else {
                let source = PatternStream {
                    offset: 0,
                    total: size,
                    chunk_size: 1024 * 1024,
                };
                let mut broke_at = None;
                let result = storage
                    .upload_with_pacing(Some(folder), info, source, pacing, |p| {
                        if p.bytes_transferred >= stop_at {
                            broke_at.get_or_insert_with(Instant::now);
                            ControlFlow::Break(())
                        } else {
                            ControlFlow::Continue(())
                        }
                    })
                    .await;
                let after_break = broke_at.map_or(0.0, |t| t.elapsed().as_secs_f64());
                match result {
                    Ok(_) => "finished despite the break".to_string(),
                    Err(e) => format!(
                        "{:?}, partial {:?}, returned {after_break:.2} s after the break",
                        e.source, e.partial
                    ),
                }
            };
            tlog!(
                "  upload: {outcome} after {:.2} s",
                started.elapsed().as_secs_f64()
            );
            // A dropped windowed upload is deleted by the next operation; any other stop keeps
            // the acknowledged windows for the caller.
            let dropped = outcome.starts_with("dropped");

            let (mut listing, _) = timed("list folder", storage.list_objects(Some(folder))).await;
            if !matches!(listing, Some(Ok(_))) {
                failures.push(format!("run {run}: listing after the stop failed"));
                // Does the session come back by itself, or is it gone?
                (listing, _) = timed("list folder again", storage.list_objects(Some(folder))).await;
            }
            let partial = match listing {
                Some(Ok(objects)) => objects.into_iter().find(|o| o.filename == name),
                // A wedged session won't answer the rest either.
                _ => break,
            };
            match partial {
                Some(obj) => {
                    tlog!("  partial object listed: {} bytes", obj.size);
                    if windowed && dropped {
                        failures.push(format!(
                            "run {run}: a dropped windowed upload must be deleted, {} bytes listed",
                            obj.size
                        ));
                    }
                    let (info, _) = timed("object info", storage.get_object_info(obj.handle)).await;
                    if let Some(Ok(info)) = info {
                        tlog!("  partial object info: {} bytes", info.size);
                        if windowed {
                            // The acknowledged windows only: a clean prefix, no stopped tail.
                            let (clean, _) = timed(
                                "read the partial back",
                                holds_pattern_prefix(&storage, obj.handle, info.size),
                            )
                            .await;
                            if !matches!(clean, Some(Ok(true))) {
                                failures.push(format!(
                                    "run {run}: the partial isn't a clean prefix: {clean:?}"
                                ));
                            }
                            if info.size > stop_at && !timeout_mode {
                                failures.push(format!(
                                    "run {run}: {} bytes kept, past the stop at {stop_at}",
                                    info.size
                                ));
                            }
                        }
                    }
                    let (deleted, _) = timed("delete partial", storage.delete(obj.handle)).await;
                    if !matches!(deleted, Some(Ok(()))) {
                        failures.push(format!("run {run}: deleting the partial failed"));
                    }
                }
                None if windowed && dropped => tlog!("  deleted, as a dropped windowed upload"),
                None if windowed => {
                    failures.push(format!("run {run}: a windowed stop must keep the object"));
                }
                None => tlog!("  no partial object listed"),
            }
        }

        // Cleanup: whatever this run left behind.
        if let Ok(objects) = storage.list_objects(Some(folder)).await {
            for obj in objects
                .into_iter()
                .filter(|o| o.filename.starts_with(&prefix))
            {
                match storage.delete(obj.handle).await {
                    Ok(()) => tlog!("Cleanup: deleted {}", obj.filename),
                    Err(e) => tlog!("WARNING: couldn't delete {}: {:?}", obj.filename, e),
                }
            }
        }

        assert!(failures.is_empty(), "{failures:#?}");
        tlog!("Upload stop test PASSED");
    }

    /// The default pacing (`UploadPacing::KeepDates`, #68) on real hardware: a dated upload is
    /// held open and read back, a second dated upload is held open if the device kept the first
    /// one's date and windowed if it dropped it, and an undated upload is windowed. Then a 48 MiB
    /// dated upload: on a device that keeps held-open dates it first probes whether windows keep
    /// them too (#62), and goes in windows only if they do, so its date must survive either way.
    /// The other files are 16 MiB. Each is written step by step (`start_upload`) so the test can
    /// ask `is_windowed`, then read back byte for byte and deleted, and no probe file may be left
    /// in the folder.
    ///
    /// Expected on a Pixel 9 Pro XL: held, held, windowed, held, all dates 2019. On a Galaxy S23
    /// Ultra: held, windowed, windowed, windowed, dates "now". On a Redmi Note 9 Pro (windows keep
    /// dates): held, held, windowed, windowed, all dates 2019.
    ///
    /// ```sh
    /// cargo test -p mtp-rs --test integration default_upload_pacing -- --ignored --nocapture
    /// ```
    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_default_upload_pacing_keeps_dates() {
        let Some((device, storage, folder)) = setup_with_writable_folder().await else {
            return;
        };
        let can_window = device.capabilities().supports_windowed_upload;
        tlog!("supports_windowed_upload: {can_window}");
        let sent = mtp_rs::DateTime::new(2019, 6, 14, 10, 23, 0)
            .unwrap()
            .with_offset(mtp_rs::UtcOffset::UTC);
        let prefix = format!("mtp-rs-keep-dates-{}-", std::process::id());
        let mut made = Vec::new();
        let mut kept = Vec::new();

        const MIB: u64 = 1024 * 1024;
        for (step, dated, size) in [
            ("dated-1", true, 16 * MIB),
            ("dated-2", true, 16 * MIB),
            ("undated", false, 16 * MIB),
            ("dated-big", true, 48 * MIB),
        ] {
            let name = format!("{prefix}{step}.bin");
            let mut info = NewObjectInfo::file(&name, size);
            if dated {
                info = info.with_modified(sent);
            }
            let started = Instant::now();
            let mut upload = storage
                .start_upload(Some(folder), info, mtp_rs::UploadPacing::default())
                .await
                .expect("start_upload");
            let windowed = upload.is_windowed();
            let mut source = PatternStream {
                offset: 0,
                total: size,
                chunk_size: 1024 * 1024,
            };
            while let Some(chunk) = futures::StreamExt::next(&mut source).await {
                upload
                    .write_chunk(chunk.unwrap())
                    .await
                    .expect("write_chunk");
            }
            let handle = upload.finish().await.expect("finish");
            made.push(handle);
            let modified = storage.get_object_info(handle).await.unwrap().modified;
            tlog!(
                "{step}: windowed {windowed}, {:.2} s, modified {modified:?}",
                started.elapsed().as_secs_f64()
            );
            assert!(
                holds_pattern_prefix(&storage, handle, size).await.unwrap(),
                "{step}: content"
            );
            match step {
                "dated-1" => {
                    assert!(!windowed, "the first dated upload is held open");
                    kept.push(modified.map(|d| d.year) == Some(2019));
                }
                "dated-2" => assert_eq!(
                    windowed,
                    can_window && !kept[0],
                    "held open where the first kept its date, windowed where it didn't"
                ),
                "undated" => {
                    assert_eq!(windowed, can_window, "an undated upload goes in windows");
                }
                _ => {
                    if kept[0] {
                        assert_eq!(
                            modified.map(|d| d.year),
                            Some(2019),
                            "a big dated upload keeps its date, windowed or not"
                        );
                    } else {
                        assert_eq!(windowed, can_window, "dates are lost anyway, so windows");
                    }
                    tlog!("Windowed uploads keep dates: {}", windowed && kept[0]);
                }
            }
        }
        tlog!("The device keeps upload dates: {}", kept[0]);
        let leftovers: Vec<_> = storage
            .list_objects(Some(folder))
            .await
            .unwrap()
            .into_iter()
            .filter(|o| o.filename.starts_with(".mtp-rs-date-probe"))
            .map(|o| o.filename)
            .collect();
        assert!(
            leftovers.is_empty(),
            "date probe left behind: {leftovers:?}"
        );
        for handle in made {
            let _ = storage.delete(handle).await;
        }
        tlog!("Default upload pacing test PASSED");
    }

    /// `MTP_UPLOAD_PACING`: `held` for one `SendObject`, `fixed:<bytes>` for fixed windows,
    /// `time:<ms>` for windows of about that long, unset for `default`.
    fn upload_pacing_from_env(default: mtp_rs::UploadPacing) -> mtp_rs::UploadPacing {
        let value = std::env::var("MTP_UPLOAD_PACING").unwrap_or_default();
        let value = value.trim();
        if value == "held" {
            mtp_rs::UploadPacing::HeldOpen
        } else if let Some(bytes) = value.strip_prefix("fixed:") {
            mtp_rs::UploadPacing::FixedWindow(bytes.parse().expect("fixed:<bytes>"))
        } else if let Some(ms) = value.strip_prefix("time:") {
            mtp_rs::UploadPacing::MaxWindowTime(std::time::Duration::from_millis(
                ms.parse().expect("time:<ms>"),
            ))
        } else {
            default
        }
    }

    /// Whether the object holds exactly `len` bytes of the [`fill_pattern`] from offset 0.
    async fn holds_pattern_prefix(
        storage: &mtp_rs::mtp::Storage,
        handle: ObjectHandle,
        len: u64,
    ) -> Result<bool, Error> {
        let mut download = storage.download(handle, ByteRange::Full).await?;
        let mut offset = 0u64;
        let mut want = Vec::new();
        while let Some(chunk) = download.next_chunk().await {
            let chunk = chunk?;
            want.resize(chunk.len(), 0);
            fill_pattern(&mut want, offset);
            if want != chunk[..] {
                return Ok(false);
            }
            offset += chunk.len() as u64;
        }
        Ok(offset == len)
    }

    /// A windowed upload arrives whole, and another task's calls get in between windows (#62).
    ///
    /// Uploads a generated file (`MTP_PACED_UPLOAD_SIZE` bytes, default 1 GiB) twice: held open,
    /// then with `MTP_UPLOAD_PACING` (default: windows of about 2 s), while a second task lists
    /// the folder every 250 ms. Prints the throughput and how long each listing waited, reads
    /// each upload back against the pattern, and prints the date the phone gave it. Skips the
    /// comparison on a device without windowed uploads. `MTP_PACED_UPLOAD_RUNS` (default 1)
    /// repeats the windowed half.
    ///
    /// ```sh
    /// cargo test -p mtp-rs --release --test integration paced_upload -- --ignored --nocapture
    /// ```
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore]
    #[serial]
    async fn test_paced_upload_round_trip_with_listings() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        let size = std::env::var("MTP_PACED_UPLOAD_SIZE")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&s| s > 0)
            .unwrap_or(1024 * 1024 * 1024);
        let runs = std::env::var("MTP_PACED_UPLOAD_RUNS")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(1);
        let Some((device, storage, folder)) = setup_with_writable_folder().await else {
            return;
        };
        if !device.capabilities().supports_windowed_upload {
            tlog!("Device has no windowed uploads (no 0x95C2-0x95C5), skipping");
            return;
        }
        let prefix = format!("mtp-rs-paced-upload-{}-", std::process::id());
        let sent_date = mtp_rs::DateTime::new(2020, 1, 2, 3, 4, 5).unwrap();
        let windowed = upload_pacing_from_env(mtp_rs::UploadPacing::MaxWindowTime(
            mtp_rs::DEFAULT_UPLOAD_WINDOW_TIME,
        ));
        let mut pacings = vec![mtp_rs::UploadPacing::HeldOpen];
        pacings.extend(std::iter::repeat_n(windowed, runs as usize));
        let mut failures = Vec::new();

        for (i, pacing) in pacings.into_iter().enumerate() {
            let name = format!("{prefix}{i}.bin");
            let done = Arc::new(AtomicBool::new(false));
            let waits = Arc::new(Mutex::new(Vec::<f64>::new()));
            let lister = {
                let lister_storage = device.storages().await.unwrap().remove(0);
                let (done, waits) = (Arc::clone(&done), Arc::clone(&waits));
                tokio::spawn(async move {
                    while !done.load(Ordering::Relaxed) {
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        let t = Instant::now();
                        if lister_storage.list_objects(Some(folder)).await.is_err() {
                            break;
                        }
                        waits.lock().unwrap().push(t.elapsed().as_secs_f64());
                    }
                })
            };
            let source = PatternStream {
                offset: 0,
                total: size,
                chunk_size: 1024 * 1024,
            };
            let info = NewObjectInfo::file(&name, size).with_modified(sent_date);
            let started = Instant::now();
            let upload = storage.upload_with_pacing(Some(folder), info, source, pacing, |_| {
                std::ops::ControlFlow::Continue(())
            });
            let result = tokio::time::timeout(std::time::Duration::from_secs(600), upload).await;
            let took = started.elapsed();
            done.store(true, Ordering::Relaxed);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(60), lister).await;
            let handle = match result {
                Ok(Ok(h)) => h,
                Ok(Err(e)) => {
                    failures.push(format!("{pacing:?}: upload failed: {e:?}"));
                    break;
                }
                Err(_) => {
                    failures.push(format!("{pacing:?}: upload hung"));
                    break;
                }
            };
            let mut waits = waits.lock().unwrap().clone();
            waits.sort_by(f64::total_cmp);
            let median = waits.get(waits.len() / 2).copied().unwrap_or(0.0);
            let max = waits.last().copied().unwrap_or(0.0);
            tlog!(
                "{pacing:?}: {:.0} MB/s ({:.2} s); {} listings, waited median {:.0} ms, max {:.0} ms",
                size as f64 / 1e6 / took.as_secs_f64(),
                took.as_secs_f64(),
                waits.len(),
                median * 1000.0,
                max * 1000.0
            );
            if pacing != mtp_rs::UploadPacing::HeldOpen && max > 6.0 {
                failures.push(format!("{pacing:?}: a listing waited {max:.1} s"));
            }
            match storage.get_object_info(handle).await {
                Ok(info) => {
                    tlog!(
                        "  read back: size {}, modified {:?} (sent {sent_date:?})",
                        info.size,
                        info.modified
                    );
                    if info.size != size {
                        failures.push(format!("{pacing:?}: size {} not {size}", info.size));
                    }
                }
                Err(e) => failures.push(format!("{pacing:?}: object info: {e:?}")),
            }
            let listed = storage.list_objects(Some(folder)).await.unwrap_or_default();
            if !listed
                .iter()
                .any(|o| o.handle == handle && o.filename == name)
            {
                failures.push(format!("{pacing:?}: the handle changed after the upload"));
            }
            match holds_pattern_prefix(&storage, handle, size).await {
                Ok(true) => tlog!("  content matches"),
                other => failures.push(format!("{pacing:?}: content differs: {other:?}")),
            }
            if let Err(e) = storage.delete(handle).await {
                failures.push(format!("{pacing:?}: delete: {e:?}"));
            }
        }

        if let Ok(objects) = storage.list_objects(Some(folder)).await {
            for obj in objects
                .into_iter()
                .filter(|o| o.filename.starts_with(&prefix))
            {
                let _ = storage.delete(obj.handle).await;
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// A paced download lets another task's listings in between windows, one window's wait at
    /// most, on a multi-thread runtime (#62, #65). The download-side twin of
    /// `test_paced_upload_round_trip_with_listings`.
    ///
    /// Uploads a generated file (`MTP_PACED_DOWNLOAD_SIZE` bytes, default 1 GiB) held open, then
    /// downloads it held open and with the default pacing while a second task lists the folder
    /// every 250 ms. Prints the throughput and how long each listing waited, and checks every
    /// downloaded byte against the pattern. `MTP_PACED_DOWNLOAD_RUNS` (default 1) repeats the
    /// paced half.
    ///
    /// ```sh
    /// cargo test -p mtp-rs --release --test integration paced_download_with_listings -- --ignored --nocapture
    /// ```
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore]
    #[serial]
    async fn test_paced_download_with_listings_from_another_task() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        let size = std::env::var("MTP_PACED_DOWNLOAD_SIZE")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&s| s > 0)
            .unwrap_or(1024 * 1024 * 1024);
        let runs = std::env::var("MTP_PACED_DOWNLOAD_RUNS")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(1);
        let Some((device, storage, folder)) = setup_with_writable_folder().await else {
            return;
        };
        let name = format!("mtp-rs-paced-download-{}.bin", std::process::id());
        let source = PatternStream {
            offset: 0,
            total: size,
            chunk_size: 1024 * 1024,
        };
        let handle = match storage
            .upload_with_pacing(
                Some(folder),
                NewObjectInfo::file(&name, size),
                source,
                mtp_rs::UploadPacing::HeldOpen,
                |_| std::ops::ControlFlow::Continue(()),
            )
            .await
        {
            Ok(h) => h,
            Err(e) => panic!("upload of the test file failed: {e:?}"),
        };
        let mut pacings = vec![DownloadPacing::HeldOpen];
        pacings.extend(std::iter::repeat_n(
            DownloadPacing::default(),
            runs as usize,
        ));
        let mut failures = Vec::new();

        for pacing in pacings {
            let done = Arc::new(AtomicBool::new(false));
            let waits = Arc::new(Mutex::new(Vec::<f64>::new()));
            let lister = {
                let lister_storage = device.storages().await.unwrap().remove(0);
                let (done, waits) = (Arc::clone(&done), Arc::clone(&waits));
                tokio::spawn(async move {
                    while !done.load(Ordering::Relaxed) {
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        let t = Instant::now();
                        if lister_storage.list_objects(Some(folder)).await.is_err() {
                            break;
                        }
                        waits.lock().unwrap().push(t.elapsed().as_secs_f64());
                    }
                })
            };
            let started = Instant::now();
            let download = async {
                let mut download = storage
                    .download_with_pacing(handle, ByteRange::Full, pacing)
                    .await?;
                let mut offset = 0u64;
                let mut want = Vec::new();
                while let Some(chunk) = download.next_chunk().await {
                    let chunk = chunk?;
                    want.resize(chunk.len(), 0);
                    fill_pattern(&mut want, offset);
                    if want != chunk[..] {
                        return Ok::<_, Error>(Err(format!("bytes differ near offset {offset}")));
                    }
                    offset += chunk.len() as u64;
                }
                Ok(Ok(offset))
            };
            let result = tokio::time::timeout(std::time::Duration::from_secs(600), download).await;
            let took = started.elapsed();
            done.store(true, Ordering::Relaxed);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(60), lister).await;
            match result {
                Ok(Ok(Ok(len))) if len == size => {}
                Ok(Ok(Ok(len))) => failures.push(format!("{pacing:?}: {len} bytes, not {size}")),
                Ok(Ok(Err(e))) => failures.push(format!("{pacing:?}: {e}")),
                Ok(Err(e)) => {
                    failures.push(format!("{pacing:?}: download failed: {e:?}"));
                    break;
                }
                Err(_) => {
                    failures.push(format!("{pacing:?}: download hung"));
                    break;
                }
            }
            let mut waits = waits.lock().unwrap().clone();
            waits.sort_by(f64::total_cmp);
            let median = waits.get(waits.len() / 2).copied().unwrap_or(0.0);
            let max = waits.last().copied().unwrap_or(0.0);
            tlog!(
                "{pacing:?}: {:.0} MB/s ({:.2} s); {} listings, waited median {:.0} ms, max {:.0} ms",
                size as f64 / 1e6 / took.as_secs_f64(),
                took.as_secs_f64(),
                waits.len(),
                median * 1000.0,
                max * 1000.0
            );
            if pacing != DownloadPacing::HeldOpen && max > 6.0 {
                failures.push(format!("{pacing:?}: a listing waited {max:.1} s"));
            }
        }

        if let Err(e) = storage.delete(handle).await {
            failures.push(format!("delete: {e:?}"));
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// Small uploads while another task lists the same folder in a loop: no listing may land
    /// between an upload's `SendObjectInfo` and `SendObject`, since Android forgets the info and
    /// refuses the data (#62, docs/uploads.md § Held-open uploads). Stops at the first failed upload.
    ///
    /// `MTP_TEST_INTERLEAVE_UPLOADS` (default 1000) sets the count, `MTP_TEST_INTERLEAVE_GAP_MS`
    /// (default 20) the pause after each upload that lets the lister in. `MTP_TEST_INTERLEAVE_SPLIT=1`
    /// sends the two phases as two calls on a raw `ptp::` session, the shape `MtpDevice::upload`
    /// had before the fix, to see whether the gap is hit on hardware. On a Pixel a hit is expected
    /// to wedge MTP until a replug, so run that mode last. It uses `MTP_TEST_FOLDER`, else
    /// `Download`.
    ///
    /// ```sh
    /// cargo test -p mtp-rs --release --test integration upload_with_concurrent_listings -- --ignored --nocapture
    /// ```
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore]
    #[serial]
    async fn test_upload_with_concurrent_listings() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;

        let uploads = std::env::var("MTP_TEST_INTERLEAVE_UPLOADS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(1000);
        let prefix = format!("mtp-rs-interleave-{}-", std::process::id());
        let payload = Bytes::from(vec![0x5Au8; 1024]);
        let done = Arc::new(AtomicBool::new(false));
        let listings = Arc::new(AtomicUsize::new(0));
        let started = Instant::now();
        let mut failure = None;
        let mut uploaded = 0;
        // The session lock isn't fair: with no pause the uploader takes it straight back and
        // the lister barely runs (8 listings during 1,000 uploads on a Pixel 9 Pro XL).
        let gap = std::time::Duration::from_millis(
            std::env::var("MTP_TEST_INTERLEAVE_GAP_MS")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(20),
        );

        if crate::env_enabled("MTP_TEST_INTERLEAVE_SPLIT") {
            use mtp_rs::ptp::{ObjectFormatCode, ObjectHandle as PtpHandle, ObjectInfo};
            let device = match crate::open_test_ptp().await {
                Ok(d) => d,
                Err(e) => panic!("open device: {e}"),
            };
            // Sets drain-on-cancel for Android, as `MtpDevice` does.
            device.get_device_info().await.unwrap();
            let session = Arc::new(device.open_session().await.unwrap());
            let storage = session.get_storage_ids().await.unwrap()[0];
            let wanted = std::env::var("MTP_TEST_FOLDER").unwrap_or_else(|_| "Download".into());
            let mut folder = None;
            for h in session
                .get_object_handles(storage, None, Some(PtpHandle::ALL))
                .await
                .unwrap()
            {
                if session.get_object_info(h).await.unwrap().filename == wanted {
                    folder = Some(h);
                    break;
                }
            }
            let folder = folder.unwrap_or_else(|| panic!("no {wanted} folder at the root"));
            tlog!("Split mode: raw ptp session, {uploads} uploads into {wanted}");
            let lister = {
                let (session, done, listings) = (
                    Arc::clone(&session),
                    Arc::clone(&done),
                    Arc::clone(&listings),
                );
                tokio::spawn(async move {
                    while !done.load(Ordering::Relaxed) {
                        if session
                            .get_object_handles(storage, None, Some(folder))
                            .await
                            .is_err()
                        {
                            break;
                        }
                        listings.fetch_add(1, Ordering::Relaxed);
                    }
                })
            };
            for i in 0..uploads {
                // Outside the crate `ObjectInfo` is non-exhaustive: start from the default.
                #[allow(clippy::field_reassign_with_default)]
                let info = {
                    let mut info = ObjectInfo::default();
                    info.format = ObjectFormatCode::Undefined;
                    info.size = payload.len() as u64;
                    info.filename = format!("{prefix}{i}.bin");
                    info
                };
                let upload = async {
                    let (_, _, h) = session.send_object_info(storage, folder, &info).await?;
                    let data = futures::stream::iter(vec![Ok(payload.clone())]);
                    session
                        .send_object_stream(payload.len() as u64, data)
                        .await?;
                    session.delete_object(h).await
                };
                match tokio::time::timeout(std::time::Duration::from_secs(40), upload).await {
                    Ok(Ok(())) => uploaded += 1,
                    Ok(Err(e)) => failure = Some(format!("upload {i}: {e}")),
                    Err(_) => failure = Some(format!("upload {i}: no answer in 40 s")),
                }
                if failure.is_some() {
                    break;
                }
                tokio::time::sleep(gap).await;
            }
            done.store(true, Ordering::Relaxed);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(40), lister).await;
        } else {
            let Some((device, storage, folder)) = setup_with_writable_folder().await else {
                return;
            };
            tlog!("MtpDevice::upload, {uploads} uploads");
            let lister = {
                let lister_storage = device.storages().await.unwrap().remove(0);
                let (done, listings) = (Arc::clone(&done), Arc::clone(&listings));
                tokio::spawn(async move {
                    while !done.load(Ordering::Relaxed) {
                        if lister_storage.list_objects(Some(folder)).await.is_err() {
                            break;
                        }
                        listings.fetch_add(1, Ordering::Relaxed);
                    }
                })
            };
            for i in 0..uploads {
                let info = NewObjectInfo::file(format!("{prefix}{i}.bin"), payload.len() as u64);
                let data = futures::stream::iter(vec![Ok::<_, std::io::Error>(payload.clone())]);
                let upload = async {
                    let h = storage.upload(Some(folder), info, data).await?;
                    storage.delete(h).await
                };
                match tokio::time::timeout(std::time::Duration::from_secs(40), upload).await {
                    Ok(Ok(())) => uploaded += 1,
                    Ok(Err(e)) => failure = Some(format!("upload {i}: {e}")),
                    Err(_) => failure = Some(format!("upload {i}: no answer in 40 s")),
                }
                if failure.is_some() {
                    break;
                }
                tokio::time::sleep(gap).await;
            }
            done.store(true, Ordering::Relaxed);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(40), lister).await;
            if let Ok(objects) = storage.list_objects(Some(folder)).await {
                for obj in objects
                    .into_iter()
                    .filter(|o| o.filename.starts_with(&prefix))
                {
                    let _ = storage.delete(obj.handle).await;
                }
            }
        }

        tlog!(
            "{uploaded} uploads and {} listings in {:.1?}",
            listings.load(Ordering::Relaxed),
            started.elapsed()
        );
        assert!(failure.is_none(), "{failure:?}");
    }

    /// A copy on the device that outlasts the bulk timeout completes, and the call after a
    /// dropped one waits for its answer instead of timing out behind it (#79).
    ///
    /// Android runs a whole copy inside the transaction. Rather than a copy past 30 s (many
    /// GB), the copies run on a second session with a short bulk timeout
    /// (`MTP_TEST_LONG_COPY_TIMEOUT_MS`, 1,000 by default), which a 1 GiB copy outlasts on a
    /// phone. The upload and folders are made first at the usual timeout: a 1 s bulk timeout is
    /// too short for an upload's own writes.
    ///
    /// ```sh
    /// MTP_TEST_LONG_COPY=1 cargo test -p mtp-rs --test integration long_copy -- --ignored --nocapture
    /// ```
    ///
    /// Writes the file three times over (`MTP_TEST_LONG_COPY_SIZE` bytes, 1 GiB by default), and
    /// deletes it all at the end.
    #[tokio::test]
    #[ignore]
    #[serial]
    async fn test_long_copy_outlasting_the_bulk_timeout() {
        if !env_enabled("MTP_TEST_LONG_COPY") {
            tlog!("SKIPPING: set MTP_TEST_LONG_COPY=1 (writes 3x MTP_TEST_LONG_COPY_SIZE bytes)");
            return;
        }
        let env_u64 = |name: &str| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|&s| s > 0)
        };
        let size = env_u64("MTP_TEST_LONG_COPY_SIZE").unwrap_or(1024 * 1024 * 1024);
        let copy_timeout = std::time::Duration::from_millis(
            env_u64("MTP_TEST_LONG_COPY_TIMEOUT_MS").unwrap_or(1000),
        );

        let (file, first, second, folder) = {
            let Some((_device, storage, folder)) = setup_with_writable_folder().await else {
                return;
            };
            let tag = std::process::id();
            let source = PatternStream {
                offset: 0,
                total: size,
                chunk_size: 1024 * 1024,
            };
            let started = Instant::now();
            let file = storage
                .upload(
                    Some(folder),
                    NewObjectInfo::file(format!("mtp-rs-long-copy-{tag}.bin"), size),
                    source,
                )
                .await
                .expect("upload the file to copy");
            tlog!(
                "Uploaded {} bytes in {:.1} s",
                size,
                started.elapsed().as_secs_f64()
            );
            let first = storage
                .create_folder(Some(folder), &format!("mtp-rs-long-copy-a-{tag}"))
                .await
                .expect("create the first destination");
            let second = storage
                .create_folder(Some(folder), &format!("mtp-rs-long-copy-b-{tag}"))
                .await
                .expect("create the second destination");
            (file, first, second, folder)
        };

        // Android keeps handles across sessions of one server, so they carry over.
        let device = MtpDevice::builder()
            .timeout(copy_timeout)
            .open_first()
            .await
            .expect("reopen with the short timeout");
        let storage = device
            .storages()
            .await
            .expect("storages")
            .into_iter()
            .next()
            .expect("a storage");

        let outcome = async {
            let started = Instant::now();
            let copy = storage.copy_object(file, first, None).await;
            tlog!(
                "Copy took {:.2} s (bulk timeout {:.1} s): {:?}",
                started.elapsed().as_secs_f64(),
                copy_timeout.as_secs_f64(),
                copy
            );
            copy.expect("a copy past the bulk timeout completes");
            if started.elapsed() <= copy_timeout {
                tlog!("WARNING: the copy beat the bulk timeout, so this run proves little");
            }

            let started = Instant::now();
            let dropped = tokio::time::timeout(
                std::time::Duration::from_millis(300),
                storage.copy_object(file, second, None),
            )
            .await;
            assert!(dropped.is_err(), "the second copy answered within 300 ms");
            let listed = storage
                .list_objects(Some(second))
                .await
                .expect("the listing after a dropped copy waits for it, then runs");
            tlog!(
                "Listing after the dropped copy returned in {:.2} s with {} object(s)",
                started.elapsed().as_secs_f64(),
                listed.len()
            );
            assert_eq!(listed.len(), 1, "the phone finished the dropped copy");
            storage
                .list_objects(Some(folder))
                .await
                .expect("the session is in step");
        };
        // Catch a panic so the cleanup below still runs.
        let outcome = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(outcome)).await;

        for handle in [first, second, file] {
            if let Err(e) = storage.delete(handle).await {
                tlog!("Cleanup: deleting {:?} failed: {e}", handle);
            }
        }
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }
}
