# VerilogLangServer

[英文文档 / English documentation](README.md)

一个使用 Rust 实现的独立 **Verilog（IEEE 1364-2005）** 与 **SystemVerilog（IEEE 1800-2017）** 语言服务器（LSP），支持关键字高亮、关键字补全、安全代码格式化，以及内置的本地配置 GUI 页面。

无需新增任何第三方依赖：GUI HTTP 服务仅使用 Rust 标准库与现有的 `serde` / `serde_json`。

## 功能特性

### 语言服务器

- **方言感知的关键字识别与语义高亮（`textDocument/semanticTokens/full`）**
  - 区分 Verilog-2005（124 个保留关键字）与 SystemVerilog-2017（248 个保留关键字）。
  - 按 LSP `languageId`（`verilog` / `systemverilog`）优先识别方言；未知 `languageId` 时按文件扩展名（`.v`/`.vh` 与 `.sv`/`.svh`）判断；默认 SystemVerilog。
  - 正确排除注释（`//`、`/* ... */`）、字符串、编译指令行（含 `\` 续行）、反引号宏名、转义标识符（`\...`）、系统任务（`$display`）以及非关键字标识符。
  - 完整支持 UTF-16 位置编码（兼容中文、非 BMP emoji、LF/CRLF）。
- **关键字补全（`textDocument/completion`）**
  - 按当前方言关键字表做大小写敏感的前缀过滤。
  - 替换整个当前单词，避免残留后缀（如 `alw|ays` -> `always_ff`）。
  - 在注释、字符串、编译指令、宏名、转义标识符与系统标识符上下文中自动抑制补全。
- **安全代码格式化（`textDocument/formatting`）**
  - 调整标准成对块的行首缩进：`module`/`endmodule`、`begin`/`end`、`case`/`casex`/`casez`/`endcase`、`function`/`endfunction`、`task`/`endtask`、`generate`/`endgenerate`、`interface`/`endinterface`、`package`/`endpackage`。
  - 保留空行、纯注释行、多行注释/字符串、编译指令行、转义标识符尾随空白、换行符（`LF`/`CRLF`）以及文件末尾换行状态。
  - 安全保护：遇到块不平衡、条件编译指令（`` `ifdef ``/`` `ifndef ``/`` `elsif ``/`` `else ``/`` `endif ``）、未闭合注释或字符串时放弃修改，保持原文不变。
  - 新增三态详细格式化结果接口（`formatted` / `unchanged` / `aborted`）驱动 GUI 预览 API；原有 `format_text` / `format_document` 签名与行为保持不变。
- **配置持久化与即时生效**
  - JSON 配置文件包含格式化选项、语言功能开关与方言覆盖模式。
  - LSP 在每次处理语义高亮、补全、格式化请求时直接重读配置文件（无缓存），因此修改（包括同长度快速改写）在下一请求立即生效，无需重启 LSP。
  - 方言模式切换对已打开文档立即生效，无需重新打开文档或重启 LSP。

### 本地配置 GUI

- `verilog-lang-server --gui`（或 `verilog-lang-server gui`）启动本地 HTTP 服务，**仅绑定** `127.0.0.1`。
- 提供自包含单页配置界面（内联 CSS/JS，无任何外链资源，断网可用）。
- 展示配置文件绝对路径、持久化状态以及损坏/非法配置文件的告警条。
- 提供 `format.indentWidth`（`1..=8`）、`format.useTabs`、`features.semanticTokens`、`features.completion`、`features.formatting` 与 `dialect.mode`（`auto` / `verilog` / `systemverilog`）表单控件。
- 提供“保存配置”与“恢复默认”按钮，并展示明确的成功/错误反馈（含字段级校验错误）。
- 内置 Verilog / SystemVerilog 实时格式化预览：可选择文件名 / `languageId` 语境，清晰展示三态（`已格式化 / formatted`、`无需变更 / unchanged`、`安全跳过 / aborted`），并在快速连续编辑时丢弃过期响应，确保最终预览始终对应最新输入。

### 后续计划（Roadmap）

- **未连接信号检测**（见 `AGENTS.md` 目标）为后续计划功能，当前版本尚未实现。
- 进一步格式化增强（端口/赋值对齐、运算符间距、自动换行）、预处理器宏展开、`` `begin_keywords `` 切换、完整 AST 诊断与跨文件索引仍留待后续版本。

## 架构概览

| 路径 | 职责 |
| --- | --- |
| `src/main.rs` | 二进制入口：CLI 解析、模式分流（stdio LSP / GUI）与退出码。 |
| `src/cli.rs` | 纯 CLI 参数解析器与用法说明文本。 |
| `src/server.rs` | LSP 循环、文档状态（`auto_dialect`）、按请求重读配置、功能开关。 |
| `src/config.rs` | 配置 Schema、宽松读取、严格校验、默认路径解析与原子持久化。 |
| `src/gui.rs` | 轻量 HTTP/1.1 服务、路由、安全校验、随机令牌生成与浏览器启动。 |
| `src/gui_page.html` | 内嵌自包含 GUI 页面（内联 CSS/JS）。 |
| `src/formatter.rs` | 缩进格式化器、三态 `format_text_detailed` 结果、兼容的 `format_text` / `format_document`。 |
| `src/dialect.rs` | 方言枚举与 `Dialect::detect(language_id, uri)` 规则。 |
| `src/lexer.rs`、`src/keywords.rs`、`src/semantic_tokens.rs`、`src/completion.rs`、`src/position.rs` | 无损词法分析、关键字表、语义高亮、补全与 UTF-16 位置映射。 |
| `tests/` | R1 单元/E2E 回归，以及配置、HTTP 安全/上限、CLI、GUI+LSP 实时联动测试。 |

## 编译与运行

直接使用系统默认 Rust 环境（无需 Python）：

```bash
cargo build --locked
cargo test --locked
```

编译产物为 `target/debug/verilog-lang-server`（`--release` 时为 `target/release/verilog-lang-server`）。默认以 `stdio` 方式作为 LSP 服务器运行。

## CLI 参数详解

| 调用形式 | 行为 |
| --- | --- |
| `verilog-lang-server` | 启动 stdio LSP 服务。 |
| `verilog-lang-server --config <path>` | 以 `<path>` 为配置文件路径启动 stdio LSP 服务。 |
| `verilog-lang-server --gui [参数]` | 启动本地 GUI HTTP 服务。 |
| `verilog-lang-server gui [参数]` | `--gui` 的等价别名。 |
| `--port <u16>` | GUI 在 `127.0.0.1` 上的监听端口；默认 `0` 自动选择空闲端口。仅 GUI 模式有效。 |
| `--no-open` | 启动后不自动打开默认浏览器。仅 GUI 模式有效。 |
| `--config <path>` | 指定 LSP 或 GUI 模式使用的配置文件路径。 |
| `-h`、`--help` | 打印用法说明并以退出码 `0` 退出。 |
| `--port=<u16>`、`--config=<path>` | 同时支持等号形式参数。 |

**配置文件路径优先级：** CLI `--config` > 环境变量 `VERILOG_LS_CONFIG` > 系统默认目录。

**系统默认配置路径：**

- Windows：`%APPDATA%\verilog-lang-server\config.json`
- macOS / Linux：`$XDG_CONFIG_HOME/verilog-lang-server/config.json`；若 `XDG_CONFIG_HOME` 未设置或为空，则为 `$HOME/.config/verilog-lang-server/config.json`。

GUI 成功启动后，会向 stdout 输出包含完整访问 URL 的行（例如 `Verilog Language Server GUI: http://127.0.0.1:51234/`）并立即 flush。未传入 `--no-open` 时会尝试打开系统默认浏览器（Windows 使用 `cmd /C start "" <url>`，macOS 使用 `open`，Linux 使用 `xdg-open`）；打开失败仅向 stderr 输出告警，不会退出。

**错误处理：** 未传 `--gui`/`gui` 却单独传 `--port` 或 `--no-open`、未知参数、缺失参数值、非法端口（`abc`、`-1`、`65536` 等）以及端口被占用时，均向 stderr 输出可读错误并以非零退出码退出。

## 配置文件说明

默认内容：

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

| 字段 | 类型 | 合法值 | 默认值 |
| --- | --- | --- | --- |
| `format.indentWidth` | 整数 | `1..=8`（`0`、`9`、负数、浮点数、字符串、`null` 非法） | `4` |
| `format.useTabs` | 布尔 | `true` / `false` | `false` |
| `features.semanticTokens` | 布尔 | `true` / `false` | `true` |
| `features.completion` | 布尔 | `true` / `false` | `true` |
| `features.formatting` | 布尔 | `true` / `false` | `true` |
| `dialect.mode` | 字符串 | 精确匹配 `"auto"` / `"verilog"` / `"systemverilog"` | `"auto"` |

### 宽松读取与严格写入

- **读取（LSP、GUI 展示）：宽松。** 文件不存在表示没有持久化覆盖；JSON 损坏或根节点不是对象时忽略该文件并给出可读告警；部分字段合法、部分缺失或非法时，合法字段生效，缺失/非法字段逐项回落；读取时忽略未知字段。
- **写入（`PUT /api/config`、`POST /api/config`）：严格。** 必须包含三个分组及全部字段；缺失字段、任意层级的未知字段、类型错误、范围越界与非法方言模式均返回 `400` 及字段列表；校验失败时不写盘。

### 格式化两层优先级

`format.indentWidth` 与 `format.useTabs` 逐字段独立计算：

1. **基线层（保持 R1 行为）：**
   - `initializationOptions.format.<字段>` 为有效值时采用该值。
   - 若提供了非 `null` 的非法值，则回落内置默认（`4` / `false`），**不会**继续回落到请求的 `FormattingOptions`。
   - 若缺失或为 `null`，则采用 LSP 请求 `FormattingOptions`：`tabSize` 在 `1..=8` 内有效（否则 `4`），`useTabs = !insertSpaces`。
2. **持久化覆盖层：**
   - 持久化配置文件存在且该字段有效时，用持久化值覆盖基线层结果。
   - 文件不存在、损坏或该字段缺失/非法时，保留基线层结果。

> **重要提示：** 通过 GUI 保存完整配置会把 `format.indentWidth` 与 `format.useTabs` 写入磁盘，因此这两个字段将覆盖编辑器的缩进设置（即使只修改了功能开关）。点击 **恢复默认 / Reset** 会删除持久化文件，立即回退到编辑器 / `initializationOptions` / `FormattingOptions` 优先级。

### 语言功能开关

各项默认开启。持久化开关为 `false` 时，对应 LSP 请求立即返回空结果：`semanticTokens/full` -> `data: []`，`completion` -> `[]`，`formatting` -> `[]`。切回开启后下一请求恢复正常。

### 方言模式

- `"auto"`：沿用 `Dialect::detect(languageId, uri)` 规则（先看显式 `languageId`，再看 `.v`/`.vh` 与 `.sv`/`.svh` 扩展名，默认 SystemVerilog）。
- `"verilog"` / `"systemverilog"`：对语义高亮、补全与格式化强制使用指定方言。
- 每个已打开文档保留其自动检测方言 `auto_dialect`，每次请求按最新持久化模式动态计算有效方言。因此不重启 LSP、不重新打开文档即可切换强制方言，并在切回 `"auto"` 后恢复自动识别；也可用于解决编辑器将 `.v` 统一标为 `systemverilog` 的问题。

### 原子持久化

- 写入会自动创建父目录，在同目录创建唯一临时文件，写入并 `flush`/`sync_all` 后原子替换目标文件。
- Windows 使用 `MoveFileExW`（`MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH`）原语；若替换失败（如目标只读或路径冲突），清理临时文件、返回 `500`，并保证原有文件字节完全不变。绝不先删旧文件再写入。
- GUI 的写入与重置操作通过 `Mutex` 串行化；并发保存/重置后磁盘状态必为“文件不存在”或“某一次完整合法保存的结果”。

## GUI 配置页面与安全机制

- **监听地址：** 仅绑定 `127.0.0.1`。
- **固定上限与超时：** 请求头 ≤ `8192` 字节（超限 `431`）；请求体 ≤ `65536` 字节（超限 `413`）；单连接读写超时 `5` 秒；最大 `16` 个并发连接（超出返回 `503`）。
- **畸形 HTTP：** 返回 `400` 并断开连接，服务保持存活。
- **Host 校验（全部请求）：** `Host` 必须精确匹配 `127.0.0.1:<port>` 或 `localhost:<port>`（主机名不区分大小写），否则 `403`。
- **跨站防护（全部 `/api/*` 与 `OPTIONS`）：**
  - 若携带 `Origin`，必须与实际 `Host` 精确配对为 `http://<实际 Host>`（如 Host 为 `127.0.0.1:<port>` 时 Origin 必须为 `http://127.0.0.1:<port>`；`localhost` 与 `127.0.0.1` 交叉组合一律拒绝）；其他来源、`null`、错误协议或端口均返回 `403`。
  - 若携带 `Sec-Fetch-Site`，必须为 `same-origin` 或 `none`，否则 `403`。
  - 跨站 `OPTIONS` 预检先被来源校验拒为 `403`；合法同源 `OPTIONS` 返回 `405 Method Not Allowed`。
  - 永不输出任何 `Access-Control-Allow-*` 响应头。
- **每进程随机令牌：** 启动时生成 256 位随机 `X-Vls-Token`（64 位小写十六进制串），内嵌于 `GET /` 页面并随 `GET /api/config` 响应头 `X-Vls-Token` 返回。`PUT /api/config`、`POST /api/config`、`POST /api/config/reset` 强制校验 `X-Vls-Token`，缺失或不匹配返回 `403` 且磁盘零副作用。无 `Origin` 的本地客户端可先通过 `GET /api/config` 或 `GET /` 获取令牌后调用。
- **浏览器启动：** 仅在启动时且未传 `--no-open` 时尝试打开；失败仅向 stderr 输出告警。

### HTTP API

所有响应均带 `Content-Type`（HTML 为 `text/html; charset=utf-8`，JSON 为 `application/json; charset=utf-8`）。

| 方法与路径 | 请求体 | 成功响应 | 错误响应 |
| --- | --- | --- | --- |
| `GET /` | 无 | `200`，内嵌令牌的自包含配置页面 HTML | `403` Host 非法 |
| `GET /api/config` | 无 | `200`，附响应头 `X-Vls-Token`；JSON：`{ "configPath": "<绝对路径>", "persisted": bool, "config": {...}, "warning": string \| null }` | `403` Host/Origin/Sec-Fetch-Site 非法 |
| `PUT /api/config`（兼容 `POST /api/config`） | 严格完整配置 JSON | 原子写入后 `200`，返回与 GET 相同结构（`persisted: true`、`warning: null`） | `403` 安全/令牌；`400` `{ "error", "fields" }`；`413`；`500` `{ "error" }`（旧文件保持完整） |
| `POST /api/config/reset` | 无/空 | 删除持久化文件（若存在）后 `200`，返回默认配置 JSON（`persisted: false`、`warning: null`） | `400` 截断或非空请求体；`403` 安全/令牌；`413` 请求体超限；`500` 删除失败 |
| `POST /api/preview` | `{ "code": string, "format": { "indentWidth": 1..=8, "useTabs": bool }, "dialect": { "mode": "auto"\|"verilog"\|"systemverilog" }, "filename"?: string（默认 "preview.sv"）, "languageId"?: string（默认 ""） }` | `200` `{ "status": "formatted"\|"unchanged"\|"aborted", "formatted": string, "changed": bool, "aborted": bool }`，绝不写盘 | `403` 安全；`400` 参数非法；`413` |
| 未知路径 | 任意 | — | `404` |
| 不支持的方法 | 任意 | — | `405` |

`POST /api/config/reset` 仅接受空请求体（无 body 或 `Content-Length: 0`）。截断报文或非空请求体返回 `400`，不删除也不修改配置文件；请求体超过 `65536` 字节返回 `413`，同样无磁盘副作用。

预览三态语义：

- `formatted`：`changed=true`、`aborted=false`，`formatted` 为格式化后文本。
- `unchanged`：`changed=false`、`aborted=false`，`formatted` 为原文（含空输入与已格式化文本）。
- `aborted`：`changed=false`、`aborted=true`，`formatted` 为原文（安全保护跳过，如块不平衡或包含 `` `ifdef ``）。

当 `dialect.mode` 为 `"auto"` 时，预览按 `Dialect::detect(languageId, filename)` 确定方言（默认 `filename = "preview.sv"` -> SystemVerilog）。

## GUI 配置页面使用说明

可使用显式或隔离配置路径启动 GUI：

```bash
verilog-lang-server --gui --config /path/to/config.json
# 或
verilog-lang-server gui
```

在浏览器中打开 stdout 输出的 URL（未传 `--no-open` 时会自动打开）。页面包含：

1. 配置文件绝对路径、持久化状态（`已持久化` / `未持久化`）以及损坏或非法配置的告警条。
2. `indentWidth`、`useTabs`、功能开关与方言模式控件，以及“保存配置”“恢复默认”按钮和成功/错误反馈。
3. 代码、文件名与 `languageId` 实时预览区；调整格式化或方言设置会立即刷新预览及三态标签。快速连续编辑时过期响应会被丢弃，始终展示最新输入对应的结果。

## 编辑器集成示例

服务器使用标准 `stdio` LSP 协议。建议在编辑器配置中显式传入 `--config`（或设置 `VERILOG_LS_CONFIG`），以与系统默认配置文件隔离。

### Neovim（`lspconfig` / 内置 `vim.lsp`）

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

在 `settings.json` 中：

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

部分编辑器会把 `.v` 文件标为 `systemverilog`；可在配置文件中或 GUI 页面将 `"dialect": { "mode": "verilog" }` 设为强制 Verilog-2005，对已打开文档立即生效。

### VS Code

VS Code 未内置通用 stdio LSP 客户端；可使用常用的通用 LSP 客户端扩展（或编写轻量扩展），将服务器命令指向本二进制：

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

具体设置键名取决于所选扩展；上述值展示命令、参数与 `initializationOptions` 载荷。语言 ID 应使用 `verilog` 与 `systemverilog`。

## 测试与验证

```bash
cargo build --locked
cargo test --locked
```

- R1 原有 14 项单元测试（`tests/unit_tests.rs`）与 1 项 stdio LSP 端到端测试（`tests/e2e_lsp.rs`，已使用独立临时 `--config` / `VERILOG_LS_CONFIG` 隔离）全部保留且未弱化任何断言。
- `tests/config_persistence.rs`：宽松/严格校验、两层优先级、边界值、原子替换、失败保留旧文件、同长度改写即时可见。
- `tests/formatter_tri_state.rs`：`formatted` / `unchanged` / `aborted` 三态与既有 API 兼容性。
- `tests/http_gui_security.rs`：令牌/Host/Origin/Sec-Fetch-Site/OPTIONS 校验、路由、404/405、参数校验、写盘失败、并发保存/重置一致性。
- `tests/http_gui_limits.rs`：8192 字节请求头上限、65536/65537 请求体边界、畸形/截断 HTTP、慢连接隔离与 5 秒超时、预览三态与校验。
- `tests/gui_lsp_live.rs`：GUI 保存与 LSP 请求实时联动（indentWidth 2 -> 6、`useTabs`、功能开关、已打开文档方言切换、重置回落）。
- `tests/cli_contract.rs`：帮助/退出码、非法参数组合、端口占用、`gui` 别名，以及 GUI 与 LSP 的 `--config` > `VERILOG_LS_CONFIG` > 默认目录优先级。

所有自动化测试均使用临时配置路径或模拟配置目录（如 `APPDATA` / `XDG_CONFIG_HOME`），绝不读写用户真实的 `%APPDATA%\verilog-lang-server\config.json`。

手动快速验证 GUI：

```bash
cargo run --locked -- --gui --port 0 --no-open --config ./tmp-config.json
```

随后在浏览器打开输出的 URL，调整设置与预览、点击保存/恢复默认，并检查 `./tmp-config.json`（验证完成后删除临时文件）。
