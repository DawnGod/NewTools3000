# Download engine

## Scope

The first engine increment supports ordinary HTTP and HTTPS file downloads. It intentionally does not include BitTorrent, magnet/eD2K, HLS/DASH, browser integration, or a remote service.

## Data and lifecycle

- Queue metadata is stored in a local SQLite database.
- A task records its source URL, sanitized display filename, final destination, byte counters, status, and last error.
- Download bytes are streamed to a task-specific hidden partial file in the destination directory.
- Cancellation is checked between reads. The partial file is flushed and synced, and the task becomes paused without losing received bytes.
- When resuming, the engine sends an HTTP Range request. If the server does not honor the range and returns a normal successful response, the partial file is truncated and the response restarts from byte zero.
- A successful transfer is finalized only when the byte count matches Content-Length when the server supplies it.
- Existing destination files are never intentionally overwritten. Names are made unique when a task is queued, and finalization checks the destination again.

## Security and reliability

- Only absolute HTTP and HTTPS URLs are accepted.
- Redirect count, connection timeout, request timeout, and read buffer size are bounded.
- A global aggregate byte-rate cap can be configured. All concurrent tasks spawned from the same manager share one bandwidth budget; the limiter waits in short cancellation-aware intervals and keeps the partial file resumable when paused.
- Progress callbacks include measured throughput and estimated remaining seconds when the server supplies a total size.
- URL path filenames are treated as untrusted input and stripped of path separators, control characters, and platform-reserved characters.
- The caller chooses an existing destination directory; the engine does not write arbitrary paths supplied by the server.
- The engine has no GUI dependency. `spawn_download` bridges execution to `CoreRuntime`, forwarding progress and cancellation through the shared task event stream. Callers own queue scheduling and concurrency.

## Current boundary

Implemented in the first increment: persistent task records, queue insertion/listing/deletion, single-task streaming, resumable partial files, progress callbacks, cancellation, failure recording, and safe destination naming.

The GPUI page supports adding a URL copied to the clipboard, choosing a destination folder, listing tasks, starting/resuming, pausing, deleting task records, configuring per-task connection count, and showing desktop notifications for completed or failed downloads when system notifications are enabled. The CLI also exposes add/list/run commands.

Implemented in the current increment: persisted global speed-limit preference (unlimited / 512 / 1024 / 2048 / 4096 KiB/s), aggregate rate limiting shared across concurrent tasks, measured throughput and ETA progress fields. The setting applies to all tasks sharing the manager, including already-running tasks.

Implemented in the segmented-transfer increment: HTTP byte-range probing, four parallel workers by default (configurable as 2, 4, 8, or 16 in the application settings), and a dynamic chunk queue with up to four durable work items per worker. Workers claim the next available byte range as soon as they finish a chunk, so faster connections automatically take more work instead of waiting for the slowest fixed segment. Each chunk is stored independently and resumes from its saved byte offset after restart. ETag/Last-Modified validation with If-Range, strict Content-Range validation, ordered merge, three-attempt retry for failed ranges, and fallback to the single-stream path when range support or a strong resource validator is unavailable. `Content-Disposition` filenames support quoted `filename` and UTF-8 RFC 5987 `filename*`; names are sanitized and resolved before the first transfer. All segment workers reserve bytes from the same manager-wide limiter, so parallelism does not multiply the configured bandwidth cap. The background CoreRuntime task now uses this engine by default.

Multi-task scheduling remains in the GPUI layer, with a persisted user-configurable limit of one to eight simultaneous tasks. Desktop completion/failure notifications are dispatched through the platform notification backend and respect the system-notification preference.

The current implementation must be treated as an engine foundation, not as a completed user-facing download manager.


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
