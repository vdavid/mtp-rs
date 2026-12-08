# ptp::session: transactions over a `Transport`

`PtpSession` runs command → (data) → response transactions, one at a time, under `OperationLock`.

Module map: `mod.rs` (execute paths, `ContainerReader`, `TransactionScope`, recovery, open), `operations.rs` / `properties.rs` (typed operations), `streaming.rs` (`ReceiveStream`, streaming send), `lock.rs` (`OperationLock`, `CallGuard`, letting waiting calls in).

## Must-knows

- **Every operation is armed by a `TransactionScope`** across its command → response cycle. Any exit that isn't a clean completion flags recovery, and the next operation calls `recover_if_needed()` first. Recovery is lazy because `Drop` can't run async work in a runtime-agnostic crate.
- **Accumulate data containers until `total_length`**: devices split a header and payload across bulk transfers (Garmin). Use `ContainerReader`; don't copy the loop. It skips exactly one empty read, after a read that filled the buffer.
- **`ReceiveStream` must not accumulate**: it hands out about one 64 KiB read at a time. An object's data container is the whole object.
- **A reply with an earlier transaction ID is skipped** (at most `MAX_STALE_REPLIES`), a later one is a desync error, and `CloseSession` never skips.
- **`SendObjectInfo` and `SendObject` go out under one lock hold** (`send_object_with_info`). Android forgets a pending `SendObjectInfo` on any other command, and the refusal wedged a Pixel until a replug.
- **Long answers on Android are owed, never drained away**: a dropped copy, move, delete, or upload answer is read by the next operation (`await_owed_answer`). Past a deadline: `NoAnswer` / `NoAnswerAfterData`, never `Timeout`.
- **Don't wrap the upload answer wait in a timeout of your own**: it cuts off a device that's still storing the file.
- **Never answer a bad open with the SIC device reset**: `send_open_session` drains a dead process's leftover data, or re-sends after a dead upload's refusal. The reset kills a Pixel's MTP until a replug.
- **A paced transfer's wait between windows needs the quiet wait in `lock.rs`**, not a yield (`mtp/DETAILS.md` § Paced downloads).

Desync self-healing, long answers, and the multi-transfer receive convention: `DETAILS.md`. Upload rules: `docs/uploads.md`. Read them before any non-trivial work here: editing, planning, reorganizing, or advising.
