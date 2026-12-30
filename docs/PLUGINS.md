# `pica` 插件开发与 OpenCode 桥接指南

`pica` 将第三方鉴权、自定义协议适配与企业私有网关能力收敛在**进程隔离 + 显式注册 + 强哈希校验**的插件架构之中，确保核心 `pica` 网关始终保持单一纯 Rust 二进制、零内置 JS/Python 运行时、零静默拉包的安全基线。

本文档包含两部分：
1. **原生 `pica-plugin` 协议与开发规范**（含 `http.fetch` / `http.chunk` 原生 HTTP 透传能力）。
2. **`pica-opencode-bridge` 独立桥接插件配置、安全边界与兼容性说明**。

---

## 第一部分：原生 `pica-plugin` 开发指南

任何可读写 `stdin`/`stdout` 的本地可执行程序（Rust / Go / Python / Node.js 等）均可作为 `pica` 插件运行。开箱即用脚手架位于 [`examples/pica-plugin-starter/`](../examples/pica-plugin-starter/)。

### 1. 安全基线（宿主强制执行）

1. **显式注册，零自动下载**：插件必须由用户通过 `pica plugin add` 或 Web 控制台显式配置可执行文件路径，宿主永不执行 `npm install` 或拉取远端包。
2. **启动前 Fail-Closed SHA-256 校验**：每次启动子进程前，`pica-plugin` 都会以安全 inode 检查（防止 stat-to-open TOCTOU、拒绝符号链接）与恒定时间比对校验 `entry.sha256`。若同目录存在 `SHA256SUMS`，还会按清单递归校验全部关联文件。源码变更后需重新注册或更新哈希。
3. **环境变量清洗（`env_clear()`）**：子进程启动时先清空全部环境变量，仅保留最小白名单：
   - Unix：`PATH`, `HOME`, `TMPDIR`, `PICA_HOME`, `XDG_CONFIG_HOME`, `ZDOTDIR`, `SHELL`
   - Windows：`PATH`, `HOME`, `TMPDIR`, `PICA_HOME`, `USERPROFILE`, `SYSTEMROOT`, `WINDIR`, `APPDATA`, `LOCALAPPDATA`, `TEMP`, `TMP`, `PATHEXT`, `COMSPEC`
   - 额外注入：`PICA_PLUGIN_ID`
   - `pica` Vault 密钥与其他 Provider 的 API Key **绝不会**透传给插件。
4. **仅接收归属流量**：插件只能收到路由至对应 `ProviderKind::Plugin` 的已脱敏请求，无法窥探其他 Provider 流量或全局配置。

### 2. 传输格式（JSON-RPC 2.0 NDJSON over stdio）

- **单行定界**：每条消息均为单行 UTF-8 JSON（`\n` 结尾），单行上限 `MAX_NDJSON_LINE_BYTES = 16 MiB`。
- **stdout 纯净约束**：插件所有调试日志**必须**写入 `stderr`（宿主将其捕获至 4 KiB 环形缓冲用于报错诊断），严禁向 `stdout` 打印非 JSON-RPC 2.0 帧。
- **进程池与并发流隔离**：宿主为每个已校验 `(id, sha256, executable, args)` 复用持久子进程；当同一插件并发多个流式请求（`chat.send` 或 `http.fetch`）时，宿主自动派生隔离的临时子进程，防止无 `id` 的通知帧交织。

### 3. 标准 JSON-RPC 方法清单

| 方法 | 请求 `params` | 返回 `result` / 流式通知 | 超时默认值 |
| :--- | :--- | :--- | :--- |
| `plugin.manifest` | `null` | `PluginManifest` | 30s |
| `auth.status` | `null` | `PluginAuthStatus` | 30s |
| `auth.login` | `null` 或 `object` | `PluginAuthStatus` | 120s |
| `models.list` | `null` 或 `object` | `PluginModel[]` | 30s |
| `quota.fetch` | `null` | `QuotaSignal[]` | 30s |
| `chat.send` | `PluginChatRequest` | 持续发出 `stream.chunk` 通知，结束返回 `{ ok: true }` | 120s（逐帧重置） |
| `http.fetch` | `PluginHttpFetchRequest` | 持续发出 `http.chunk` 通知，结束返回 `{ ok: true }`（或一元兜底） | 120s（逐帧重置） |

#### `plugin.manifest`

```json
{
  "id": "my-plugin",
  "name": "My Plugin",
  "version": "0.1.0",
  "protocol_version": 1,
  "providers": ["my-provider"],
  "supports_quota": false,
  "supports_login": true,
  "supports_http_fetch": true
}
```

- `supports_http_fetch` 默认为 `false`（向后兼容旧插件）。
- 设为 `true` 时，`pica-gateway` 优先通过 `http.fetch` 调度该插件，而非 `chat.send`。

### 4. 原生 HTTP 透传：`http.fetch` 与 `http.chunk`

当插件主要负责**动态鉴权、签名或 URL 改写**（而非自行重建 LLM 消息协议）时，应启用 `supports_http_fetch: true`。此时：
- `pica-gateway` 继续负责入口/出口多协议互转（`pica-proto`）、隐私脱敏与还原（`pica-redact` / `EventRestorer`）、Prompt 缓存亲和与 `ratelimit-*` 响应头解析。
- 插件仅负责拿到序列化后的协议请求（URL、Headers、原始 `body_base64`），补充凭证/签名并透传至上游 HTTP 接口。
- 对于 `ProviderKind::Plugin`，若 Provider 的 `base_url` 为空，`pica-gateway` 会使用哨兵 URL `https://plugin.local/<upstream_path>`，由插件将其重写为真实目标地址；且 `pica-gateway` **绝不会**把 Vault 中的任何 `api_key` 写入 `PluginHttpFetchRequest.headers`。

#### `http.fetch` 请求结构（`PluginHttpFetchRequest`）

```json
{
  "jsonrpc": "2.0",
  "id": 42,
  "method": "http.fetch",
  "params": {
    "provider_id": "my-provider",
    "model": "model-1",
    "method": "POST",
    "url": "https://plugin.local/v1/chat/completions",
    "headers": {
      "content-type": "application/json"
    },
    "body_base64": "eyJtb2RlbCI6Im1vZGVsLTEifQ==",
    "stream": true,
    "timeout_ms": 60000
  }
}
```

#### `http.chunk` 流式通知与帧序不变量

流式响应期间，插件向 `stdout` 发送无 `id` 的 `http.chunk` 通知：

1. **首帧必须是 `head`**（除非先发出 `error`）：
   ```json
   {"jsonrpc":"2.0","method":"http.chunk","params":{"type":"head","status":200,"headers":{"content-type":"text/event-stream"}}}
   ```
2. **随后发送零至多个 `body_chunk`**（原始二进制切片经 Base64 编码）：
   ```json
   {"jsonrpc":"2.0","method":"http.chunk","params":{"type":"body_chunk","data_base64":"ZGF0YToge30KCg=="}}
   ```
3. **正常结束发送 `end` 并返回 RPC 结果 `{ "ok": true }`**（错误时发送 `error`）：
   ```json
   {"jsonrpc":"2.0","method":"http.chunk","params":{"type":"end"}}
   {"jsonrpc":"2.0","id":42,"result":{"ok":true}}
   ```
   错误帧格式：
   ```json
   {"jsonrpc":"2.0","method":"http.chunk","params":{"type":"error","message":"upstream timeout","status_code":504}}
   ```

> **严格帧序校验（Fail-Closed）**：`pica-plugin` 宿主强制要求 `head` 必须最先到达；若 `body_chunk`/`end` 先于 `head` 到达、重复发送 `head`、或流结束仍未收到 `head`，宿主将以 `ProtocolError`（网关映射为 `502 Bad Gateway`）立即终止调用。

#### 切片大小与 ~12 MiB 一元响应上限

- **推荐流式切片**：无论上游是否开启 SSE，插件都应将每个 `body_chunk` 的**原始字节切片限制在 `<= 64 KiB`**，以保证流式首字延迟低且远低于 NDJSON 单行上限。
- **一元响应上限（~12 MiB）**：`pica-plugin` 支持插件不发 `http.chunk` 而直接在 `http.fetch` 的最终 `result` 返回 `{ status, headers, body_base64 }`。由于 `MAX_NDJSON_LINE_BYTES` 为 `16 MiB` 且 Base64 会带来约 `4/3` 体积膨胀，一元响应体的**原始有效载荷上限约为 ~12 MiB**。超过该体积或需要流式转发时，必须使用 `http.chunk` 分片。

---

## 第二部分：`pica-opencode-bridge`（OpenCode 插件桥接）

`bridges/pica-opencode-bridge/` 是一个**完全独立、零 `node_modules`** 的 Node.js 20+ 原生 ESM 外部插件，用于将面向 `@opencode-ai/plugin` 编写的本地 Provider Auth 插件接入 `pica`。

### 1. 环境要求与快速上手

- **前置条件**：本机已安装 Node.js >= 20（`node --version`），且你已手动在本地准备好兼容 `@opencode-ai/plugin` 的本地插件文件（`.mjs` / `.js`）。
- **步骤 1：注册桥接插件**（通过重复 `--arg` 传递桥接参数，`pica` 自动计算并锁定 `bin/pica-opencode-bridge.mjs` 启动脚本的 SHA-256）：

```sh
pica plugin add opencode-demo \
  "/abs/path/to/pica/bridges/pica-opencode-bridge/bin/pica-opencode-bridge.mjs" \
  --arg --plugin --arg "/abs/path/to/your-opencode-plugin.mjs" \
  --providers demo-provider \
  --enable
```

> 可选参数：`--arg --provider --arg <id>`、`--arg --id --arg <plugin_id>`、`--arg --state-dir --arg <dir>`。

- **步骤 2：检查状态与登录**

```sh
# 查看 manifest 与登录态
pica plugin probe opencode-demo

# API Key 登录（未指定 --method-index 时会自动匹配首个 type="api" 的认证方式）
pica plugin login opencode-demo --api-key "<YOUR_KEY>"

# OAuth (code 两步式) 登录：交互终端内可一步粘贴 code；若分两条命令执行需保持 `pica serve` 运行以维持 PKCE 状态
pica plugin login opencode-demo
pica plugin login opencode-demo --code "<AUTH_CODE>"

# 查看插件导出的模型列表
pica plugin models opencode-demo
```

- **步骤 3：创建关联 Provider**
  在 Web 控制台或 `config.json` 中创建 `kind: { "type": "plugin", "plugin_id": "opencode-demo" }` 的 Provider。若 OpenCode 插件的 `auth.loader` 会返回 `baseURL`，则 Provider 的 `base_url` 可留空；否则请在 Provider 上填写上游 `base_url`。

### 2. 安全边界与凭据隔离

1. **仅允许显式本地路径**：`--plugin` 严格拒绝 `http:`、`https:`、`npm:`、`jsr:`、`file:` 等 URI/包前缀以及包含 `..` 的相对路径穿越；桥接器永不执行 `npm install`。
2. **隔离凭据存储（`0700` / `0600`）**：桥接器拦截 OpenCode 插件的 `getAuth()` / `setAuth()`，将凭据写入独立的 `opencode-auth.json`（按 `auth.provider` 分键存放，互不覆盖），目录强制 `0700`、临时文件原子写入并强制 `0600`，**绝不读写 `~/.config/opencode/`**。
   状态目录解析优先级：
   1. `--state-dir <path>`
   2. `$PICA_HOME/plugins/<plugin_id>`
   3. `$XDG_CONFIG_HOME/pica-plugins/<plugin_id>`
   4. `~/.config/pica-plugins/<plugin_id>`
3. **SSRF 与重定向防护**：
   - `http.fetch` 仅允许 `http:` 与 `https:` 协议，拒绝 `file://`、`ftp://` 等 scheme（返回 `status_code: 400`）。
   - `globalThis.fetch` 兜底强制启用 `redirect: 'manual'`，防止 3xx 跳转将 `Authorization` / `apiKey` 泄漏给第三方域名。
4. **URL 版本前缀智能合并 & Fail-Closed**：
   - 遵循 OpenCode（Vercel AI SDK）语义：当 `auth.loader` 返回 `baseURL` 时，既会去重重复的 `/v1`、`/v1beta` 等版本前缀（例如 `.../v1` + `https://plugin.local/v1/chat/completions` -> `.../v1/chat/completions`），也会对不带版本段的定制 `baseURL`（如 `https://chatgpt.com/backend-api`、`https://api.githubcopilot.com`）剥离 `pica-gateway` 合成的前置 `/v1`、`/v1beta`，保留查询参数。
   - 若解析后目标主机仍为 `plugin.local`（即插件未返回 `baseURL` 且 Provider 未配置 `base_url`），桥接器立即 Fail-Closed 返回 `http.chunk` `error`（`status_code: 400`）。
5. **敏感信息脱敏**：`auth.status` 仅返回掩码后的摘要；捕获的 `fetch` 异常、`stderr` 日志以及被桥接插件意外输出到 `stdout` 的内容均会剥离 `Bearer` / `Basic` / `Token` / `ApiKey`、`x-api-key`、`x-goog-api-key`、常见 API/GitHub 令牌及查询参数密钥。
6. **SHA-256 校验边界**：通过 `pica plugin add` 注册 `bin/pica-opencode-bridge.mjs` 时，宿主仅锁定该**启动器脚本**本身（及 `bin/` 同目录 `SHA256SUMS` 清单内列出的文件）。启动器运行期加载的 `../src/*.mjs` 模块与通过 `--plugin <path>` 动态 `import()` 的目标插件文件（及其本地依赖）**不在**仅针对 `bin/` 的哈希校验覆盖范围内；如需端到端完整性保护，请对 `bridges/pica-opencode-bridge/src/*.mjs` 与 `--plugin` 目标文件单独校验哈希（或将其置于只读受控目录 / 打包为单一受锁定的入口文件）。

### 3. 兼容性范围声明

| `@opencode-ai/plugin` 能力 | 兼容状态 | 说明 |
| :--- | :--- | :--- |
| `auth.provider` | **支持** | 用作 `opencode-auth.json` 隔离存储键与默认 Provider 标识 |
| `auth.methods` (`api`) | **支持** | 通过 `auth.login --api-key` 校验并写入 `0600` 凭据库 |
| `auth.methods` (`oauth`: `code` / `auto`) | **支持** | `code` 支持非阻塞两步式（先取链接再 `--code` 提交）；`auto` 支持完整回调与 `start_only` |
| `auth.loader(getAuth, provider)` | **支持** | 支持返回 `{ apiKey?, baseURL?, fetch? }` 及填充 `provider.models` |
| `tool` / `tui` / `event` / `config` 等宿主扩展 | **不支持（忽略）** | 仅适配 v1 Provider Auth 子集；依赖 OpenCode TUI 面板或 Tool 执行器的插件能力会被静默忽略 |
| OpenCode v2 `Plugin.define(...)` 插件 | **不支持（明确报错）** | 仅支持 v1 `@opencode-ai/plugin` 工厂/钩子协议，检测到 v2 `setup()` 导出时直接拒绝 |
| 依赖 Bun 无扩展名 ESM 导入的未打包插件 | **需预打包** | 桥接器运行在纯 Node.js 20+ ESM，省略 `.js` 扩展名的相对目录导入需由插件构建产物补齐或打包为单文件 |
