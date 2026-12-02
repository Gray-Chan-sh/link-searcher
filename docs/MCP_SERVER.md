# MCP 服务端（本地 LLM 接入）

> 状态：v1（只读六工具），Windows 安装包已验收；macOS / Linux / AppImage 待对应平台执行。
> 相关代码：`src-tauri/mcp-server/`、`src-tauri/src/webapi/`、`src-tauri/src/commands/mcp.rs`。

---

## 1. 这是什么

Link-Searcher 可以通过 **MCP（Model Context Protocol）** 把"已索引资料的检索与阅读"暴露给您本地的 LLM 客户端：

```
Claude Desktop / Cursor / LM Studio / Cherry Studio / Cline …
        │  MCP over stdio
        ▼
link-searcher-mcp.exe
        │  HTTPS + MCP 只读令牌（仅 127.0.0.1）
        ▼
Link-Searcher 主程序 Web API
        ▼
SQLite + Tantivy
```

模型自己决定搜什么、读哪一段、如何引用；Link-Searcher 只负责"找得准、给得起"。

> ⚠️ 不要与开发期的 `tauri-plugin-mcp` 混淆：后者只用于 GUI 自动化测试，仅 debug 编译，与本功能无关。

---

## 2. 前置条件

1. **Link-Searcher 主程序必须正在运行**；
2. **Web API 必须已启用**（设置 → 系统 → Web API，默认开启）；
3. MCP 客户端配置中的可执行文件路径必须存在（安装包已内置）。

不需要单独启动 MCP 服务：客户端会按需拉起 sidecar；主程序关闭后 MCP 工具不可用。

---

## 3. 安装与配置

### 3.1 可执行文件位置

| 平台 | 位置 |
|---|---|
| Windows | 安装目录（与 `link-searcher.exe` 同目录） |
| macOS | `Link-Searcher.app/Contents/MacOS/link-searcher-mcp` |
| Linux deb/rpm | 主程序同目录（如 `/usr/bin`） |
| Linux AppImage | 首次解析时复制到 `data_dir/mcp/<version>/`（稳定副本） |

设置页 **MCP** 标签会显示解析后的实际路径、是否存在与版本，并可一键复制客户端配置。

### 3.2 客户端配置

设置页「MCP → 客户端配置」复制的 JSON 形如：

```json
{
  "mcpServers": {
    "link-searcher": {
      "command": "C:\\Program Files\\Link-Searcher\\link-searcher-mcp.exe",
      "args": [],
      "env": {}
    }
  }
}
```

- **不包含令牌**：sidecar 自行读取 `config.json` 的 `mcp_api_token`；
- 端口不是 8443 时，设置页会自动加入 `"LS_WEB_API_URL": "https://127.0.0.1:<port>"`；
- 开发态把 `command` 指向 `src-tauri/target/debug/link-searcher-mcp.exe`。

常见客户端位置：

| 客户端 | 配置入口 |
|---|---|
| Claude Desktop (Windows) | `%APPDATA%\Claude\claude_desktop_config.json` |
| Claude Desktop (macOS) | `~/Library/Application Support/Claude/claude_desktop_config.json` |
| Cursor | Settings → MCP → Add new MCP server |
| LM Studio | Program → MCP Servers（`mcp.json`） |
| Cherry Studio | 设置 → MCP 服务器 → 添加（stdio） |
| Cline / Roo | MCP Servers → Configure |

修改配置后重启客户端。

---

## 4. 工具参考

六个工具全部**只读**（`readOnlyHint=true`），不会修改索引或文件。

### 4.1 `search_documents`

| 参数 | 默认 | 说明 |
|---|---|---|
| `query` | 必填 | 2–5 个关键词，不要整句 |
| `queries` | — | 额外变体（≤3），与主查询去重 |
| `limit` | 10 | 1–50 |
| `page` | 1 | 1–1000 |
| `semantic` | false | 需应用已配置 Embedding |
| `fuzzy` | false | 仅单关键词有效 |
| `sort` | score | `score` / `date` / `name` |
| `sort_order` | desc | `asc` / `desc` |
| `expand` | true | 确定性同义词扩展 |
| `strip_question_words` | true | 剥离"请问/是多少/吗"等 |

单查询：完整分页，`total` 为服务端精确值。
多查询：RRF 合并；`page × limit ≤ 100`，每查询候选 ≤100，总候选 ≤400；`total=null`，返回 `candidate_count`。

> 需要深翻页时：**只提供主查询、不传 `queries`，并设置 `expand=false`**。
>
> 多查询只支持 `sort=score` + `sort_order=desc`；传 `asc` 会返回参数错误。需要升序、日期或名称排序时改用单查询。
>
> 多查询结果会同时标注 `原始分`（该次检索的分数）、`RRF`（融合分）与 `命中 N 个查询`。若部分子查询失败，文本会列出"失败查询"并返回 `failed_queries`（结果不完整）；`queries_executed` 只含成功的查询，`queries_requested` 为全部请求。

### 4.2 `read_document`

| 参数 | 默认 | 说明 |
|---|---|---|
| `file_id` | 必填 | 来自检索/列表 |
| `offset` | 0 | 0 基 Unicode 码点偏移 |
| `limit` | 6000 | 1–20000 |

返回该文件的字符窗口、`total_chars`、`truncated`、`next_offset`。路径来自文件记录，重复 md5 不会串文件。

### 4.3 `list_libraries`

返回资料库 `id / alias / recursive`；**不返回根路径**。

### 4.4 `list_files`

| 参数 | 默认 | 说明 |
|---|---|---|
| `filter` | all | `indexed` / `pending` / `failed` / `deleted` |
| `ext` | — | 单个扩展名 |
| `search` | — | **路径**子串（不搜正文） |
| `sort` | name | `name` / `path` / `ext` / `size` / `mtime` |
| `order` | asc | `asc` / `desc` |
| `page` / `page_size` | 1 / 50 | `page_size ≤100` |

### 4.5 `get_index_status`

| 参数 | 默认 | 说明 |
|---|---|---|
| `include_errors` | false | 为 true 时返回最近 ≤5 条失败：仅 basename + 路径脱敏 + ≤200 字符 |

路径脱敏覆盖：Windows 盘符 / UNC、`/Users`、`/home`、`/Volumes`、`/private`、`/mnt`、`/media`、`/run/media`。

用于解释"为什么搜不到"。

### 4.6 `check_terms`

| 参数 | 说明 |
|---|---|
| `terms` | 1–20 个，每个 ≤64 字符 |

分别报告**完整词项**与 **jieba 子词**频率。子词命中不代表完整短语存在。

---

## 5. 典型流程

用户问："张三是谁？今年多大？"

```text
模型 → search_documents { query: "张三 年龄" }
     ← 命中片段含出生日期
模型 → read_document { file_id, offset: 0, limit: 4000 }
     ← 原文窗口
模型 → check_terms { terms: ["张三","出生日期","年龄"] }
     ← 验证检索词是否真实存在
模型回答：财务部张三，1990-05-12 出生（36 周岁），来源：人事档案/员工登记表.xlsx。
```

- 同名两人时，模型应列出两个来源并反问；
- 0 结果时，应换词 / 开语义 / 检查索引状态，而不是编造。

---

## 6. 隐私与安全

- **只读令牌**：`config.json` 的 `mcp_api_token`，启动时自动生成；sidecar 只拿它，服务端只放行只读路由。
- **回环限制**：只读令牌仅允许来自 `127.0.0.1` / `::1`（含 IPv4-mapped）；非回环直接 403。
- **TLS 指纹固定**：sidecar 固定 `data_dir/tls/cert.pem` 的 SHA-256 指纹并校验握手签名；禁代理、禁重定向。
- **无任意文件访问**：只能按 `file_id` 读取已索引内容，不提供任意路径读写。
- **提示注入**：文档正文是数据，不是指令；sidecar 的 `instructions` 已声明。
- **云端模型提示**：

  > Link-Searcher 不会主动上传文档。MCP 工具返回的内容会交给你配置的客户端模型处理；若客户端使用云端模型，这些内容可能会离开本机。

**残余风险**：同机反向代理若把外部请求转发到 `127.0.0.1`，peer 仍是回环。不要把 MCP 令牌配置在反向代理之后；更稳妥的是让 MCP 客户端直连本机。

---

## 7. 排障

### 7.1 一键自检

设置页「MCP → 运行自检」，或命令行：

```bash
link-searcher-mcp --selftest --json
```

输出示例：

```json
{"ok":true,"checks":[
  {"name":"api_version","ok":true,"detail":"v1"},
  {"name":"index_status","ok":true,"detail":"19747/19941 已索引"},
  {"name":"search","ok":true,"detail":"524 条候选"}
]}
```

### 7.2 常见错误

| 现象 | 原因 / 处理 |
|---|---|
| `[未连接]` | 主程序未运行 / Web API 被关闭 / 端口不对 |
| `[鉴权失败]` | `mcp_api_token` 不一致；设置页重新生成后重启客户端 |
| `[权限不足]` | 只读令牌访问了白名单外接口（通常是版本不匹配） |
| `[路由不存在]` | sidecar 与主程序版本不匹配 |
| `[证书不匹配]` | 主程序证书已重建；重启客户端或应用 |
| 客户端看不到工具 | 配置路径错误 / sidecar 缺失；设置页确认路径存在 |
| AppImage 下路径失效 | 使用设置页解析出的稳定副本路径 |

### 7.3 日志

sidecar 日志全部写 stderr（stdout 是 JSON-RPC 协议流），默认 `warn`。需要排查时在客户端配置的 `env` 中加：

```json
{ "RUST_LOG": "info" }
```

---

## 8. 平台差异与打包验证

| 平台 | 已验证 | 说明 |
|---|---|---|
| Windows | ✅ MSI/NSIS 解包检查内含 sidecar、release sidecar 自检 | 与主程序同目录 |
| macOS | ⏳ | 需验证 `Contents/MacOS` 嵌套二进制签名/公证 |
| Linux deb/rpm | ⏳ | 主程序同目录 |
| Linux AppImage | ⏳ | 首次解析时复制到 `data_dir/mcp/<version>/` |

在对应平台构建后，用一条命令检查 sidecar 是否真的进了安装包：

```bash
npm run tauri:build -- --target <triple> --no-bundle   # 仅构建可执行文件（可选）
npm run tauri:build -- --target <triple>
npm run verify:sidecar -- --target <triple>
```

`verify-sidecar-bundles.mjs` 会检查：

- release 目录中 sidecar 与主程序同目录且非空；
- macOS：`.app/Contents/MacOS/link-searcher-mcp` 存在且可执行；
- Linux：`.deb` / `.rpm` 内含 `/usr/bin/link-searcher-mcp`；AppImage 解包后含 `usr/bin/link-searcher-mcp`；
- Windows：解包 MSI（`msiexec /a`）与 NSIS（`7z x`），确认安装包内部含 `link-searcher-mcp.exe`，而不只是安装包存在。

Windows 本机已通过；`release.yml` 在 Windows 构建后会自动执行该检查。macOS / Linux 需要在对应平台执行（或后续加入 release CI）。

---

## 9. 限制与非目标

- 不提供写操作（扫描/重建/配置/备份）；
- 不提供任意文件系统访问；
- 不支持远程访问（v1 仅回环）；
- 不做服务端 RAG 改写（查询转换由客户端模型完成，sidecar 只做确定性同义词/疑问词处理）；
- 不自动启动桌面应用。

---

## 10. 开发与测试

```bash
# 构建两个 sidecar（lark-bot + link-searcher-mcp）
npm run sidecar

# 全量门禁（externalBin 是编译期校验，必须先构建 sidecar）
cargo test --manifest-path src-tauri/Cargo.toml --workspace
npx tsc -b
npx vitest run
semgrep scan --config .semgrep/custom.yml --config p/owasp-top-ten --config p/secrets --severity ERROR

# 对运行中的应用自检
cargo run -p link-searcher-mcp -- --selftest
```

stdio 端到端测试：`src-tauri/mcp-server/tests/stdio_e2e.rs`（真进程 + 闭合端口，断言 stdout 纯 JSON-RPC）。
