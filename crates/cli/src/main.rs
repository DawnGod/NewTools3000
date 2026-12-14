use anyhow::{Context, Result, bail};
use newtools_quicklook::inspect_file;
use newtools_search::{SearchOptions, search_files};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::{Component, Path, PathBuf};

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
        Some("preview") => {
            let path = args.next().context("Usage: newtools3000-cli preview <path>")?;
            let safe_path = validate_user_path(Path::new(&path))?;
            let document = inspect_file(safe_path)?;
            println!("{}\n{}\n{}\n", document.file_name, document.kind_label, document.detail);
            if let Some(text) = document.text {
                print!("{text}");
            }
            for entry in document.archive_entries {
                println!("{}\t{}", entry.size_label, entry.path);
            }
        }
        Some("mcp") => run_mcp()?,
        _ => {
            eprintln!("NewTools3000 local CLI\n\nCommands:\n  search <query>  Search files under your home directory\n  preview <path>  Read-only preview of a file under your home directory\n  mcp             Start the local stdio MCP server");
        }
    }
    Ok(())
}

fn validate_user_path(path: &Path) -> Result<PathBuf> {
    let home = dirs_home().context("Cannot determine the user home directory")?.canonicalize()?;
    let candidate = if path.is_absolute() { path.to_path_buf() } else { home.join(path) };
    let canonical = candidate.canonicalize().context("File does not exist or cannot be accessed")?;
    if !canonical.starts_with(&home) {
        bail!("Access denied: paths must remain inside the current user's home directory");
    }
    for component in canonical.components() {
        if let Component::Normal(name) = component {
            let name = name.to_string_lossy().to_ascii_lowercase();
            if name == ".ssh" || name == ".gnupg" || name == ".aws" || name == ".azure"
                || name == ".kube" || name == ".env" || name.starts_with(".env.")
                || name == "id_rsa" || name == "id_ed25519"
                || name.ends_with(".pem") || name.ends_with(".key")
                || name == "credentials"
            {
                bail!("Access denied: this path is classified as sensitive");
            }
        }
    }
    Ok(canonical)
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
}

fn run_mcp() -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() { continue; }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(request) => handle_mcp_request(request),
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

fn handle_mcp_request(request: Value) -> Value {
    let id = request.get("id").cloned();
    let method = request.get("method").and_then(Value::as_str).unwrap_or_default();
    let params = request.get("params").cloned().unwrap_or(Value::Null);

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
                    "description": "Fuzzy-search file and folder names under the current user's home directory. Hidden paths are skipped.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {"query": {"type": "string"}},
                        "required": ["query"],
                        "additionalProperties": false
                    }
                },
                {
                    "name": "preview_file",
                    "description": "Read-only preview of a file under the current user's home directory. Sensitive paths are blocked.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {"path": {"type": "string"}},
                        "required": ["path"],
                        "additionalProperties": false
                    }
                }
            ]
        })),
        "tools/call" => Some(call_tool(&params)),
        "resources/list" => Some(json!({"resources": []})),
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

fn call_tool(params: &Value) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
    let args = params.get("arguments").cloned().unwrap_or(Value::Null);
    let result = match name {
        "search_files" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or_default();
            if query.trim().is_empty() {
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
        "preview_file" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or_default();
            validate_user_path(Path::new(path))
                .and_then(inspect_file)
                .map(|document| {
                    let output = json!({
                        "file_name": document.file_name,
                        "path": document.path,
                        "kind": document.kind_label,
                        "size": document.size_label,
                        "detail": document.detail,
                        "text": document.text,
                        "truncated": document.truncated,
                        "archive_entries": document.archive_entries.iter().map(|entry| json!({
                            "path": entry.path,
                            "directory": entry.is_directory,
                            "size": entry.size_label
                        })).collect::<Vec<_>>()
                    });
                    json!({"content":[{"type":"text","text":serde_json::to_string_pretty(&output).unwrap_or_default()}]})
                })
                .map_err(|error| error.to_string())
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
    fn sensitive_paths_are_rejected() {
        let home = dirs_home().unwrap_or_else(|| std::env::temp_dir());
        let sensitive = home.join(".ssh");
        if sensitive.exists() {
            assert!(validate_user_path(&sensitive).is_err());
        }
    }

    #[test]
    fn mcp_lists_only_read_only_tools() {
        let response = handle_mcp_request(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}));
        let tools = response["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["name"], "search_files");
        assert_eq!(tools[1]["name"], "preview_file");
    }

    #[test]
    fn notifications_do_not_emit_responses() {
        let response = handle_mcp_request(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        assert!(response.is_null());
    }
}
