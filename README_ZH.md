# VerilogLangServer

[英文文档 / English documentation](README.md)

**Verilog/SystemVerilog** 语言服务器。

## 功能特性

- **语义高亮**：默认按方言仅高亮关键字（不会误着色宏或系统任务）；启用 `features.semanticTokensEnhanced` 后提供细粒度 8 类高亮（关键字、类型、参数、变量、属性、宏、函数、类），宏着色为 `MACRO`、系统任务/函数着色为 `FUNCTION`，并正确忽略注释、字符串与非宏编译指令。
- **关键字补全**：按方言提供关键字补全，并支持上下文智能补全：行中宏名、例化命名端口、模块内符号（含局部遮蔽）与模块项起点例化模板。
- **安全重构**：支持 `textDocument/prepareRename` + `textDocument/rename`（模块、端口、信号、参数、局部变量、`function`/`task` 与宏，保守安全校验）；支持 `textDocument/codeAction` 快速修复（缺失命名端口、未驱动网络、孤立未使用信号）。
- **代码格式化**：为标准块（`module`、`begin`/`end`、`case`、`function`、`task`、`generate`、`interface`、`package`）安全调整缩进，支持缩进宽度与 Tab 配置；可选高级格式化（`alignPorts`、`alignAssignments`、`spaceAroundOperators`、`indentComments`、`alignComments`）与 `textDocument/rangeFormatting` 范围格式化。不平衡或不安全输入保持原文不变。
- **静态诊断**（`textDocument/publishDiagnostics`）：
  - `VLS001` — 块不匹配或未闭合块
  - `VLS002` — 未闭合块注释或字符串
  - `VLS003` — 信号 / `output` 端口无驱动
  - `VLS004` — 信号 / `input` 端口无读取
  - `VLS005` — 未连接或缺失的例化端口
  - `VLS006` — 已知子模块位置参数过多
  - 多文件工作区索引（多根目录、`filelist.f`、`includePaths`、`` `include `` 目标入库与打开文档内存覆盖），并在跨文件模块签名变化时精准刷新诊断。
- **代码导航**（`features.navigation`）：`textDocument/documentSymbol`、`workspace/symbol`、`textDocument/hover`、`textDocument/definition`、`textDocument/references`，支持模块、端口、信号、参数、局部作用域、`function`/`task`、宏与 `` `include `` 路径。
- **方言模式**：`auto`、强制 `verilog` 或强制 `systemverilog`，对已打开文档立即生效。
- **配置持久化与本地 GUI**：在浏览器中调整格式化选项、功能开关（含导航与重构）、工程索引与方言模式并实时预览；保存后在下一 LSP 事件/请求即时生效，无需重启。

## 编译与运行

直接使用 Rust 工具链（无需 Python 等其他工具）：

```bash
cargo build --locked
cargo test --locked
```

编译产物为 `target/debug/verilog-lang-server`（`--release` 时为 `target/release/verilog-lang-server`）。默认以 `stdio` 方式作为 LSP 服务器运行。

## CLI 用法

| 命令 | 说明 |
| --- | --- |
| `verilog-lang-server` | 启动 stdio LSP 服务。 |
| `verilog-lang-server --config <path>` | 使用指定配置文件启动 LSP 服务。 |
| `verilog-lang-server --gui [参数]` | 启动本地配置 GUI。 |
| `verilog-lang-server gui [参数]` | `--gui` 的等价别名。 |
| `--port <u16>` | GUI 在 `127.0.0.1` 上的监听端口；默认 `0` 自动选择空闲端口。 |
| `--no-open` | 不自动打开浏览器。 |
| `-h`、`--help` | 打印用法并以退出码 `0` 退出。 |

配置文件路径优先级：`--config` > `VERILOG_LS_CONFIG` > `verilog-lang-server` 可执行文件所在目录下的 `config.json`。

## 使用配置 GUI

```bash
verilog-lang-server --gui --config /path/to/config.json
# 或
verilog-lang-server gui
```

启动后会向 stdout 输出完整访问 URL（例如 `http://127.0.0.1:<port>/`）；未传 `--no-open` 时会自动打开默认浏览器。页面可执行以下操作：

- 查看配置文件路径、持久化状态与非法配置告警。
- 设置 `indentWidth`、`useTabs`、`alignPorts`、`alignAssignments`、`spaceAroundOperators`、`indentComments`、`alignComments`、功能开关（`semanticTokens`、`semanticTokensEnhanced`、`completion`、`formatting`、`diagnostics`、`navigation`、`refactor`）、方言模式与工程索引（`workspace.includePaths`、`workspace.filelist`）。
- 点击**保存**写入完整配置，或点击**恢复默认**删除持久化配置文件并恢复默认值。
- 在实时预览区编辑 Verilog / SystemVerilog 代码，选择文件名 / `languageId` 语境，查看 `formatted` / `unchanged` / `aborted` 三态预览结果。

保存完整配置会把 `format.*` 选项（`indentWidth`、`useTabs`、`alignPorts`、`alignAssignments`、`spaceAroundOperators`、`indentComments`、`alignComments`）写入配置文件，因此会覆盖编辑器的缩进设置；点击“恢复默认”删除该文件后即恢复编辑器优先级。

## 配置文件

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

| 字段 | 取值 | 默认值 |
| --- | --- | --- |
| `format.indentWidth` | 整数 `1..=8` | `4` |
| `format.useTabs` | `true` / `false` | `false` |
| `format.alignPorts` | `true` / `false`（旧配置可省略） | `false` |
| `format.alignAssignments` | `true` / `false`（旧配置可省略） | `false` |
| `format.spaceAroundOperators` | `true` / `false`（旧配置可省略） | `false` |
| `format.indentComments` | `true` / `false`（旧配置可省略） | `false` |
| `format.alignComments` | `true` / `false`（旧配置可省略） | `false` |
| `features.semanticTokens` | `true` / `false` | `true` |
| `features.semanticTokensEnhanced` | `true` / `false`（旧配置可省略） | `false` |
| `features.completion` | `true` / `false` | `true` |
| `features.formatting` | `true` / `false` | `true` |
| `features.diagnostics` | `true` / `false`（旧配置可省略） | `true` |
| `features.navigation` | `true` / `false`（旧配置可省略） | `true` |
| `features.refactor` | `true` / `false`（旧配置可省略） | `true` |
| `dialect.mode` | `"auto"` / `"verilog"` / `"systemverilog"` | `"auto"` |
| `workspace.includePaths` | 字符串数组，最多 64 项非空路径（相对各工作区根目录） | `[]` |
| `workspace.filelist` | 文件列表路径（`""` 表示未配置；支持 `+incdir+`、`-I`、源路径与引号路径） | `""` |

格式化优先级：持久化配置中有效的 `format` 字段 > `initializationOptions.format`（有效时）> LSP 格式化请求选项（仅 `indentWidth`/`useTabs`）> 内置默认。`indentComments`/`alignComments` 仅读取配置文件与 `initializationOptions.format`，不读取 LSP `FormattingOptions.properties`。其余功能开关、`dialect.mode` 与 `workspace` 在每次 LSP 事件/请求时重新读取配置文件，修改后即时生效，无需重启（工作区配置变化会重建索引并刷新受影响的诊断）。

## 编辑器接入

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

如果编辑器把 `.v` 文件标为 `systemverilog`，可在配置文件或 GUI 中设置 `"dialect": { "mode": "verilog" }`。

### VS Code

使用通用 LSP 客户端扩展（VS Code 未内置通用 stdio LSP 客户端），将服务器命令指向本二进制并传入 `--config`：

```json
{
  "verilog-lang-server.command": "/path/to/verilog-lang-server",
  "verilog-lang-server.args": ["--config", "/home/user/.config/verilog-lang-server/config.json"],
  "verilog-lang-server.initializationOptions": {
    "format": { "indentWidth": 4, "useTabs": false }
  }
}
```

具体设置键名取决于所选扩展；语言 ID 使用 `verilog` 与 `systemverilog`。

## 许可证

MIT License — 详见 [LICENSE](LICENSE)。
