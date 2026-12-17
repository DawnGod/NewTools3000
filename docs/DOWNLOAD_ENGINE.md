# Download engine

## Scope

The first engine increment supports ordinary HTTP and HTTPS file downloads. It intentionally does not include BitTorrent, magnet/eD2K, HLS/DASH, browser integration, or a remote service.

## Data and lifecycle

- Queue metadata is stored in a local SQLite database. Running tasks hold a 120-second renewable lease; opening another manager only recovers `downloading` rows whose lease is absent or expired. Single-stream reads renew between bounded reads, and the segmented coordinator renews while workers run, preventing a second manager from treating an active transfer as a crashed task.
- A task records its source URL, sanitized display filename, final destination, byte counters, status, and last error.
- Download bytes are streamed to a task-specific hidden partial file in the destination directory.
- Cancellation is checked before task claim, before and after HTTP probes, between response reads, during retry backoff, and throughout segmented merge/finalization. Workers are signaled together and joined before the task is marked paused; merge copying also polls cancellation between bounded buffer reads and discards its temporary output while preserving the prior partial. The partial files are flushed and synced, preserving received bytes. A currently blocked synchronous socket read cannot be interrupted by the cancellation flag; it is released when the configured HTTP request timeout expires (up to 60 seconds).
- Single-stream resume appends existing bytes only when a persisted strong ETag or strong Last-Modified validator is available, and sends it with `If-Range`. Without a strong validator, the engine safely restarts from byte zero. If a changed resource causes the server to return a full response, the old partial is truncated; a mismatched validator on a partial response is rejected before appending.
- A successful transfer is finalized only when the byte count matches Content-Length when the server supplies it. Both single-stream and segmented paths reject malformed or duplicate Content-Length headers; segmented responses must also match the remaining requested range.
- Existing destination files are never overwritten. Names are made unique when a task is queued, and finalization uses an atomic no-clobber hard link where supported (with a create-new copy fallback). A durable finalization marker lets startup distinguish an installed file from an interrupted pre-install attempt and recover the task state without discarding partial data.

## Security and reliability

- Only absolute HTTP and HTTPS URLs are accepted.
- Redirect count, connection timeout, per-read stall timeout, and read buffer size are bounded. There is no fixed total-transfer timeout, so large downloads may run longer than 60 seconds while data continues to arrive.
- A global aggregate byte-rate cap can be configured. All concurrent tasks spawned from the same manager share one bandwidth budget; the limiter waits in short cancellation-aware intervals and keeps the partial file resumable when paused.
- Progress callbacks include measured throughput and estimated remaining seconds when the server supplies a total size.
- URL path and `Content-Disposition` filenames are treated as untrusted input and stripped of path separators, control characters, and platform-reserved characters. Windows trailing dots/spaces are removed, reserved device basenames (including superscript-digit COM/LPT variants) are prefixed, and truncation is applied before the final portability check.
- The caller chooses an existing destination directory; the engine does not write arbitrary paths supplied by the server.
- Destination reservations compare Unicode NFKC-normalized, case-folded paths to avoid collisions across canonical/compatibility Unicode forms and common case-insensitive filesystems; exhausted unique-name candidates return an error rather than an unreserved fallback.
- Segmented responses must match the requested `Content-Range`; a supplied `Content-Length` must be a valid unsigned integer equal to the remaining requested range. Streaming writes are capped at the requested range length even when the server uses chunked transfer encoding.
- Startup artifact cleanup skips tasks with a live download lease, so a second manager cannot remove an active `.merge` staging file. Expired tasks are first returned to `paused`, after which interrupted merge staging can be discarded and the durable backup/partial recovery path remains available.
- Segment merging is staged in a synced temporary file. A pre-existing partial is preserved through replacement, and a merge backup is recovered on the next attempt after an interrupted replacement. Merge or finalization failures leave the task paused with its partial data available for retry instead of leaving a stale `downloading` state.
- The engine has no GUI dependency. `spawn_download` bridges execution to `CoreRuntime`, forwarding progress and cancellation through the shared task event stream. Callers own queue scheduling and concurrency.

## Current boundary

Implemented in the first increment: persistent task records, queue insertion/listing/deletion, single-task streaming, resumable partial files, progress callbacks, cancellation, failure recording, and safe destination naming.

The GPUI page supports adding a URL copied to the clipboard, choosing a destination folder, listing tasks, starting/resuming, pausing, deleting tasks, configuring per-task connection count, configuring the concurrent task limit, and showing desktop notifications for completed or failed downloads when system notifications are enabled. Deleting an active task first cancels and waits for its worker before removing its database row and partial data. The CLI exposes add/list/show/run/remove commands.

Implemented in the current increment: persisted global speed-limit preference (unlimited / 512 / 1024 / 2048 / 4096 KiB/s), aggregate rate limiting shared across concurrent tasks, measured throughput and ETA progress fields. The setting applies to all tasks sharing the manager, including already-running tasks.

Implemented in the segmented-transfer increment: HTTP byte-range probing, four parallel workers by default (configurable as 2, 4, 8, or 16 in the application settings), and a dynamic chunk queue with up to four durable work items per worker. Workers claim the next available byte range as soon as they finish a chunk, so faster connections automatically take more work instead of waiting for the slowest fixed segment. Each chunk is stored independently and resumes from its saved byte offset after restart. Strong ETag validation with If-Range, or strong Last-Modified validation only when a valid server Date proves the modification time is at least 60 seconds older; ambiguous/duplicate validators are rejected. The engine also applies strict Content-Range validation, ordered merge, three-attempt retry for failed ranges, and falls back to the single-stream path when range support or a strong resource validator is unavailable. `Content-Disposition` filenames support quoted `filename` and UTF-8 RFC 5987 `filename*`; names are sanitized and resolved before the first transfer. All segment workers reserve bytes from the same manager-wide limiter, so parallelism does not multiply the configured bandwidth cap. The background CoreRuntime task now uses this engine by default.

Multi-task scheduling remains in the GPUI layer, with a persisted user-configurable limit of one to eight simultaneous tasks. Desktop completion/failure notifications are dispatched through the platform notification backend and respect the system-notification preference.

Within the deliberately limited HTTP/HTTPS scope, the download engine and its GPUI/CLI management workflows are implemented. Remaining work is verification and cross-platform acceptance, not an unfinished core transfer path. BitTorrent, magnet/eD2K, HLS/DASH, browser integration, remote devices, and cloud accounts remain explicitly out of scope.


## CLI task inspection and removal

The local CLI supports:

- `download add <url> <directory>`: enqueue an HTTP/HTTPS task.
- `download list`: list up to 500 persisted tasks.
- `download show <id>`: inspect URL, destination, state, byte progress, creation time, and the last error.
- `download run <id> [2|4|8|16]`: run or resume using the selected segmented-download worker count (defaults to four).
- `download remove <id>`: remove the task and its partial/segment data.
- `download remove <id> --keep-partial`: remove the database task but leave partial files for manual recovery; they can no longer be resumed through the task queue.

The default removes orphan-prone partial data together with the task. Keeping partial files is an explicit opt-in.


The GPUI delete action also handles active transfers: it requests cancellation first, waits for the worker's terminal event, then removes the paused task and its partial data. A running task is never deleted out from under its worker.


### Worker lease fencing

Each successful task claim atomically increments `lease_generation`. The worker retains that generation for its lifetime. Lease renewal, progress persistence, and every worker-owned state transition are conditional on both the task ID and generation. Segmented workers also verify the active lease before opening a chunk and immediately before writing each received buffer, so a resumed stale worker cannot continue appending to a chunk after another manager takes ownership. The coordinator treats a failed generation-guarded progress update as ownership loss and stops all workers. The merge phase continues checking the lease and renews it periodically; losing ownership cancels the merge and prevents the old worker from committing a task state. Both merge-backup recovery (removing an obsolete backup or restoring the previous partial) and final partial-file replacement are performed while holding a SQLite immediate transaction after rechecking the lease, preventing another manager from claiming a new generation between the ownership check and filesystem mutation. Single-stream and segmented final destination installation use the same lease-checked transaction around the no-clobber filesystem install. Segmented progress commits also require an unexpired lease, not merely a matching generation. Segment artifacts are deleted only after the Completed state has been committed. If a lease expires and another manager claims the task, the new generation fences the previous worker: its lease checks, renewals, progress commits, and state commits are rejected. Existing databases are migrated in place with generation zero for legacy rows. Startup finalization recovery remains a separate administrative transition because it runs only after lease-expiry recovery has made the task unowned.
