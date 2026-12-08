# mtp-rs

[![Crates.io](https://img.shields.io/crates/v/mtp-rs)](https://crates.io/crates/mtp-rs)
[![docs.rs](https://img.shields.io/docsrs/mtp-rs)](https://docs.rs/mtp-rs)
[![CI](https://github.com/vdavid/mtp-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/vdavid/mtp-rs/actions/workflows/ci.yml)
[![License](https://img.shields.io/crates/l/mtp-rs)](LICENSE-MIT)
[![MSRV](https://img.shields.io/badge/MSRV-1.90-blue)](https://blog.rust-lang.org/2025/09/18/Rust-1.90.0/)

A pure-Rust, async MTP/PTP library.
No C dependencies, and faster than libmtp on big files: 1.3x on 1 GB downloads and 1.8x on 1 GB uploads to a Pixel 9 Pro XL.
Lists big Android folders fast: 3,248 photos in 0.4 s.

Used in production by [Cmdr](https://getcmdr.com), a fast, keyboard-first file manager for macOS, to copy files to and from Android phones on a Mac without Android File Transfer.

Talk to Android phones, e-book readers incl. Kindle, and digital cameras over USB.
No `libmtp`, no `libusb`, no FFI, just async Rust built on [`nusb`](https://crates.io/crates/nusb).

**Why this matters:**

- Cross-compile without system lib headaches
- No `pkg-config`, no `-sys` crates, no `build.rs` surprises
- Works anywhere Rust compiles (including `musl` and cross-compilation targets)
- Fully async and runtime-agnostic
- [Virtual device mode](#virtual-device-testing-without-hardware) for testing without a USB device plugged in

Want a ready-made command-line tool on top of this library? See [`mtp-rs-cli`](https://crates.io/crates/mtp-rs-cli).

## What it does

- Connect to devices over USB
- List, download, upload, delete, move, copy, and rename files
- Create, delete, and rename folders
- Stream large file downloads and uploads with continued progress indication
- Listen for device events (file added, storage removed, etc.)
- See free space
- Report the negotiated USB link speed per device (USB 1.0 low through USB 3.2 Gen 2) so you can warn users when a fast device is throttled by a slow cable or port
- Also exposes a lower-level interface for PTP, so it can be used for cameras too.

## What it doesn't do

- MTPZ (the DRM extension some old devices used)
- Playlists, tracks, albums, and custom operations
- Vendor-specific extensions
- Legacy Android device quirks (pre-5.0 devices)

We intentionally didn't want to support these because they're rarely needed now, and it'd be a nightmare to test.
[libmtp](https://github.com/libmtp/libmtp/) has an impressive collection of device quirks, but it's LGPL-1.1 licensed,
and I wanted to do MIT/Apache-2.0 for broader access. So copying that code was also not an option.

## Quick start

A simple test would be this:

```rust
use mtp_rs::mtp::MtpDevice;

#[tokio::main]
async fn main() -> Result<(), mtp_rs::Error> {
    // Connect to the first MTP device
    let device = MtpDevice::open_first().await?;

    println!("Connected to {} {}",
             device.device_info().manufacturer,
             device.device_info().model);

    // List storages (internal storage, SD card, etc.)
    for storage in device.storages().await? {
        println!("{}: {:.2} GB free",
                 storage.info().description,
                 storage.info().free_space_bytes as f64 / 1e9);

        // List files in root
        for file in storage.list_objects(None).await? {
            let icon = if file.is_folder() { "📁" } else { "📄" };
            println!("  {} {}", icon, file.filename);
        }
    }

    Ok(())
}
```

## Cancellation

Long operations on large folders (Android `/DCIM/Camera` with 1k+ photos, recursive deletes) are made up of many small per-object USB roundtrips. Pass a [`CancelToken`](https://docs.rs/mtp-rs/latest/mtp_rs/struct.CancelToken.html) to bail mid-loop within one roundtrip's latency:

```rust
use mtp_rs::{CancelToken, mtp::MtpDevice};

#[tokio::main]
async fn main() -> Result<(), mtp_rs::Error> {
    let device = MtpDevice::open_first().await?;
    let storage = &device.storages().await?[0];

    let cancel = CancelToken::new();

    // Fire the cancel from another task.
    let cancel_for_task = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        cancel_for_task.cancel();
    });

    match storage.list_objects_with_cancel(None, Some(&cancel)).await {
        Ok(objects) => println!("Listed {} objects", objects.len()),
        Err(mtp_rs::Error::Cancelled) => println!("Cancelled mid-listing"),
        Err(e) => return Err(e),
    }
    Ok(())
}
```

`CancelToken` is `Arc`-backed (cheap to clone), `Send + Sync`, and one-way (no reset, make a fresh token per logical operation). Streaming downloads use a separate mechanism: see [`FileDownload::cancel`](https://docs.rs/mtp-rs/latest/mtp_rs/mtp/struct.FileDownload.html#method.cancel) for USB SIC class-cancel.

## Installation

Add to your `Cargo.toml`:

```toml
[dependencies]
mtp-rs = "0.39"
```

You'll also need an async runtime. The library is runtime-agnostic, but [tokio](https://github.com/tokio-rs/tokio) is
the most common choice:

```toml
[dependencies]
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

### MSRV

mtp-rs supports the Rust releases from the last 12 months, currently Rust 1.90 or newer. Raising this minimum is a
minor version bump (like 0.36 to 0.37), and the changelog always says so. When one of mtp-rs's dependencies ships a
release that needs a newer Rust than yours, Cargo's MSRV-aware resolver (on by default with `resolver = "3"` or edition
2024) picks a version your Rust can build.

## Stability

We're heading to 1.0, and this is already how we work:

- **SemVer covers the stable core**: everything at the crate root, plus `mtp::` and `ptp::`. Before 1.0 a minor can
  break (0.37 to 0.38), and the changelog tells you how to migrate. `cargo-semver-checks` in CI catches accidental breaks.
- **Not covered**: the `unstable-raw`, `virtual-device`, and `fuzzing` features (`fuzzing` exists only for the repo's
  fuzz targets), the `tracing` feature's event names and fields, and log output. These can change in any release.
- **Default values aren't API.** We can change a timeout or a window size in any release. The changelog says so.
- **Pure fixes ship as patches**, so `cargo update` gets them. Minors are for features and (before 1.0) breaking changes.
- **Security fixes** may change behavior in a minor. Only the latest release gets fixes (no backports). See
  [SECURITY.md](https://github.com/vdavid/mtp-rs/blob/main/SECURITY.md).
- **MSRV**: Rust releases from the last 12 months, so 1.90 today. Raising it is a minor bump with a changelog line, not
  a SemVer break.

The `unstable-raw` feature is the escape hatch for when you enumerate USB devices with `nusb` yourself or bring your own
transport. It turns on `mtp_rs::transport`, `MtpDeviceBuilder::open_nusb_device`, and `PtpSession::open`. They expose
`nusb` types, so any `nusb` bump can change them. Most folks don't need it: list devices with `MtpDevice::list_devices()`
(or `PtpDevice::list_devices()`), then open by serial or location.

## Platform notes

### Linux

You may need udev rules to access USB devices without root. Create `/etc/udev/rules.d/99-mtp.rules`:

```
SUBSYSTEM=="usb", ATTR{idVendor}=="*",  MODE="0666"
```

Then run `sudo udevadm control --reload-rules`.

### macOS

It's a bit of a nightmare because macOS's built-in `ptpcamerad` daemon automatically claims MTP/PTP devices right on
connection, blocking other apps. This sucks because it it NOT `MTP`, just `PTP`, so Android phones, Kindles, etc.
won't be able to sync files through it, and at the same time, other apps (like potentially yours if you're looking at
this) will be unable to access the device. 🤯

One more potential offender is [Android File Transfer](https://www.android-file-transfer-mac.com/): If installed, it
spawns a process that also grabs devices. You must quit it before trying to connect to an MTP device using this (or,
honestly, any) library.

**Workarounds:**

1. **Kill loop**: Run this in Terminal while using your app:
   ```bash
   while true; do pkill -9 ptpcamerad 2>/dev/null; sleep 1; done
   ```

2. **Disable `ptpcamerad`**: Persistent, but may break Photos.app:

   ```bash
   sudo launchctl disable system/com.apple.ptpcamerad
   ```

**Other tips for app developers:**

- This library provides `Error::is_exclusive_access()`. Use this to detect this condition and guide users to apply
  one of the workarounds above.
- Query IORegistry for `UsbExclusiveOwner` to show which process (pid, name) holds the device for even more helpful info
- App Store sandboxed apps cannot kill processes. If your app is such, then provide the command for users to run
  manually.
  If your app isn't in the App Store, then you're in a better position and may be able to use the workarounds, BUT
  it's a bit murky territory with Apple.
- See [Cmdr](https://github.com/getcmdr/cmdr) and [Commander One](https://mac.eltima.com/file-manager.html) for UX
  inspiration on handling this gracefully.

### Windows

Works out of the box via the native Windows Portable Devices (WPD) COM backend — no driver install
(no Zadig), no extra dependencies. mtp-rs uses Windows' own MTP stack, so the high-level `mtp::` API
auto-selects the WPD backend and you write the same code as on Linux and macOS. Verified on a
Pixel 9 Pro XL.

The low-level `ptp::` USB API is WinUSB-only on Windows: it reaches a device only when that device's
interface is bound to WinUSB (a camera, or a device you've bound with Zadig). Phones are bound to the
WPD driver, so reach them through `mtp::` (WPD), not `ptp::`.

Windows' driver can stall any call for minutes after files change on the phone (seen at 5–6 minutes), and File
Explorer stalls the same way. Calls then carry on normally. To tell your users instead of going silent, wrap calls in
a timeout. Dropping the future is safe, but later calls queue behind the stuck one, and a delete can still finish
after you gave up.

## Examples

These might come in handy:

### Download a file

```rust
let storage = & device.storages().await?[0];

// Find a file
let files = storage.list_objects(None).await?;
let photo = files.iter().find( | f| f.filename == "photo.jpg").unwrap();

// Download it
let data = storage.download_to_vec(photo.handle).await?;
std::fs::write("photo.jpg", data) ?;
```

### Upload a file

```rust
use mtp_rs::mtp::NewObjectInfo;
use bytes::Bytes;

let content = std::fs::read("document.pdf") ?;
let info = NewObjectInfo::file("document.pdf", content.len() as u64);

let stream = futures::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(content))]);
let handle = storage.upload(None, info, Box::pin(stream)).await?;

println!("Uploaded with handle {:?}", handle);
```

On Android phones (`device.capabilities().supports_windowed_upload` is `true`) an upload can go out in windows of about two seconds each, freeing the device between them the way `download` reads (see below): a folder listing during a big upload then waits for one window, not for the whole file. Each window costs 1–3 ms, well under 1% of the speed. Devices without Android's edit operations, and Windows, always upload in one piece, and the device is busy until it ends.

Windows have one catch: on most Android phones they lose the modification date in `NewObjectInfo`. Android stamps it when the file is created, and every write after that moves it to the time of the write, so the file ends up dated when its last window arrived, and Android can't set the date afterwards. A held-open upload keeps it on a Pixel. A Galaxy S23 Ultra drops it either way, and a Redmi Note 9 Pro keeps it either way.

So by default (`UploadPacing::KeepDates`), `upload` keeps the date wherever it can and uses windows everywhere else:

- An upload with a date goes out in one piece, so the date survives.
- An upload without a date goes in windows.
- After the first dated upload, the library reads the date back once. If the phone dropped it anyway (a Galaxy S23 Ultra does), dated uploads go in windows too for the rest of the session, since holding them open keeps nothing.
- Before the first dated upload of 32 MiB or more, the library asks once whether windows keep dates on this phone: it uploads a one-byte hidden file in one window, reads its date back, and deletes it. If the date survived (a Redmi Note 9 Pro keeps it), dated uploads go in windows too, date and all.

To choose for yourself, pass a pacing per upload or for a whole device:

```rust
use mtp_rs::{MtpDevice, UploadPacing, DEFAULT_UPLOAD_WINDOW_TIME};
use std::ops::ControlFlow;

let windows = UploadPacing::MaxWindowTime(DEFAULT_UPLOAD_WINDOW_TIME);
// One upload:
storage.upload_with_pacing(None, info, stream, windows, |_| ControlFlow::Continue(())).await?;
// Every `upload` on this device:
let device = MtpDevice::builder().upload_pacing(windows).open_first().await?;
```

`UploadPacing::HeldOpen` sends every file in one piece.

If your app has its own lock around the device, `storage.start_upload(..)` returns a `FileUpload` you feed chunk by chunk with `write_chunk`. `upload.holds_session()` tells you when it's safe to let other work in: it's `false` between windows. See `examples/upload_with_app_lock.rs`.

If an upload stops partway (an error, `ControlFlow::Break` from the progress callback, or `FileUpload::cancel`), the device may keep the object. `upload()` returns an `UploadError` whose `partial` field carries that object's handle so you decide what to do; the library doesn't delete it. A held-open upload to Android leaves nothing (`partial` is `None`), and other devices may keep an empty or truncated object. A windowed upload keeps exactly the windows the device acknowledged, a clean prefix of the file. One exception: if you drop a windowed upload before it finishes, nobody gets the handle, so the library deletes the object with the next call on the device, since a file cut short under its real name looks like a complete one.

```rust
match storage.upload(None, info, Box::pin(stream)).await {
    Ok(handle) => println!("Uploaded with handle {:?}", handle),
    Err(e) => {
        if let Some(partial) = e.partial {
            // Discard the incomplete file.
            storage.delete(partial).await?;
        }
        return Err(e.source); // `UploadError: Into<Error>` keeps `?` ergonomic.
    }
}
```

### Download with progress

`download` streams a file in chunks. Peak memory is one 64 KiB USB read, whatever the file's size.

```rust
use mtp_rs::ByteRange;

let mut download = storage.download(file.handle, ByteRange::Full).await?;
println!("Downloading {} bytes...", download.size());

while let Some(chunk) = download.next_chunk().await {
    file_on_disk.write_all(&chunk?)?;
    println!("{:.1}%", download.progress() * 100.0);
}
```

Under the hood it reads the file in windows of about two seconds each, sized from the measured speed, and frees the device between them. So a cancel stops within about two seconds (on Android a cancel can't cut a transfer short, it has to read it to the end), and a folder listing during a big download waits at most that long. The windows cost about 1% of the speed. Pass `ByteRange::From(download.offset())` to resume after a cancel, or `ByteRange::Range { offset, len }` for a bounded slice.

To pick another pacing, use `download_with_pacing`:

```rust
use mtp_rs::DownloadPacing;
use std::time::Duration;

// Fastest, but the device is busy until the end, and a cancel on Android reads the whole rest.
storage.download_with_pacing(file.handle, ByteRange::Full, DownloadPacing::HeldOpen).await?;
// Stop within half a second instead.
storage.download_with_pacing(file.handle, ByteRange::Full, DownloadPacing::MaxCancelDelay(Duration::from_millis(500))).await?;
// Fixed 32 MiB windows.
storage.download_with_pacing(file.handle, ByteRange::Full, DownloadPacing::FixedWindow(32 << 20)).await?;
```

If your app has its own lock around the device, `download.holds_session()` tells you when it's safe to let other work in: it's `false` between windows.

`download.modified()` and `download.created()` return the file's dates at no extra cost. Most devices, Android included, write them without a time zone, in the device's local time, so `DateTime::offset` is usually `None`. The library doesn't guess the zone: `to_unix_seconds()` answers only when the device gave an offset, and `to_unix_seconds_with_fallback(zone)` lets you pick one, often the computer's own local offset:

```rust
use mtp_rs::UtcOffset;

if let Some(modified) = download.modified() {
    let local = UtcOffset::from_minutes(120).unwrap(); // say, Stockholm in summer
    let unix_secs = modified.to_unix_seconds_with_fallback(local);
}
```

### Partial reads (byte ranges)

Useful for previews, thumbnails, streaming media, or random access into large files:

```rust
// First 1 MB of a file
let head = storage.read_range(file.handle, 0, 1024 * 1024).await?;

// Read from the middle
let middle = storage.read_range(file.handle, 5_000_000, 100_000).await?;

// Offsets past 4 GB work on devices that advertise the 64-bit partial read
// (most modern Android devices do): 64 KB at offset 6 GB.
let chunk = storage.read_range(file.handle, 6 * 1024 * 1024 * 1024, 65536).await?;
```

`read_range` reads at most `u32::MAX` bytes per call. For a bigger span, stream it with
`download(handle, ByteRange::Range { offset, len })`.

### Listen for events

`next_event()` awaits indefinitely, so wrap it in a timeout to allow checking for shutdown, etc.:

```rust
use tokio::time::{timeout, Duration};

loop {
    match timeout(Duration::from_millis(200), device.next_event()).await {
        Ok(Ok(event)) => match event {
            DeviceEvent::ObjectAdded { handle } => {
                println!("New file: {:?}", handle);
            }
            DeviceEvent::StoreRemoved { storage_id } => {
                println!("Storage unplugged: {:?}", storage_id);
            }
            _ => {}
        },
        Ok(Err(Error::Disconnected)) => break,
        Ok(Err(e)) => eprintln!("Error: {}", e),
        Err(_) => continue, // Timeout, check for shutdown, etc.
    }
}
```

## Virtual device (testing without hardware)

The `virtual-device` feature lets you test MTP client code against a local filesystem directory instead of a real USB
device. Enable it in your `Cargo.toml`:

```toml
[dev-dependencies]
mtp-rs = { version = "0.39", features = ["virtual-device"] }
```

### Direct usage

```rust
use std::path::PathBuf;
use mtp_rs::MtpDevice;
use mtp_rs::virtual_device::{VirtualDeviceConfig, VirtualStorageConfig};

let device = MtpDevice::builder()
    .open_virtual(VirtualDeviceConfig {
        manufacturer: "Google".into(),
        model: "Virtual Pixel 9".into(),
        serial: "virtual-001".into(),
        storages: vec![VirtualStorageConfig {
            description: "Internal Storage".into(),
            capacity: 64 * 1024 * 1024 * 1024,
            backing_dir: PathBuf::from("/tmp/mtp-test"),
            read_only: false,
        }],
        watch_backing_dirs: true,
        ..Default::default()
    })
    .await?;
```

`VirtualDeviceConfig` implements `Default`, so set only the fields you care about and spread the rest. `storages` is
the one you always have to fill in: only you know which directory backs the storage, and opening a device with none
fails with "VirtualDeviceConfig requires at least one storage". Building configs this way also means a new field in a
future release won't break your test setup.

Everything for the virtual device lives in `mtp_rs::virtual_device` (the config types, the discovery registry, and the
fault-injection hooks). It's test support, so it's exempt from SemVer: expect to adjust your fixtures now and then when
you bump `mtp-rs`.

When `watch_backing_dirs` is `true`, the virtual device watches its backing directories for external changes (files
created or removed outside of MTP) and emits `ObjectAdded`/`ObjectRemoved` events, just like a real device would.
Set it to `false` in tests that don't need this for faster startup.

Downloads come out of `next_chunk` in pieces of at most 64 KiB, as they do over USB, so you can test that your code
keeps memory bounded per chunk.

### Discovery registry

You can also register virtual devices so they appear in `MtpDevice::list_devices()` and can be opened with
`open_by_location()` or `open_by_serial()`:

```rust
use mtp_rs::virtual_device::{register_virtual_device, unregister_virtual_device};

let info = register_virtual_device(&config);

// Now discoverable
let device = MtpDevice::builder().open_by_serial("virtual-001").await?;

// Clean up when done
unregister_virtual_device(info.location_id);
```

## API overview

The library has two layers:

### High-level API (`mtp::`)

This is what most people want. Friendly types, automatic session management, streaming.

- `MtpDevice` - Connect to devices, get info, list storages
- `Storage` - File operations (list, download, upload, delete, move, copy)
- `FileDownload`, `DownloadPacing` - Streaming downloads with progress
- `DeviceEvent` - Events from the device

### Low-level API (`ptp::`)

For when you need raw protocol access (for cameras or maybe debugging).

- `PtpDevice` - Raw device connection
- `PtpSession` - Manual session control, raw operations
- `OperationCode`, `ResponseCode` - Protocol constants, usable with `PtpSession::execute` for vendor operations

With this, you can copy stuff to/from cameras, but there are no other features like reading the battery level,
trigger capture, read supported formats/sizes, etc. This is intentional, didn't want to bloat the library with
camera-specific code because this is mainly for MTP and file transfer.

## Runtime compatibility

The library uses `futures` traits and is runtime-agnostic. It's tested with tokio but should work with async-std or any
other runtime.

We use `nusb` for USB access, which is also runtime-agnostic.

## Known limitations

| Limitation                | Details                                            |
|---------------------------|----------------------------------------------------|
| Files >4GB (size field)   | The wire `ObjectInfo::size` is u32 and caps at 4 GB; the library resolves the real size from the `ObjectSize` object property where the device supports it. Byte-range reads beyond 4 GB use the 64-bit partial read (tested end-to-end on Pixel 9 Pro XL with an 8 GB file). |
| Filename length           | Max 254 characters                                 |
| Non-empty folder delete   | Fails; delete contents first                       |
| One connection per device | Can't open the same device twice                   |
| Upload cancellation       | A partial object may remain on the device. `upload()` surfaces its handle via `UploadError::partial` so you can delete it; the library doesn't. A dropped windowed upload is the exception: nobody has its handle, so the next call deletes it. |
| Upload dates on Android   | On most phones a windowed upload ends up dated at its last write; held open keeps the date on a Pixel. A Galaxy S23 Ultra loses it either way, a Redmi Note 9 Pro keeps it either way. The default holds dated uploads open until the phone shows it drops dates, or that windows keep them ([#68](https://github.com/vdavid/mtp-rs/issues/68), [#62](https://github.com/vdavid/mtp-rs/issues/62)). |
| Recursive listing speed   | Manual traversal is slower (~1 request per folder) |

## Android weirdnesses

Android's MTP implementation has some quirks that this library handles automatically:

- **Behavior:** Recursive listing broken
    - **What happens:** `ObjectHandle::ALL` returns incomplete results (folders only, no files)
    - **How we handle it:** Auto-detected; uses manual folder traversal instead. Although, note that it takes a lot more
      time! Like, if the device supported this, it'd be pretty fast, while with the workaround, in the tests it took
      9 minutes to list ~20k files in ~2k folders.
- **Behavior:** Strict about how you name the storage root when creating
    - **What happens:** Android maps only `0xFFFFFFFF` to the storage root when you create a file or folder there, and
      answers anything else with `InvalidObjectHandle`
    - **How we handle it:** We send the value the MTP spec asks for, so `parent = None` creates in the root
- **Behavior:** Large responses span transfers
    - **What happens:** Data >64KB comes in multiple USB transfers
    - **How we handle it:** Automatically reassembled before parsing
- **Behavior:** Composite USB devices
    - **What happens:** Most phones report as USB class 0 (composite)
    - **How we handle it:** We inspect interfaces to find MTP

The library detects Android devices via the `"android.com"` vendor extension and applies appropriate handling
automatically.
You generally don't need to worry about these details.

**Tip**: An Android root holds only directories by convention (`DCIM`, `Download`, `Pictures`, …), so uploading into one
of them keeps your files where the phone's own apps will look for them:

```rust
// Find the Download folder
let objects = storage.list_objects(None).await?;
let download = objects.iter().find(|o| o.filename == "Download").unwrap();

// Upload into Download
storage.upload(Some(download.handle), file_info, data).await?;
```

## Tested devices

"Full support" really means "Full support, except for general Android quirks listed above".

| Device                                                                                                             | Android | Notes                                                                                                         |
|--------------------------------------------------------------------------------------------------------------------|---------|---------------------------------------------------------------------------------------------------------------|
| Google Pixel 9 Pro XL                                                                                              | 17      | Full support                                                                                                  |
| [Google Pixel 8 Pro](https://github.com/vdavid/mtp-rs/issues/6#issuecomment-5651477534)                            | 17      | Full support                                                                                                  |
| [Xiaomi POCO X7 Pro](https://github.com/vdavid/mtp-rs/pull/41#issuecomment-6326777344) (HyperOS 3.0)              | 16      | Full support on Linux and on Windows                                                                          |
| [Xiaomi POCO X6 Pro 5G](https://github.com/vdavid/mtp-rs/issues/43#issuecomment-6366541180) (HyperOS 3.0)         | 16      | Full support on Linux and on Windows; refuses the USB cancel request, handled since 0.34.2                    |
| Samsung Galaxy S23 Ultra (SM-S918B)                                                                                | 14      | No root listing                                                                                               |
| [Samsung Galaxy S23 and S23+](https://github.com/vdavid/mtp-rs/issues/6#issuecomment-5653736162)                   | 16      | Used by [Android Bridge](https://android-bridge.com/); integration suite not run                              |
| [Samsung Galaxy A56 (SM-A566B)](https://github.com/vdavid/mtp-rs/issues/43#issuecomment-6399998409) | ? | Full support on Linux and on Windows; a USB cancel on Linux wedges it, the automatic reset recovers it |
| [Samsung Galaxy A57 (SM-A576B)](https://github.com/vdavid/mtp-rs/issues/43#issuecomment-6399998409) | ? | Full support on Linux and on Windows; a USB cancel on Linux wedges it, and repeated cancels can need a replug |
| [Samsung Galaxy Tab S11 5G (SM-X736B)](https://github.com/vdavid/mtp-rs/issues/43#issuecomment-6399998409) (One UI 8.5) | 16 | Full support on Linux and on Windows; a USB cancel on Linux can wedge it, the automatic reset recovers it |
| [Amazon Kindle Paperwhite 12th Generation (2024)](https://github.com/vdavid/mtp-rs/pull/2#issuecomment-4264713119) | -       | Full support                                                                                                  |
| [Fairphone 5](https://github.com/vdavid/mtp-rs/issues/6#issuecomment-4234861708) (e/OS 3.0.4, LineageOS-derived)   | 13      | Full support                                                                                                  |
| [Garmin Forerunner 955](https://github.com/vdavid/mtp-rs/pull/10)                                                  | -       | Read-only integration suite passes; uploads need split headers (applied automatically)                        |
| Garmin Venu 2/2S                                                                                                   | -       | Detected via `MTP` interface string (no standard MTP class)                                                   |
| [Panasonic Lumix DMC-TZ61](https://github.com/vdavid/mtp-rs/issues/12)                                             | -       | Read-only PTP camera; reads, streaming download, cancel, and reset all work, writes unsupported by the device |
| [Montblanc Digital Paper e-Ink](https://github.com/vdavid/mtp-rs/issues/6#issuecomment-5795262094)               | -       | Android-based; CLI works on macOS (suite not run). Device only ingests files newly written to its import folder |

**Samsung quirk**: Samsung devices return `InvalidObjectHandle` when listing the root folder with handle 0.
The library automatically detects this and falls back to recursive listing with filtering. This is transparent to users.

We welcome reports of other tested devices! Please open an issue or PR with your device model, Android version,
and any issues encountered.

## Benchmarks

Medians from release builds, 5 warmup + 10 measured runs per row. Throughput depends on the host as well as the phone,
so each block names both. Raw results, the exact commands, and notes are linked under each one.

### Google Pixel 9 Pro XL, Apple M1 Max

Android 17, USB 3.2 Gen 1 (5 Gbit/s), macOS 27.0.1, mtp-rs 0.38.1 at `8df56d4`, against libmtp 1.1.23, 2026-11-12.
[Results](../../benchmarks/mtp-rs-vs-libmtp/results/2026-11-12-pixel-9-pro-xl-m1-max/).

| Operation  | Size   | mtp-rs  | libmtp  | Speedup   |
|------------|--------|---------|---------|-----------|
| download   | 1 MB   | 24.0ms  | 25.3ms  | 1.05x     |
| download   | 10 MB  | 84.3ms  | 89.7ms  | 1.06x     |
| download   | 100 MB | 679.0ms | 836.9ms | **1.23x** |
| download   | 1 GB   | 5.967s  | 7.977s  | **1.34x** |
| upload     | 1 MB   | 82.9ms  | 71.6ms  | 0.86x     |
| upload     | 10 MB  | 151.2ms | 153.2ms | 1.01x     |
| upload     | 100 MB | 485.0ms | 851.3ms | **1.76x** |
| upload     | 1 GB   | 4.203s  | 7.531s  | **1.79x** |
| list_files | -      | 23.8ms  | 33.9ms  | **1.42x** |

At 1 GB that's 168 MB/s down and 238 MB/s up for mtp-rs, against 125 and 133 MB/s for libmtp. The mtp-rs uploads
carry no date, so they went in windows (see [Upload a file](#upload-a-file)).

Paced downloads keep the phone usable during a big copy. Listing the storage root halfway through a 4 GB download
(7 runs):

| Download                 | Download time | Listing waited |
|--------------------------|---------------|----------------|
| held open                | 24.0s         | 12.1s          |
| default (~2 s windows)   | 24.6s         | 0.78s          |
| fixed 32 MiB windows     | 25.0s         | 0.11s          |
| fixed 8 MiB windows      | 33.4s         | 0.06s          |

The default costs 2.4% of the download's time and cuts the listing's wait from 12 s to under a second.

### Google Pixel 9 Pro XL, Dell Latitude 3420 (Windows)

Android 17, USB 3.2 Gen 1 (5 Gbit/s), Windows 11 Pro 25H2, Intel Core i3-1115G4, mtp-rs 0.38.1 at `d3d2e97` through the
Windows MTP driver (WPD), 2026-11-12. [Results](../../benchmarks/mtp-rs-vs-libmtp/results/2026-11-12-pixel-9-pro-xl-latitude-3420-windows/).

| Operation  | Size   | mtp-rs  |
|------------|--------|---------|
| download   | 1 MB   | 22.3ms  |
| download   | 10 MB  | 93.1ms  |
| download   | 100 MB | 705.4ms |
| download   | 1 GB   | 6.521s  |
| upload     | 1 MB   | 70.8ms  |
| upload     | 10 MB  | 126.3ms |
| upload     | 100 MB | 567.3ms |
| upload     | 1 GB   | 4.760s  |
| list_files | -      | 4.0ms   |

At 1 GB that's 153 MB/s down and 210 MB/s up. There's no libmtp column: libmtp doesn't run on Windows. This doesn't
compare row for row with the Mac block: it's a different host, uploads go out in one piece (WPD has no windowed
uploads), and the driver answers the listing from its own cache.

Listing the storage root halfway through a 4 GB download (7 runs):

| Download                 | Download time | Listing waited |
|--------------------------|---------------|----------------|
| held open                | 24.7s         | 12.1s          |
| default (~2 s windows)   | 28.0s         | 1.22s          |
| fixed 32 MiB windows     | 29.8s         | 0.10s          |
| fixed 8 MiB windows      | 35.7s         | 0.04s          |

Pacing costs more on Windows: the default adds 13% to the download's time here, and cuts the listing's wait from 12 s
to about a second. With a folder listing, a 4.8 MB photo, and its thumbnail read between every window, a 1 GiB file
took 9.2 s, against 6.2 s held open with nothing else going on.

### Folder listings

Big folders list in a fraction of a second. When a device supports `GetObjectPropList` (modern Android does), mtp-rs asks
for each property of a whole folder in one request, instead of describing every file in a request of its own (which
makes Android open every photo to read its EXIF data):

| Device                | Folder      | Files | One request per file | mtp-rs now | Speedup   |
|-----------------------|-------------|-------|----------------------|------------|-----------|
| Samsung Galaxy S23 Ultra | Camera      | 3,248 | 5.5s                 | 0.40s      | **13.7x** |
| Samsung Galaxy S23 Ultra | Screenshots | 1,916 | 2.6s                 | 0.18s      | **14.2x** |
| Google Pixel 9 Pro XL | Camera      | 274   | 2.8s                 | 0.24s      | **12.0x** |
| Google Pixel 9 Pro XL | Screenshots | 726   | 0.92s                | 0.18s      | **5.1x**  |

The "one request per file" column was timed with the folder already scanned by the phone, so a first visit gains even
more. Check your own device with `cargo run --release -p mtp-rs --example list_speed -- DCIM/Camera`.

The benchmark tool is included in the repo. [Run it yourself](../../benchmarks/mtp-rs-vs-libmtp/) with
`cargo run --release -p mtp-bench -- --warmup 5 --runs 10`.

## Comparison with other libraries

### vs libmtp / libmtp-rs

[libmtp](https://github.com/libmtp/libmtp/) is 20+ years old, battle-tested, and very comprehensive.
[libmtp-rs](https://github.com/quebin31/libmtp-rs) provides a Rust interface to it. But:

- `libmtp` is a C library with all the FFI pain that entails
- It has a massive device quirks database for hardware from 2006
- The API is synchronous and callback-heavy
- It pulls in `libusb`, `libudev`, and other system dependencies

In contrast, `mtp-rs` targets modern Android devices that all behave the same way. If you need to support a weird
MP3 player from 2008, use libmtp. If you're building a modern Android sync tool, mtp-rs is a better fit.

### vs existing Rust PTP crates

[ptp](https://crates.io/crates/ptp) and [libptp](https://crates.io/crates/libptp) both use
[libusb](https://github.com/libusb/libusb) v0.3 for USB access, which is a C dependency.

`mtp-rs` uses [nusb](https://crates.io/crates/nusb) instead, which is pure Rust.

Note that `libptp` is much more mature, though!

### vs winmtp

[winmtp](https://crates.io/crates/winmtp) wraps the Windows WPD COM API and is Windows-only. `mtp-rs`
runs on Linux, macOS, and Windows behind one cross-platform API — raw USB on Linux/macOS, and the same
WPD COM stack winmtp uses on Windows.

## Built with mtp-rs

- [Android Bridge](https://android-bridge.com/): a macOS app for moving files to and from an Android phone, with
  drag-and-drop, SHA-256 copy verification, and resumable moves.
- [Cmdr](https://getcmdr.com): an AI-native file manager that browses MTP devices alongside local folders.
- [EyeCanSee](https://github.com/IoSonoPiero/eyecansee): an image and video viewer and manager for Linux and
  Windows that browses, copies, and converts photos and videos on Android phones, disks, and servers.
- [mtp-mount](https://github.com/vdavid/mtp-mount): mounts a phone or camera as a normal folder over FUSE, writes
  included, so `cp` and `rsync` onto the device work.

Built something on `mtp-rs`? Open an issue and I'll add it.

## Implementation notes

- I used Opus 4.5 extensively for this implementation. I know it's controversial these days, but the bottom line to me
  is that the implementation WORKS, it has a bunch of integration tests which pass, and hey, I can use it to copy data
  to/from my phone and other phones and I can display async progress and I don't need to rely on C libraries. So no
  hate,
  please. If you dislike or distrust AI-gen code, use the alternatives listed above (if you can live with the libmtp
  dependency), handcraft your own Rust implementation, or fork this repo and add your human thing and use it.
  PRs are also welcome.
- For the protocol spec, I tried to use
  usb.org's [Media Transfer Protocol v.1.1 Spec](https://www.usb.org/document-library/media-transfer-protocol-v11-spec-and-mtp-v11-adopters-agreement),
  but it was a pain to get AI agents to work from it, so I've converted it to Markdown. You can find it
  here: https://github.com/vdavid/mtp-v1_1-spec-md

## Contributing

See [CONTRIBUTING.md](../../CONTRIBUTING.md) for guidelines.

## License

MIT OR Apache-2.0, at your option.
