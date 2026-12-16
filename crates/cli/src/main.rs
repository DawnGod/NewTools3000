use anyhow::{Context, Result, bail};
use newtools_search::{SearchOptions, search_files};
use newtools_download::{DownloadManager, DownloadStatus, SegmentDownloadOptions};
use newtools_ocr::{OcrModelFiles, OcrOptions, evaluate_dataset_with_options, load_evaluation_dataset};
use std::fs::OpenOptions;\nuse std::path::{Path, PathBuf};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("search") => {
            let query = args.collect::<Vec<_>>().join(" ");
            if query.trim().is_empty() {
                bail!("Usage: newtools3000-cli search <query>");
            }
            let summary = search_files(&query, &SearchOptions::user_locations(), || false)?;
            for item in summary.results {
                println!("{}\t{}", if item.is_directory { "DIR" } else { "FILE" }, item.path.display());
            }
            eprintln!("scanned={} skipped={} truncated={}", summary.scanned_entries, summary.skipped_errors, summary.truncated);
        }
        Some("mcp") => run_mcp()?,
        Some("download") => run_download(args.collect())?,
        Some("ocr") => run_ocr(args.collect())?,
        _ => {
            eprintln!("NewTools3000 local CLI\n\nCommands:\n  search <query>  Search files under your home directory\n  download add <url> <directory>  Queue an HTTP/HTTPS download
  download list                   List persisted downloads
  download show <id>              Show one download record
  download run <id> [connections] Run or resume one download (2/4/8/16 connections)
  download remove <id> [--keep-partial] Remove a task; optionally keep partial data
  ocr validate <dataset.json>                           Validate a local OCR dataset\n  ocr evaluate <model-dir> <dataset.json> [report.json] [--options options.json]  Evaluate an offline OCR corpus\n  mcp                             Start the local stdio MCP server");
        }
    }
    Ok(())
}


fn download_database_path() -> Result<PathBuf> {
    let root = dirs::data_local_dir().ok_or_else(|| anyhow::anyhow!("Unable to locate the local data directory"))?;
    Ok(root.join("NewTools3000").join("downloads.db"))
}

fn parse_connection_count(value: Option<&str>) -> Result<usize> {
    let connections = value.map(str::parse::<usize>).transpose()?.unwrap_or(4);
    if !matches!(connections, 2 | 4 | 8 | 16) {
        bail!("Connection count must be one of: 2, 4, 8, 16");
    }
    Ok(connections)
}

fn run_download(args: Vec<String>) -> Result<()> {
    let manager = DownloadManager::open(download_database_path()?)?;
    match args.first().map(String::as_str) {
        Some("add") if args.len() == 3 => {
            let record = manager.enqueue(&args[1], PathBuf::from(&args[2]))?;
            println!("Queued #{} {} -> {}", record.id, record.url, record.destination.display());
        }
        Some("list") if args.len() == 1 => {
            for record in manager.list(500)? {
                println!("#{}\t{:?}\t{} / {}\t{}", record.id, record.status, record.downloaded_bytes,
                    record.total_bytes.map(|v| v.to_string()).unwrap_or_else(|| "?".into()), record.destination.display());
                if let Some(error) = record.error { eprintln!("  {error}"); }
            }
        }
        Some("show") if args.len() == 2 => {
            let id = args[1].parse::<i64>()?;
            let record = manager.get(id)?.ok_or_else(|| anyhow::anyhow!("Download task #{id} does not exist"))?;
            println!("ID: {}", record.id);
            println!("Status: {:?}", record.status);
            println!("URL: {}", record.url);
            println!("File name: {}", record.file_name);
            println!("Destination: {}", record.destination.display());
            println!("Progress: {} / {} bytes", record.downloaded_bytes,
                record.total_bytes.map(|value| value.to_string()).unwrap_or_else(|| "?".to_owned()));
            println!("Created at (Unix): {}", record.created_at);
            if let Some(error) = record.error { println!("Error: {error}"); }
        }
        Some("remove") if (2..=3).contains(&args.len()) => {
            let id = args[1].parse::<i64>()?;
            let keep_partial = match args.get(2).map(String::as_str) {
                None => false,
                Some("--keep-partial") => true,
                Some(other) => bail!("Unknown remove option: {other}"),
            };
            if manager.delete(id, !keep_partial)? {
                println!("Removed download task #{id}{}", if keep_partial { "; partial data was preserved for manual recovery" } else { " and its partial data" });
            } else {
                println!("Download task #{id} does not exist");
            }
        }
        Some("run") if (2..=3).contains(&args.len()) => {
            let id = args[1].parse::<i64>()?;
            let connections = parse_connection_count(args.get(2).map(String::as_str))?;
            let record = manager.run_segmented(id, SegmentDownloadOptions { connections }, || false, |progress| {
                let total = progress.total_bytes.map(|v| v.to_string()).unwrap_or_else(|| "?".into());
                eprint!("\r#{} {} / {} bytes", id, progress.downloaded_bytes, total);
            })?;
            eprintln!();
            if record.status == DownloadStatus::Completed { println!("Completed: {}", record.destination.display()); }
            else { println!("Status: {:?}", record.status); }
        }
        _ => bail!("Usage: newtools3000-cli download add <url> <directory> | list | show <id> | run <id> [2|4|8|16] | remove <id> [--keep-partial]"),
    }
    Ok(())
}

fn run_ocr(args: Vec<String>) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("validate") if args.len() == 2 => {
            let dataset = load_evaluation_dataset(&args[1])?;
            println!(
                "Valid OCR dataset: version={} samples={}",
                dataset.version,
                dataset.samples.len()
            );
            for sample in dataset.samples {
                println!("{}\t{}", sample.id, sample.image_path.display());
            }
        }
        Some("evaluate") if args.len() >= 3 => {
            let (model_directory, dataset_path, report_path, options) = parse_ocr_evaluate_args(&args)?;
            let models = OcrModelFiles::pp_ocr_v6_small(model_directory);
            let report = evaluate_dataset_with_options(&models, dataset_path, &options)?;
            let output = serde_json::to_vec_pretty(&report)?;
            if let Some(path) = report_path {
                write_new_report(&path, &output)?;
                println!("Wrote OCR evaluation report to {}", path.display());
            } else {
                println!("{}", String::from_utf8(output)?);
            }
            eprintln!(
                "samples={} exact_match={}/{} ({:.2}%) CER={:.4} WER={:.4} avg_ms={:.1}",
                report.sample_count,
                report.exact_match_count,
                report.sample_count,
                report.exact_match_rate * 100.0,
                report.character_error_rate,
                report.word_error_rate,
                report.average_inference_ms
            );
        }
        _ => bail!("Usage: newtools3000-cli ocr validate <dataset.json> | evaluate <model-directory> <dataset.json> [report.json] [--options options.json]"),
    }
    Ok(())
}

fn parse_ocr_evaluate_args(
    args: &[String],
) -> Result<(PathBuf, PathBuf, Option<PathBuf>, OcrOptions)> {
    if args.len() < 3 || args[0] != "evaluate" {
        bail!("Expected: evaluate <model-directory> <dataset.json> [report.json] [--options options.json]");
    }

    let model_directory = PathBuf::from(&args[1]);
    let dataset_path = PathBuf::from(&args[2]);
    let mut report_path = None;
    let mut options = OcrOptions::default();
    let mut index = 3;
    while index < args.len() {
        match args[index].as_str() {
            "--options" => {
                let path = args.get(index + 1).ok_or_else(|| anyhow::anyhow!("--options requires a JSON file path"))?;
                let bytes = std::fs::read(path)
                    .with_context(|| format!("failed to read OCR options file '{}'", path))?;
                if bytes.len() > 1024 * 1024 {
                    bail!("OCR options file exceeds 1 MiB");
                }
                options = serde_json::from_slice(&bytes)
                    .with_context(|| format!("OCR options file '{}' is not valid options JSON", path))?;
                options.validate().context("OCR options are invalid")?;
                index += 2;
            }
            option if option.starts_with("--") => bail!("Unknown OCR evaluation option: {option}"),
            path if report_path.is_none() => {
                report_path = Some(PathBuf::from(path));
                index += 1;
            }
            path => bail!("Unexpected OCR evaluation argument: {path}"),
        }
    }

    Ok((model_directory, dataset_path, report_path, options))
}

/// Write a report without ever replacing an existing user file.
fn write_new_report(path: impl AsRef<Path>, bytes: &[u8]) -> Result<()> {
    let path = path.as_ref();
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("cannot create OCR report without overwriting an existing file: {}", path.display()))?;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error).with_context(|| format!("failed to write OCR evaluation report: {}", path.display()));
    }
    Ok(())
}

fn run_mcp() -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    let mut session = McpSession::default();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() { continue; }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(request) => session.handle(request),
            Err(error) => json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": {"code": -32700, "message": format!("Parse error: {error}")}
            }),
        };
        if !response.is_null() {
            serde_json::to_writer(&mut stdout, &response)?;
            stdout.write_all(b"\n")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[derive(Default)]
struct McpSession {
    initialize_accepted: bool,
    initialized: bool,
}

impl McpSession {
    fn handle(&mut self, request: Value) -> Value {
        let valid_envelope = request.as_object().is_some_and(|object| {
            object.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
                && object.get("method").and_then(Value::as_str).is_some_and(|method| !method.is_empty())
                && object.get("id").is_none_or(|id| id.is_string() || id.is_number())
        });
        if !valid_envelope {
            return handle_mcp_request(request);
        }

        let method = request.get("method").and_then(Value::as_str).unwrap_or_default();
        let has_id = request.get("id").is_some();

        if method == "initialize" {
            if self.initialize_accepted || self.initialized {
                return request.get("id").cloned().map(|id| json!({
                    "jsonrpc":"2.0","id":id,
                    "error":{"code":-32600,"message":"Invalid Request: initialize has already been called"}
                })).unwrap_or(Value::Null);
            }
            let response = handle_mcp_request(request);
            self.initialize_accepted = response.get("result").is_some();
            return response;
        }

        if method == "notifications/initialized" {
            if has_id {
                return handle_mcp_request(request);
            }
            if self.initialize_accepted {
                self.initialized = true;
            }
            return Value::Null;
        }

        if !self.initialized {
            return if has_id {
                json!({
                    "jsonrpc":"2.0",
                    "id":request.get("id").cloned().unwrap_or(Value::Null),
                    "error":{"code":-32002,"message":"Server not initialized"}
                })
            } else {
                Value::Null
            };
        }

        handle_mcp_request(request)
    }
}

fn handle_mcp_request(request: Value) -> Value {
    let Some(object) = request.as_object() else {
        return json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid Request"}});
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || object.get("method").and_then(Value::as_str).is_none()
        || object.get("method").and_then(Value::as_str).is_some_and(str::is_empty)
    {
        return json!({"jsonrpc":"2.0","id":object.get("id").cloned().unwrap_or(Value::Null),"error":{"code":-32600,"message":"Invalid Request"}});
    }
    let id = object.get("id").cloned();
    if id.as_ref().is_some_and(|value| !(value.is_string() || value.is_number())) {
        return json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid Request"}});
    }
    let method = object.get("method").and_then(Value::as_str).unwrap_or_default();
    let params = object.get("params").cloned().unwrap_or(Value::Null);

    if matches!(method, "notifications/initialized" | "notifications/cancelled") && id.is_some() {
        return json!({
            "jsonrpc":"2.0","id":id.unwrap_or(Value::Null),
            "error":{"code":-32600,"message":"Invalid Request: notifications must not include an id"}
        });
    }

    if method == "initialize" {
        let valid = params.as_object().is_some_and(|value| {
            value.get("protocolVersion").and_then(Value::as_str).is_some_and(|version| !version.trim().is_empty())
                && value.get("capabilities").is_some_and(Value::is_object)
                && value.get("clientInfo").and_then(Value::as_object).is_some_and(|client| {
                    client.get("name").and_then(Value::as_str).is_some_and(|name| !name.trim().is_empty())
                        && client.get("version").and_then(Value::as_str).is_some_and(|version| !version.trim().is_empty())
                })
        });
        if !valid {
            return id.map(|id| json!({
                "jsonrpc":"2.0","id":id,
                "error":{"code":-32602,"message":"Invalid params: initialize requires protocolVersion, capabilities, and clientInfo.name/version"}
            })).unwrap_or(Value::Null);
        }
    }

    if method == "tools/call" {
        let valid = params.as_object().is_some_and(|value| {
            value.get("name").and_then(Value::as_str).is_some_and(|name| !name.trim().is_empty())
                && value.get("arguments").is_none_or(Value::is_object)
        });
        if !valid {
            return id.map(|id| json!({
                "jsonrpc":"2.0","id":id,
                "error":{"code":-32602,"message":"Invalid params: tools/call requires a tool name and object arguments"}
            })).unwrap_or(Value::Null);
        }
    }

    let result = match method {
        "initialize" => Some(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "newtools3000", "version": env!("CARGO_PKG_VERSION")}
        })),
        "notifications/initialized" | "notifications/cancelled" => None,
        "ping" => Some(json!({})),
        "tools/list" => Some(json!({
            "tools": [
                {
                    "name": "search_files",
                    "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
                    "description": "Fuzzy-search file and folder names under the current user's home directory. Hidden paths are skipped.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {"query": {"type": "string"}},
                        "required": ["query"],
                        "additionalProperties": false
                    }
                },
                {
                    "name": "list_downloads",
                    "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
                    "description": "List local HTTP/HTTPS download tasks. Sensitive source URLs are intentionally omitted.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {"limit": {"type": "integer", "minimum": 1, "maximum": 100}},
                        "additionalProperties": false
                    }
                },
                {
                    "name": "get_download",
                    "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
                    "description": "Get the status and local destination of one download task. Sensitive source URLs are intentionally omitted.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {"id": {"type": "integer", "minimum": 1}},
                        "required": ["id"],
                        "additionalProperties": false
                    }
                },
            ]
        })),
        "tools/call" => Some(call_tool(&params)),
        _ => {
            return if let Some(id) = id {
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}})
            } else { Value::Null };
        }
    };

    match (id, result) {
        (Some(id), Some(result)) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        _ => Value::Null,
    }
}

fn download_record_summary(record: &newtools_download::DownloadRecord) -> Value {
    json!({
        "id": record.id,
        "status": format!("{:?}", record.status),
        "file_name": record.file_name,
        "destination": record.destination.display().to_string(),
        "downloaded_bytes": record.downloaded_bytes,
        "total_bytes": record.total_bytes,
        "created_at": record.created_at,
        "has_error": record.error.is_some()
    })
}

fn mcp_text_result(value: &Value) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_owned())
        }]
    })
}

fn call_tool(params: &Value) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let result = match name {
        "search_files" => {
            let valid_keys = args.as_object().is_some_and(|object| object.len() == 1 && object.contains_key("query"));
            let query = args.get("query").and_then(Value::as_str).unwrap_or_default();
            if !valid_keys {
                Err("arguments must contain only a string query".to_owned())
            } else if query.trim().is_empty() {
                Err("query must not be empty".to_owned())
            } else {
                search_files(query, &SearchOptions::user_locations(), || false)
                    .map(|summary| {
                        let items = summary.results.into_iter().map(|item| json!({
                            "name": item.name,
                            "path": item.path.display().to_string(),
                            "kind": if item.is_directory { "directory" } else { "file" },
                            "score": item.score
                        })).collect::<Vec<_>>();
                        json!({
                            "content": [{"type":"text","text":serde_json::to_string_pretty(&json!({
                                "results": items,
                                "scanned_entries": summary.scanned_entries,
                                "skipped_errors": summary.skipped_errors,
                                "truncated": summary.truncated
                            })).unwrap_or_default()}]
                        })
                    })
                    .map_err(|error| error.to_string())
            }
        }
        "list_downloads" => {
            let valid_keys = args.as_object().is_some_and(|object| object.keys().all(|key| key == "limit"));
            let limit = if !valid_keys {
                Err("arguments may contain only limit".to_owned())
            } else { match args.get("limit") {
                None => Ok(50usize),
                Some(value) => value.as_u64()
                    .and_then(|value| usize::try_from(value).ok())
                    .filter(|value| (1..=100).contains(value))
                    .ok_or_else(|| "limit must be an integer from 1 to 100".to_owned()),
            }};
            limit.and_then(|limit| {
                DownloadManager::open(download_database_path().map_err(|error| error.to_string())?)
                    .and_then(|manager| manager.list(limit))
                    .map(|records| {
                        let items = records.iter().map(download_record_summary).collect::<Vec<_>>();
                        mcp_text_result(&json!({"downloads": items, "count": items.len()}))
                    })
                    .map_err(|error| error.to_string())
            })
        }
        "get_download" => {
            let valid_keys = args.as_object().is_some_and(|object| object.len() == 1 && object.contains_key("id"));
            let id = if !valid_keys { Err("arguments must contain only id".to_owned()) } else {
                args.get("id").and_then(Value::as_i64)
                    .filter(|id| *id > 0)
                    .ok_or_else(|| "id must be a positive integer".to_owned())
            };
            id.and_then(|id| {
                DownloadManager::open(download_database_path().map_err(|error| error.to_string())?)
                    .and_then(|manager| manager.get(id))
                    .map_err(|error| error.to_string())
                    .and_then(|record| record.ok_or_else(|| format!("Download task #{id} does not exist")))
                    .map(|record| mcp_text_result(&download_record_summary(&record)))
            })
        }
        _ => Err(format!("Unknown tool: {name}")),
    };

    match result {
        Ok(value) => value,
        Err(error) => json!({"isError":true,"content":[{"type":"text","text":error}]}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocr_evaluation_arguments_support_optional_report_and_options() {
        let args = vec![
            "evaluate".to_owned(),
            "models".to_owned(),
            "dataset.json".to_owned(),
            "report.json".to_owned(),
        ];
        let (model, dataset, report, options) = parse_ocr_evaluate_args(&args).unwrap();
        assert_eq!(model, PathBuf::from("models"));
        assert_eq!(dataset, PathBuf::from("dataset.json"));
        assert_eq!(report, Some(PathBuf::from("report.json")));
        assert_eq!(options, OcrOptions::default());
    }

    #[test]
    fn ocr_evaluation_options_are_loaded_and_validated_from_json() {
        let directory = tempfile::tempdir().unwrap();
        let options_path = directory.path().join("options.json");
        std::fs::write(
            &options_path,
            br#"{"rotation":"clockwise90","preprocess":{"grayscale":true,"contrast":20.0,"upscale":1.5,"max_dimension":6144,"binarize_threshold":190}}"#,
        ).unwrap();
        let args = vec![
            "evaluate".to_owned(),
            "models".to_owned(),
            "dataset.json".to_owned(),
            "--options".to_owned(),
            options_path.display().to_string(),
        ];
        let (_, _, report, options) = parse_ocr_evaluate_args(&args).unwrap();
        assert!(report.is_none());
        assert_eq!(options.rotation, newtools_ocr::OcrRotation::Clockwise90);
        assert!(options.preprocess.grayscale);
        assert_eq!(options.preprocess.max_dimension, 6144);

        std::fs::write(&options_path, br#"{"preprocess":{"upscale":9.0}}"#).unwrap();
        assert!(parse_ocr_evaluate_args(&args).is_err());
    }

    #[test]
    fn ocr_evaluation_arguments_reject_unknown_or_missing_options() {
        for args in [
            vec!["evaluate".to_owned(), "models".to_owned(), "dataset.json".to_owned(), "--bad".to_owned()],
            vec!["evaluate".to_owned(), "models".to_owned(), "dataset.json".to_owned(), "--options".to_owned()],
        ] {
            assert!(parse_ocr_evaluate_args(&args).is_err());
        }
    }

    #[test]
    fn ocr_report_writer_never_overwrites_existing_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("report.json");
        std::fs::write(&path, b"keep me").unwrap();

        assert!(write_new_report(&path, b"replacement").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
    }

    #[test]
    fn ocr_report_writer_creates_new_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("report.json");

        write_new_report(&path, b"{\"ok\":true}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"ok\":true}");
        assert!(write_new_report(&path, b"second").is_err());
    }

    #[test]
    fn ocr_cli_requires_the_evaluate_subcommand_and_arguments() {
        assert!(run_ocr(Vec::new()).is_err());
        assert!(run_ocr(vec!["unknown".to_owned()]).is_err());\n        assert!(run_ocr(vec!["validate".to_owned()]).is_err());\n        assert!(run_ocr(vec!["validate".to_owned(), "dataset.json".to_owned(), "extra".to_owned()]).is_err());
        assert!(run_ocr(vec!["evaluate".to_owned(), "models".to_owned()]).is_err());
        assert!(run_ocr(vec![
            "evaluate".to_owned(),
            "models".to_owned(),
            "dataset.json".to_owned(),
            "report.json".to_owned(),
            "unexpected".to_owned(),
        ]).is_err());
    }

    #[test]
    fn mcp_rejects_invalid_json_rpc_envelopes() {
        for request in [
            json!(null),
            json!({"jsonrpc":"1.0","id":1,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":1,"method":""}),
            json!({"jsonrpc":"2.0","id":[],"method":"ping"}),
        ] {
            assert_eq!(handle_mcp_request(request)["error"]["code"], -32600);
        }
    }

    #[test]
    fn mcp_session_preserves_invalid_request_errors_before_initialization() {
        let mut session = McpSession::default();
        let invalid = session.handle(json!({"jsonrpc":"1.0","id":1,"method":"tools/list"}));
        assert_eq!(invalid["error"]["code"], -32600);
        let malformed = session.handle(json!(null));
        assert_eq!(malformed["error"]["code"], -32600);
    }

    #[test]
    fn mcp_session_requires_initialize_and_initialized_notification() {
        let mut session = McpSession::default();
        let early = session.handle(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}));
        assert_eq!(early["error"]["code"], -32002);

        let initialized = session.handle(json!({
            "jsonrpc":"2.0","id":2,"method":"initialize",
            "params":{
                "protocolVersion":"2024-11-05",
                "capabilities":{},
                "clientInfo":{"name":"test-client","version":"1.0"}
            }
        }));
        assert_eq!(initialized["result"]["protocolVersion"], "2024-11-05");

        let still_early = session.handle(json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}));
        assert_eq!(still_early["error"]["code"], -32002);

        assert!(session.handle(json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_null());
        let ready = session.handle(json!({"jsonrpc":"2.0","id":4,"method":"tools/list"}));
        assert!(ready["result"]["tools"].is_array());
    }

    #[test]
    fn mcp_session_rejects_repeated_initialization() {
        let mut session = McpSession::default();
        let request = json!({
            "jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{
                "protocolVersion":"2024-11-05",
                "capabilities":{},
                "clientInfo":{"name":"test-client","version":"1.0"}
            }
        });
        assert!(session.handle(request.clone())["result"].is_object());
        assert_eq!(session.handle(request)["error"]["code"], -32600);
    }

    #[test]
    fn mcp_initialize_requires_protocol_and_client_metadata() {
        let invalid = handle_mcp_request(json!({
            "jsonrpc":"2.0","id":1,"method":"initialize","params":{}
        }));
        assert_eq!(invalid["error"]["code"], -32602);

        let valid = handle_mcp_request(json!({
            "jsonrpc":"2.0","id":2,"method":"initialize",
            "params":{
                "protocolVersion":"2024-11-05",
                "capabilities":{},
                "clientInfo":{"name":"test-client","version":"1.0"}
            }
        }));
        assert_eq!(valid["result"]["protocolVersion"], "2024-11-05");
        assert!(valid["result"]["capabilities"]["tools"].is_object());
    }

    #[test]
    fn mcp_tools_call_validates_json_rpc_params() {
        let invalid = handle_mcp_request(json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"list_downloads","arguments":[]}
        }));
        assert_eq!(invalid["error"]["code"], -32602);

        let missing_arguments = handle_mcp_request(json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"list_downloads"}
        }));
        assert_ne!(missing_arguments["error"]["code"], -32602);
    }

    #[test]
    fn mcp_does_not_advertise_unimplemented_resources() {
        let initialized = handle_mcp_request(json!({
            "jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"client","version":"1"}}
        }));
        assert!(initialized["result"]["capabilities"].get("resources").is_none());
        let response = handle_mcp_request(json!({"jsonrpc":"2.0","id":2,"method":"resources/list"}));
        assert_eq!(response["error"]["code"], -32601);
    }

    #[test]
    fn mcp_allows_forward_compatible_request_metadata() {
        let response = handle_mcp_request(json!({
            "jsonrpc":"2.0",
            "id":1,
            "method":"ping",
            "_meta":{"progressToken":"request-1"}
        }));
        assert_eq!(response["result"], json!({}));
    }

    #[test]
    fn mcp_tools_are_explicitly_read_only() {
        let response = handle_mcp_request(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}));
        for tool in response["result"]["tools"].as_array().unwrap() {
            assert_eq!(tool["annotations"]["readOnlyHint"], true);
            assert_eq!(tool["annotations"]["destructiveHint"], false);
            assert_eq!(tool["annotations"]["openWorldHint"], false);
        }
    }

    #[test]
    fn mcp_tool_arguments_reject_unknown_fields() {
        let search = call_tool(&json!({"name":"search_files","arguments":{"query":"report","extra":true}}));
        assert_eq!(search["isError"], true);
        let list = call_tool(&json!({"name":"list_downloads","arguments":{"limit":5,"extra":true}}));
        assert_eq!(list["isError"], true);
        let detail = call_tool(&json!({"name":"get_download","arguments":{"id":1,"extra":true}}));
        assert_eq!(detail["isError"], true);
    }

    #[test]
    fn mcp_lists_only_read_only_tools() {
        let response = handle_mcp_request(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}));
        let tools = response["result"]["tools"].as_array().unwrap();
        let names = tools.iter().filter_map(|tool| tool["name"].as_str()).collect::<Vec<_>>();
        assert_eq!(names, vec!["search_files", "list_downloads", "get_download"]);
    }


    #[test]
    fn mcp_download_tools_reject_invalid_arguments() {
        let list = call_tool(&json!({"name":"list_downloads","arguments":{"limit":0}}));
        assert_eq!(list["isError"], true);
        let detail = call_tool(&json!({"name":"get_download","arguments":{"id":-1}}));
        assert_eq!(detail["isError"], true);
    }

    #[test]
    fn mcp_download_summary_never_exposes_source_url() {
        let record = newtools_download::DownloadRecord {
            id: 7,
            url: "https://example.invalid/private?token=secret".to_owned(),
            file_name: "archive.zip".to_owned(),
            destination: PathBuf::from("/tmp/archive.zip"),
            status: DownloadStatus::Paused,
            downloaded_bytes: 12,
            total_bytes: Some(100),
            error: Some("request failed for https://example.invalid/private?token=secret".to_owned()),
            created_at: 123,
        };
        let serialized = download_record_summary(&record).to_string();
        assert!(!serialized.contains("https://"));
        assert!(!serialized.contains("token=secret"));
        assert!(serialized.contains("archive.zip"));
        assert!(serialized.contains("has_error"));
    }

    #[test]
    fn mcp_notifications_must_not_include_request_ids() {
        let response = handle_mcp_request(json!({
            "jsonrpc":"2.0","id":1,"method":"notifications/initialized"
        }));
        assert_eq!(response["error"]["code"], -32600);
    }

    #[test]
    fn notifications_do_not_emit_responses() {
        let response = handle_mcp_request(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        assert!(response.is_null());
    }

    #[test]
    fn download_connection_count_defaults_and_accepts_supported_values() {
        assert_eq!(parse_connection_count(None).unwrap(), 4);
        for (value, expected) in [("2", 2), ("4", 4), ("8", 8), ("16", 16)] {
            assert_eq!(parse_connection_count(Some(value)).unwrap(), expected);
        }
    }

    #[test]
    fn download_connection_count_rejects_unsupported_values() {
        for value in ["0", "1", "3", "32", "invalid"] {
            assert!(parse_connection_count(Some(value)).is_err());
        }
    }
}
