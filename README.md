# VerilogLangServer

[中文文档 / Chinese documentation](README_ZH.md)

**A Verilog/SystemVerilog**  Language Server (LSP).

## Features

- **Semantic highlighting**: dialect-aware keyword tokens by default (only keywords; macros and system tasks are not mis-highlighted). Enable fine-grained 8-class semantic tokens (`features.semanticTokensEnhanced`: keyword, type, parameter, variable, property, macro, function, class) to color macros as `MACRO` and system tasks/functions as `FUNCTION`, while correctly ignoring comments, strings, and non-macro directives.
- **Keyword completion**: dialect-aware keyword completion plus context-aware workspace completion: mid-line macro names, named port connections inside instantiations, module-local symbols with shadowing, and module item instantiation templates.
- **Safe refactoring**: `textDocument/prepareRename` + `textDocument/rename` for modules, ports, signals, parameters, locals, functions/tasks, and macros with strict conservative safety checks; quick fixes (`textDocument/codeAction`) for missing named ports, undriven nets, and isolated unused signals.
- **Code formatting**: safe indentation for standard blocks (`module`, `begin`/`end`, `case`, `function`, `task`, `generate`, `interface`, `package`) with configurable indentation width and tabs; optional advanced formatting (`alignPorts`, `alignAssignments`, `spaceAroundOperators`, `indentComments`, `alignComments`) and `textDocument/rangeFormatting`. Unsafe or unbalanced inputs are left unchanged.
- **Static diagnostics** (`textDocument/publishDiagnostics`):
  - `VLS001` — block mismatch or unclosed block
  - `VLS002` — unclosed block comment or string
  - `VLS003` — signal / `output` port is never driven
  - `VLS004` — signal / `input` port is never read
  - `VLS005` — unconnected or missing instantiation port
  - `VLS006` — too many positional arguments on a known submodule
  - Multi-file workspace indexing (multiple roots, `filelist.f`, `includePaths`, `` `include `` targets, open-document overlay) with cross-file module-signature diagnostics refresh.
- **Code navigation** (`features.navigation`): `textDocument/documentSymbol`, `workspace/symbol`, `textDocument/hover`, `textDocument/definition`, and `textDocument/references` for modules, ports, signals, parameters, local scopes, functions/tasks, macros, and `` `include `` paths.
- **Dialect modes**: `auto`, forced `verilog`, or forced `systemverilog`, applied immediately to open documents.
- **Persistent configuration + local GUI**: adjust formatting, feature switches (including navigation and refactor), workspace indexing, and dialect mode in the browser, with live preview; saved settings take effect on the next LSP event/request without restarting.

## Build & Run

Use the Rust toolchain directly (no Python or other tools required):

```bash
cargo build --locked
cargo test --locked
```

The binary is `target/debug/verilog-lang-server` (or `target/release/verilog-lang-server` with `--release`). By default it runs as a `stdio` LSP server.

## CLI Usage

| Command | Description |
| --- | --- |
| `verilog-lang-server` | Start the stdio LSP server. |
| `verilog-lang-server --config <path>` | Start the LSP server with a specific config file. |
| `verilog-lang-server --gui [options]` | Start the local configuration GUI. |
| `verilog-lang-server gui [options]` | Alias for `--gui`. |
| `--port <u16>` | GUI port on `127.0.0.1`; default `0` selects a free port. |
| `--no-open` | Do not open the browser automatically. |
| `-h`, `--help` | Print usage and exit with code `0`. |

Config file path priority: `--config` > `VERILOG_LS_CONFIG` > `config.json` in the same directory as the `verilog-lang-server` executable.

## Using the Configuration GUI

```bash
verilog-lang-server --gui --config /path/to/config.json
# or
verilog-lang-server gui
```

A line with the full URL (for example `http://127.0.0.1:<port>/`) is printed to stdout; the default browser opens automatically unless `--no-open` is passed. The page lets you:

- View the config file path, persisted status, and any invalid-file warning.
- Set `indentWidth`, `useTabs`, `alignPorts`, `alignAssignments`, `spaceAroundOperators`, `indentComments`, `alignComments`, feature switches (`semanticTokens`, `semanticTokensEnhanced`, `completion`, `formatting`, `diagnostics`, `navigation`, `refactor`), dialect mode, and workspace indexing (`workspace.includePaths`, `workspace.filelist`).
- **Save** the full config, or **Reset** to defaults (deletes the persisted config file).
- Edit Verilog / SystemVerilog code in the live preview area with filename / `languageId` context and see `formatted` / `unchanged` / `aborted` status.

Saving writes `format.*` options (`indentWidth`, `useTabs`, `alignPorts`, `alignAssignments`, `spaceAroundOperators`, `indentComments`, `alignComments`) to the config file, so they override the editor's indentation settings. Resetting deletes the file and restores editor priority.

## Configuration File

```json
{
  "format": {
    "indentWidth": 4,
    "useTabs": false,
    "alignPorts": false,
    "alignAssignments": false,
    "spaceAroundOperators": false,
    "indentComments": false,
    "alignComments": false
  },
  "features": {
    "semanticTokens": true,
    "semanticTokensEnhanced": false,
    "completion": true,
    "formatting": true,
    "diagnostics": true,
    "navigation": true,
    "refactor": true
  },
  "dialect": {
    "mode": "auto"
  },
  "workspace": {
    "includePaths": [],
    "filelist": ""
  }
}
```

| Field | Values | Default |
| --- | --- | --- |
| `format.indentWidth` | integer `1..=8` | `4` |
| `format.useTabs` | `true` / `false` | `false` |
| `format.alignPorts` | `true` / `false` (optional in older configs) | `false` |
| `format.alignAssignments` | `true` / `false` (optional in older configs) | `false` |
| `format.spaceAroundOperators` | `true` / `false` (optional in older configs) | `false` |
| `format.indentComments` | `true` / `false` (optional in older configs) | `false` |
| `format.alignComments` | `true` / `false` (optional in older configs) | `false` |
| `features.semanticTokens` | `true` / `false` | `true` |
| `features.semanticTokensEnhanced` | `true` / `false` (optional in older configs) | `false` |
| `features.completion` | `true` / `false` | `true` |
| `features.formatting` | `true` / `false` | `true` |
| `features.diagnostics` | `true` / `false` (optional in older configs) | `true` |
| `features.navigation` | `true` / `false` (optional in older configs) | `true` |
| `features.refactor` | `true` / `false` (optional in older configs) | `true` |
| `dialect.mode` | `"auto"` / `"verilog"` / `"systemverilog"` | `"auto"` |
| `workspace.includePaths` | string array, up to 64 non-empty paths (relative to each workspace root) | `[]` |
| `workspace.filelist` | path to a filelist (`""` disables; `+incdir+`, `-I`, source paths, quoted paths supported) | `""` |

Formatting priority: valid persisted `format` fields override `initializationOptions.format` (if valid) > LSP formatting request options (`indentWidth`/`useTabs` only) > built-in default. `indentComments`/`alignComments` are read only from the config file and `initializationOptions.format`, never from LSP `FormattingOptions.properties`. Other switches, `dialect.mode`, and `workspace` are read from the config file on every LSP event/request, so changes take effect immediately without restarting (workspace changes rebuild the index and refresh affected diagnostics).

## Editor Integration

### Neovim

```lua
vim.lsp.start({
  name = "verilog-lang-server",
  cmd = {
    "/path/to/verilog-lang-server",
    "--config", vim.fn.expand("~/.config/verilog-lang-server/config.json"),
  },
  init_options = {
    format = { indentWidth = 4, useTabs = false },
  },
  root_dir = vim.fn.getcwd(),
})
```

### Zed

```json
{
  "lsp": {
    "verilog-lang-server": {
      "binary": {
        "path": "/path/to/verilog-lang-server",
        "arguments": ["--config", "/home/user/.config/verilog-lang-server/config.json"]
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

If your editor tags `.v` files as `systemverilog`, set `"dialect": { "mode": "verilog" }` in the config file or via the GUI.

### VS Code

Use a generic LSP client extension (VS Code has no built-in generic stdio LSP client) and point it at the binary with the `--config` argument:

```json
{
  "verilog-lang-server.command": "/path/to/verilog-lang-server",
  "verilog-lang-server.args": ["--config", "/home/user/.config/verilog-lang-server/config.json"],
  "verilog-lang-server.initializationOptions": {
    "format": { "indentWidth": 4, "useTabs": false }
  }
}
```

The exact setting names depend on the extension; use language IDs `verilog` and `systemverilog`.

## License

MIT License — see [LICENSE](LICENSE).
