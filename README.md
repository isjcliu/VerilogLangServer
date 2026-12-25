# VerilogLangServer

[中文文档 / Chinese documentation](README_ZH.md)

A standalone Rust Language Server (LSP) for **Verilog (IEEE 1364-2005)** and **SystemVerilog (IEEE 1800-2017)**, with keyword highlighting, keyword completion, safe code formatting, and a built-in local configuration GUI.

No new third-party dependencies are required: the GUI HTTP server uses only the Rust standard library plus the existing `serde` / `serde_json` crates.

## Features

### Language server

- **Dialect-aware keyword recognition & semantic highlighting (`textDocument/semanticTokens/full`)**
  - Distinguishes Verilog-2005 (124 reserved keywords) and SystemVerilog-2017 (248 reserved keywords).
  - Detects the dialect from the LSP `languageId` (`verilog` / `systemverilog`), falling back to the file extension (`.v`/`.vh` vs `.sv`/`.svh`), defaulting to SystemVerilog.
  - Correctly excludes comments (`//`, `/* ... */`), string literals, compiler directive lines (including `\` continuations), backtick macro names, escaped identifiers (`\...`), system tasks (`$display`), and non-matching identifiers.
  - Full UTF-16 position encoding (handles CJK, non-BMP emoji, and LF/CRLF).
- **Keyword completion (`textDocument/completion`)**
  - Case-sensitive prefix filtering against the active dialect keyword table.
  - Replaces the entire current word to prevent leftover suffixes (e.g. `alw|ays` -> `always_ff`).
  - Suppressed inside comments, strings, directives, macro names, escaped identifiers, and system identifiers.
- **Safe code formatting (`textDocument/formatting`)**
  - Adjusts leading indentation for standard paired blocks: `module`/`endmodule`, `begin`/`end`, `case`/`casex`/`casez`/`endcase`, `function`/`endfunction`, `task`/`endtask`, `generate`/`endgenerate`, `interface`/`endinterface`, and `package`/`endpackage`.
  - Preserves empty lines, comment-only lines, multiline comments/strings, directive lines, escaped identifier trailing whitespace, line endings (`LF`/`CRLF`), and trailing newline state.
  - Safe bail-out: leaves the document untouched on unbalanced blocks, conditional compilation directives (`` `ifdef `` / `` `ifndef `` / `` `elsif `` / `` `else `` / `` `endif ``), or unclosed comments/strings.
  - Tri-state formatter result interface (`formatted` / `unchanged` / `aborted`) backs the GUI preview API while the original `format_text` / `format_document` signatures remain unchanged.
- **Persistent configuration with live reload**
  - JSON config file with formatting options, feature switches, and a dialect override mode.
  - Re-read directly on every semantic-token, completion, and formatting request, so edits (including same-length rewrites) take effect on the very next request without restarting the LSP server.
  - Dialect mode changes apply immediately to already-open documents without reopening them.

### Local configuration GUI

- `verilog-lang-server --gui` (or `verilog-lang-server gui`) starts a local HTTP server bound **only** to `127.0.0.1`.
- Serves a self-contained single-page GUI with inline CSS/JS and no external resources (works offline).
- Displays the absolute config file path, persisted status, and any corrupt/invalid file warning.
- Controls for `format.indentWidth` (`1..=8`), `format.useTabs`, `features.semanticTokens`, `features.completion`, `features.formatting`, and `dialect.mode` (`auto` / `verilog` / `systemverilog`).
- Save and reset buttons with clear success/error feedback (including field-level validation errors).
- Live formatting preview for Verilog / SystemVerilog code with filename / `languageId` context selection, explicit tri-state badge (`已格式化 / formatted`, `无需变更 / unchanged`, `安全跳过 / aborted`), and stale-response protection during rapid edits.

### Planned / roadmap

- **Unconnected signal detection** (listed in `AGENTS.md`) is planned for a future release and is not yet implemented.
- Further formatter refinements (port/assignment alignment, operator spacing, line wrapping), preprocessor macro expansion, `` `begin_keywords `` switching, full AST diagnostics, and cross-file indexing remain future work.

## Architecture Overview

| Path | Responsibility |
| --- | --- |
| `src/main.rs` | Binary entry point: CLI parsing, mode dispatch (stdio LSP vs GUI), exit codes. |
| `src/cli.rs` | Pure CLI argument parser and usage text. |
| `src/server.rs` | LSP loop, document state (`auto_dialect`), per-request config re-read, feature gating. |
| `src/config.rs` | Config schema, tolerant reader, strict validator, default path resolution, atomic persistence. |
| `src/gui.rs` | Minimal HTTP/1.1 server, routing, security checks, token generation, browser launch. |
| `src/gui_page.html` | Embedded self-contained GUI page (inline CSS/JS). |
| `src/formatter.rs` | Indentation formatter, tri-state `format_text_detailed` result, legacy `format_text` / `format_document`. |
| `src/dialect.rs` | Dialect enum and `Dialect::detect(language_id, uri)` rules. |
| `src/lexer.rs`, `src/keywords.rs`, `src/semantic_tokens.rs`, `src/completion.rs`, `src/position.rs` | Lossless lexer, keyword tables, semantic tokens, completion, UTF-16 position mapping. |
| `tests/` | R1 unit/E2E regression plus config, HTTP security/limits, CLI, and GUI+LSP live-reload tests. |

## Build & Run

Use the system default Rust environment (no Python is required):

```bash
cargo build --locked
cargo test --locked
```

The compiled binary is `target/debug/verilog-lang-server` (or `target/release/verilog-lang-server` with `--release`). By default it communicates over `stdio` as an LSP server.

## CLI Reference

| Invocation | Behavior |
| --- | --- |
| `verilog-lang-server` | Start the stdio LSP server. |
| `verilog-lang-server --config <path>` | Start the stdio LSP server using `<path>` as the config file. |
| `verilog-lang-server --gui [options]` | Start the local GUI HTTP server. |
| `verilog-lang-server gui [options]` | Alias for `--gui`. |
| `--port <u16>` | GUI listen port on `127.0.0.1`; `0` (default) picks a free port automatically. GUI mode only. |
| `--no-open` | Do not open the default browser automatically. GUI mode only. |
| `--config <path>` | Config file path for LSP or GUI mode. |
| `-h`, `--help` | Print usage and exit with code `0`. |
| `--port=<u16>`, `--config=<path>` | Equals-form arguments are also accepted. |

**Config path precedence:** CLI `--config` > environment variable `VERILOG_LS_CONFIG` > OS default directory.

**OS default config path:**

- Windows: `%APPDATA%\verilog-lang-server\config.json`
- macOS / Linux: `$XDG_CONFIG_HOME/verilog-lang-server/config.json`, or `$HOME/.config/verilog-lang-server/config.json` if `XDG_CONFIG_HOME` is unset/empty.

On successful GUI startup, a line containing the full URL (for example `Verilog Language Server GUI: http://127.0.0.1:51234/`) is printed to stdout and flushed immediately. Unless `--no-open` is given, the server tries to open the system default browser (`cmd /C start "" <url>` on Windows, `open` on macOS, `xdg-open` on Linux); launch failures only print a warning to stderr and never stop the server.

**Errors:** `--port` or `--no-open` without GUI mode, unknown arguments, missing option values, invalid ports (`abc`, `-1`, `65536`, ...), and occupied ports print a readable error to stderr and exit with a non-zero status.

## Configuration File

Default content:

```json
{
  "format": {
    "indentWidth": 4,
    "useTabs": false
  },
  "features": {
    "semanticTokens": true,
    "completion": true,
    "formatting": true
  },
  "dialect": {
    "mode": "auto"
  }
}
```

| Field | Type | Valid values | Default |
| --- | --- | --- | --- |
| `format.indentWidth` | integer | `1..=8` (`0`, `9`, negative, float, string, `null` are invalid) | `4` |
| `format.useTabs` | boolean | `true` / `false` | `false` |
| `features.semanticTokens` | boolean | `true` / `false` | `true` |
| `features.completion` | boolean | `true` / `false` | `true` |
| `features.formatting` | boolean | `true` / `false` | `true` |
| `dialect.mode` | string | exact `"auto"` / `"verilog"` / `"systemverilog"` | `"auto"` |

### Tolerant read vs. strict write

- **Read (LSP, GUI display):** tolerant. A missing file means no persisted overrides. Corrupt JSON or a non-object root is ignored with a readable warning. In a partially valid file, each valid field takes effect while missing/invalid fields fall back individually. Unknown fields are ignored on read.
- **Write (`PUT /api/config`, `POST /api/config`):** strict. The payload must contain all three sections and every field; missing fields, unknown fields at any level, wrong types, out-of-range values, and invalid dialect modes are rejected with `400` and a field list. Nothing is written on rejection.

### Formatting priority (two layers)

For `format.indentWidth` and `format.useTabs`, each field is resolved independently:

1. **Baseline layer (R1 behavior):**
   - If `initializationOptions.format.<field>` is valid, use it.
   - If it is present but invalid (a non-null invalid value), use the built-in default (`4` / `false`). It does **not** fall through to the request options.
   - If it is missing or `null`, use the LSP request `FormattingOptions`: `tabSize` in `1..=8` (otherwise `4`) and `useTabs = !insertSpaces`.
2. **Persisted override layer:**
   - If the persisted config file exists and the field is valid, the persisted value overrides the baseline.
   - If the file is missing, corrupt, or the field is missing/invalid, the baseline result is kept.

> **Important:** Saving the full configuration from the GUI writes `format.indentWidth` and `format.useTabs` to disk, so those fields then override the editor's indentation settings (even if you only changed a feature switch). Clicking **恢复默认 / Reset** deletes the persisted file, immediately restoring the editor / `initializationOptions` / `FormattingOptions` priority.

### Feature switches

Each feature defaults to enabled. When a persisted switch is `false`, the corresponding LSP request immediately returns an empty result: `semanticTokens/full` -> `data: []`, `completion` -> `[]`, `formatting` -> `[]`. Toggling the switch back restores normal behavior on the next request.

### Dialect mode

- `"auto"`: use `Dialect::detect(languageId, uri)` rules (explicit `languageId` first, then `.v`/`.vh` vs `.sv`/`.svh` extension, default SystemVerilog).
- `"verilog"` / `"systemverilog"`: force that dialect for semantic tokens, completion, and formatting.
- Each open document retains its auto-detected dialect; the effective dialect is recomputed per request from the latest persisted mode. Switching to a forced mode and back to `"auto"` takes effect for already-open documents without reopening them or restarting the LSP server. This also helps with editors that tag all `.v` files as `systemverilog`.

### Atomic persistence

- Writes create parent directories automatically, write a unique temporary file in the same directory, `flush` and `sync_all`, then atomically replace the destination.
- On Windows the replacement uses `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH`; a failure (for example a read-only destination or path conflict) removes the temporary file, returns `500`, and leaves the existing file bytes untouched. The old file is never deleted before the new file is written.
- GUI writes and resets are serialized with a `Mutex`; concurrent saves/resets always leave either no file or one complete legal saved configuration.

## GUI HTTP Server & Security

- **Bind address:** `127.0.0.1` only.
- **Fixed limits:** request head ≤ `8192` bytes (`431` beyond), request body ≤ `65536` bytes (`413` beyond), per-connection read/write timeout `5s`, at most `16` concurrent connections (`503` when exceeded).
- **Malformed HTTP:** returns `400` and closes the connection; the server stays alive.
- **Host validation (all requests):** `Host` must exactly match `127.0.0.1:<port>` or `localhost:<port>` (host case-insensitive); otherwise `403`.
- **Cross-site protection (all `/api/*` and `OPTIONS`):**
  - If `Origin` is present, it must exactly match `http://<actual Host>` (for example Host `127.0.0.1:<port>` requires Origin `http://127.0.0.1:<port>`; mixing `localhost` and `127.0.0.1` is rejected). Other origins, `null`, or wrong schemes/ports return `403`.
  - If `Sec-Fetch-Site` is present, it must be `same-origin` or `none`; otherwise `403`.
  - Cross-site `OPTIONS` preflight is rejected with `403`; a same-origin `OPTIONS` request returns `405 Method Not Allowed`.
  - No `Access-Control-Allow-*` headers are ever emitted.
- **Per-process token:** at startup the server generates a random 256-bit `X-Vls-Token` (64 lowercase hex characters). It is embedded in `GET /` HTML and returned in the `GET /api/config` response header `X-Vls-Token`. `PUT /api/config`, `POST /api/config`, and `POST /api/config/reset` require a matching `X-Vls-Token` header; missing or mismatched tokens return `403` with zero disk side effects. Local clients without an `Origin` header can fetch the token from `GET /api/config` or `GET /` first.
- **Browser launch:** only attempted at startup unless `--no-open` is passed; failures are warnings on stderr only.

### HTTP API

All responses include `Content-Type` (`text/html; charset=utf-8` for HTML, `application/json; charset=utf-8` for JSON).

| Method & path | Request body | Success | Errors |
| --- | --- | --- | --- |
| `GET /` | none | `200` self-contained config page with embedded token | `403` invalid Host |
| `GET /api/config` | none | `200` with `X-Vls-Token` header; JSON `{ "configPath": "<abs>", "persisted": bool, "config": {...}, "warning": string \| null }` | `403` Host/Origin/Sec-Fetch-Site |
| `PUT /api/config` (also `POST /api/config`) | strict full config JSON | `200` same JSON shape as GET (`persisted: true`, `warning: null`) after atomic write | `403` security/token; `400` `{ "error", "fields" }`; `413`; `500` `{ "error" }` (old file preserved) |
| `POST /api/config/reset` | none/empty | `200` default config JSON (`persisted: false`, `warning: null`) after deleting the file if present | `400` truncated/non-empty body; `403` security/token; `413` body over limit; `500` delete failure |
| `POST /api/preview` | `{ "code": string, "format": { "indentWidth": 1..=8, "useTabs": bool }, "dialect": { "mode": "auto"\|"verilog"\|"systemverilog" }, "filename"?: string (default "preview.sv"), "languageId"?: string (default "") }` | `200` `{ "status": "formatted"\|"unchanged"\|"aborted", "formatted": string, "changed": bool, "aborted": bool }`; never writes disk | `403` security; `400` invalid params; `413` |
| Unknown path | any | — | `404` |
| Unsupported method | any | — | `405` |

`POST /api/config/reset` accepts only an empty request body (no body or `Content-Length: 0`). A truncated or non-empty body returns `400` without deleting or modifying the config file; a body over `65536` bytes returns `413` and likewise has no disk side effects.

Preview tri-state semantics:

- `formatted`: `changed=true`, `aborted=false`, `formatted` = formatted text.
- `unchanged`: `changed=false`, `aborted=false`, `formatted` = original text (includes empty input and already-formatted input).
- `aborted`: `changed=false`, `aborted=true`, `formatted` = original text (safety bail-out, e.g. unbalanced blocks or `` `ifdef ``).

When `dialect.mode` is `"auto"`, preview resolves the dialect using `Dialect::detect(languageId, filename)` (default `filename = "preview.sv"` -> SystemVerilog).

## Using the GUI

Start the GUI with an isolated or explicit config path if desired:

```bash
verilog-lang-server --gui --config /path/to/config.json
# or simply
verilog-lang-server gui
```

Open the URL printed on stdout (the browser opens automatically unless `--no-open` is given). The page shows:

1. Config file absolute path, persisted state (`已持久化` / `未持久化`), and a warning banner for corrupt or invalid config files.
2. Controls for `indentWidth`, `useTabs`, feature switches, and dialect mode.
3. **保存配置 / Save**: sends `PUT /api/config` with the token and displays success or validation errors; **恢复默认 / Reset**: sends `POST /api/config/reset` and refreshes the form to defaults.
4. Live preview: edit code, filename, and `languageId`; changing formatting or dialect settings immediately re-renders the preview with a tri-state badge. Outdated preview responses are discarded so rapid edits always show the latest result.

## Editor Integration Examples

The server uses standard LSP over `stdio`. Use an explicit `--config` (or `VERILOG_LS_CONFIG`) in editor configurations to isolate projects from the OS default config file.

### Neovim (`lspconfig` / built-in `vim.lsp`)

```lua
vim.lsp.start({
  name = "verilog-lang-server",
  cmd = {
    "/path/to/verilog-lang-server",
    "--config", vim.fn.expand("~/.config/verilog-lang-server/config.json"),
  },
  init_options = {
    format = {
      indentWidth = 4,
      useTabs = false,
    },
  },
  root_dir = vim.fn.getcwd(),
})
```

### Zed

In `settings.json`:

```json
{
  "lsp": {
    "verilog-lang-server": {
      "binary": {
        "path": "/path/to/verilog-lang-server",
        "arguments": [
          "--config",
          "/home/user/.config/verilog-lang-server/config.json"
        ]
      },
      "initialization_options": {
        "format": { "indentWidth": 4, "useTabs": false }
      }
    }
  },
  "languages": {
    "Verilog": { "language_servers": ["verilog-lang-server"] },
    "SystemVerilog": { "language_servers": ["verilog-lang-server"] }
  }
}
```

Because some editors tag `.v` files as `systemverilog`, set `"dialect": { "mode": "verilog" }` in the config file or on the GUI page to force Verilog-2005 rules for already-open documents.

### VS Code

VS Code does not include a built-in generic stdio LSP client; use your preferred generic LSP client extension (or a small extension contribution) and point its server command to the binary:

```json
{
  "verilog-lang-server.command": "/path/to/verilog-lang-server",
  "verilog-lang-server.args": [
    "--config",
    "/home/user/.config/verilog-lang-server/config.json"
  ],
  "verilog-lang-server.initializationOptions": {
    "format": { "indentWidth": 4, "useTabs": false }
  }
}
```

The exact setting names depend on the extension; the values above illustrate the command, arguments, and `initializationOptions` payload. Language IDs should be `verilog` and `systemverilog`.

## Testing & Verification

```bash
cargo build --locked
cargo test --locked
```

- R1 unit tests (`tests/unit_tests.rs`, 14 tests) and the R1 stdio E2E test (`tests/e2e_lsp.rs`, using an isolated temporary `--config`) are preserved without weakening assertions.
- `tests/config_persistence.rs`: tolerant/strict validation, two-layer priority, boundaries, atomic replace, failure preservation, immediate same-length visibility.
- `tests/formatter_tri_state.rs`: `formatted` / `unchanged` / `aborted` results and legacy API compatibility.
- `tests/http_gui_security.rs`: token/Host/Origin/Sec-Fetch-Site/OPTIONS checks, routes, 404/405, validation, disk failure, concurrent save/reset consistency.
- `tests/http_gui_limits.rs`: 8192-byte header limit, 65536/65537 body boundary, malformed/truncated HTTP, slow-connection isolation and 5s timeout, preview tri-state and validation.
- `tests/gui_lsp_live.rs`: live GUI save + LSP request hot reload (indentWidth 2 -> 6, `useTabs`, feature toggles, open-document dialect switching, reset fallback).
- `tests/cli_contract.rs`: help/exit codes, invalid combinations, occupied port, `gui` alias, `--config` > `VERILOG_LS_CONFIG` > default directory precedence for GUI and LSP.

All automated tests use temporary config paths or simulated config directories (for example `APPDATA` / `XDG_CONFIG_HOME`), and never read or write the user's real `%APPDATA%\verilog-lang-server\config.json`.

Manual smoke check of the GUI:

```bash
cargo run --locked -- --gui --port 0 --no-open --config ./tmp-config.json
```

Then open the printed URL in a browser, adjust settings/preview, click save/reset, and inspect `./tmp-config.json` (remove the temporary file afterwards).
