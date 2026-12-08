# transport: USB abstraction

The `Transport` trait (`mod.rs`) and its implementations: `nusb.rs` (real USB), `mock.rs` (unit tests), `virtual_device/` (filesystem-backed, feature-gated). Private unless `unstable-raw`, the only place `nusb` types appear in a public signature.

## Must-knows

- **Blocking nusb calls (`clear_halt`, `claim_interface`, `set_configuration`, `open`, `list_devices`) go through `blocking()`, never `.await`.** `.await` compiles and then panics on real hardware without a runtime feature; mock and virtual tests never hit it. `control_in` / `control_out` are truly async and stay `.await`.
- **Classify a `TransferError` with `is_disconnect`**, never by matching `TransferError::Disconnected`: macOS reports a pulled cable as two unmapped IOKit codes (#53).
- **Android gets no CLASS_CANCEL** (`set_drain_on_cancel`): a cancel drains the rest of the object instead. CLASS_CANCEL races `MtpServer`'s `io_cancel` and kills the server about one cancel in 10 (#54). Cameras keep it (#12).
- **Order of a cancel: drain first (immediately), then poll `GET_DEVICE_STATUS`.** Any delay before the drain wedges Android; skipping the poll leaves SIC cameras dead.
- **Drain the interrupt pipe with `try_lock`**: a consumer's `next_event` may hold it, and waiting hung every cancel (#79).
- **Recognize the closing Response only as a short read whose length field matches** (`is_response_container`): file data contains `03 00` by chance.
- **A refused (STALL) or timed-out CLASS_CANCEL still drains**, then the status poll decides. A detected wedge sends `DEVICE_RESET` and returns `Error::DeviceReset`; reopening is the caller's job, quiet and spaced.
- **The SIC reset is a last resort on Android**: it can break MTP until a replug. Keep the automatic one in `cancel_transfer` (it fires only after a detected wedge).
- **Every bulk OUT wait is async**, and a ZLP follows every non-empty bulk OUT transfer that's a multiple of `max_packet_size`, in `send_bulk` and `send_bulk_streaming` alike (devices hang otherwise, #85).
- **`end_send_phase` sends a ZLP only on Android**: no camera has been tried.

Transfer cancellation, stall recovery and reset, and streaming bulk OUT: `DETAILS.md`. Read it before any non-trivial work here: editing, planning, reorganizing, or advising.
