# MCP Server

NewTools3000 exposes a local, read-only MCP server over standard input/output.

## Start

```sh
cargo run -p newtools-cli -- mcp
```

The process uses newline-delimited JSON-RPC messages on stdin and writes only protocol responses to stdout. Diagnostics should go to stderr.

## Session lifecycle

1. The client sends `initialize` with `protocolVersion`, an object-valued `capabilities`, and `clientInfo.name` / `clientInfo.version`.
2. The server responds using protocol version `2024-11-05` and advertises the tools capability.
3. The client sends the `notifications/initialized` notification.
4. Only after that notification does the server accept normal requests. Earlier requests receive JSON-RPC error `-32002`; notifications remain response-free.
5. A second `initialize` request in the same process session is rejected.

The server accepts forward-compatible request metadata such as `_meta`. It does not advertise resource support.

## Tools

| Tool | Purpose | Arguments |
|---|---|---|
| `search_files` | Fuzzy-search names under the current user's home directory | `query: string` |
| `list_downloads` | List local download tasks | optional `limit: integer` (1–100, default 50) |
| `get_download` | Inspect one local download task | `id: positive integer` |

All tools are read-only. The download tools intentionally omit source URLs and raw error text; they return a boolean error indicator instead. No MCP tool starts, pauses, or deletes downloads.

Tool schemas reject unknown argument fields. Invalid JSON-RPC method parameters are rejected at the protocol layer rather than being passed to tool execution.

## Privacy and scope

- File search is limited to the current user's configured search locations and skips hidden paths according to the search engine's policy.
- Download inspection reads the local download database.
- Download summaries include local destination paths. Treat the MCP client and its output as trusted local software.
- The server does not expose a network listener.
