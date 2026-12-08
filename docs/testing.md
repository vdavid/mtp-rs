# Testing

Every test layer and how to run it. Read this before adding or changing tests. Virtual-device config knobs and fixtures: `crates/mtp-rs/src/transport/virtual_device/DETAILS.md`.

> **Debugging against real hardware? Read [docs/debugging.md](docs/debugging.md) first.**
> It's the debugging hub: how to keep macOS's `ptpcamerad` off the interface (run
> the blocker yourself), recover a wedged device (quiet spaced reopens first,
> `mtp-rs reset` last: on Android the reset can break MTP until a replug), fail
> fast with `MTP_TEST_TIMEOUT_SECS=2`, and the Android gotchas. Only needed when a
> physical device is involved.

- **Unit**: `cargo test --workspace` (uses mock transport)
- **Fuzz**: `crates/mtp-rs/fuzz/`, one cargo-fuzz target per device-facing parser, run weekly by `.github/workflows/fuzz.yml`. The proptest `fuzz_*` tests stay as the quick in-suite version. See `crates/mtp-rs/fuzz/CLAUDE.md`.
- **Filesystem-watcher tests run in their own pass** (`just test` does this for you: everything else, then `fs_watcher` with `--test-threads=1`). They wait on real OS filesystem-event delivery, so inside the ~400-test parallel pool a loaded machine starves them past their poll budget and they fail as a group while passing every time alone. Don't fold them back in, and don't "fix" a flake there by inflating the timeout. Each one also calls `wait_for_watcher_ready` first, which writes a probe file and waits for the watcher to report it: `notify` arms its stream on a background thread, so a write issued straight after `open_virtual` can land before anything is listening. The probe file is deliberately left in place, since deleting it queues a late `ObjectRemoved` that lands after the drain and steals the next test's first event.
- **Integration**: `cargo test -p mtp-rs --test integration -- --ignored --nocapture` (needs device). Destructive tests pick a writable root folder from a priority list (Android `Download`, Garmin `Music`, Kindle `documents`, etc.); set `MTP_TEST_FOLDER=Name` to override, or a path (`Download/mtprs-test`) to keep a destructive run in a folder of its own. No match on a writable storage fails the test and names the root's folders, since a skip counts as a pass and a run of them once hid that the suite had opened the wrong device (#93). A timeout or missing device skips a test only until the device has answered once in the run; after that it fails, so a wedge mid-run can't pass as a row of skips (#43). See `crates/mtp-rs/tests/integration.rs` header for full details. To compare the two listing paths on a real device (read-only, prints timings): `MTP_TEST_LIST_FOLDER=/DCIM/Camera cargo test -p mtp-rs --test integration prop_list -- --ignored --nocapture`, or `cargo run --release -p mtp-rs --example list_speed -- DCIM/Camera`.
- **CLI**: `cargo test -p mtp-rs-cli --features virtual-device` (runs the built binary against a virtual device). The binary shapes that device from `__MTP_RS_TEST_VIRTUAL_*` env vars (`register_test_virtual_device` in `crates/mtp-rs-cli/src/main.rs`): unreadable objects, and the device's clock (`UTC_OFFSET_MINUTES`, `DATES_INCLUDE_OFFSET`). Date tests set the host zone with `TZ`, which the CLI honors on every OS (through `jiff`). The CLI's date rules (how `ls` prints a date, which zone `get` reads a zoneless one in, why `put` sends UTC) live in `crates/mtp-rs-cli/src/cli/dates.rs`.
- **Property**: `cargo test --workspace --all-features` (proptest fuzzing)
- **Stable API**: `tests/stable_api.rs` builds and reads the stable types from outside the crate, with no features
- **Windows from a Mac**: `cargo clippy --target x86_64-pc-windows-msvc -p mtp-rs --all-targets --all-features -- -D warnings` type-checks the WPD backend locally, which CI otherwise only does on push
