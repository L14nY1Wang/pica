# pica-plugin 标准插件脚手架

`pica` 采用**进程隔离 + 显式注册 + SHA-256 强校验 + 环境变量清洗**的插件架构。任何能够读写 `stdin/stdout` 的可执行程序（Rust / Go / Python / Node.js 等）都可以作为 `pica` 的 Provider 插件。

本目录提供 3 套开箱即用的零臃肿模板：

| 模板 | 路径 | 依赖 | 适用场景 |
| :--- | :--- | :--- | :--- |
| **Python** | [python/pica-plugin-starter.py](python/pica-plugin-starter.py) | 仅 Python 3 标准库 | 快速接入私有网关、企业接口、自定义额度查询 |
| **Node.js (ESM)** | [node/pica-plugin-starter.mjs](node/pica-plugin-starter.mjs) | 仅 Node 20+ 内置模块 | 熟悉 JS/TS 生态，零 `node_modules` |
| **Rust** | [rust/src/main.rs](rust/src/main.rs) | 独立 Cargo 工程 | 编译单一原生二进制，分发最轻、性能最高 |

---

## 1. 安全边界（`pica` 宿主强制执行）

1. **零自动拉包 / 零静默更新**：插件必须由用户显式通过 CLI 或 Web 控制台注册。
2. **启动前恒定时间 SHA-256 校验**：`pica` 每次启动插件子进程前都会计算可执行文件的 SHA-256，与配置不一致立即拒绝执行（fail-closed）。
3. **子进程环境变量清洗**：启动时先 `env_clear()`，仅透传 `PATH`、`HOME`、`TMPDIR` 与 `PICA_PLUGIN_ID`。`pica` 的 Vault 密钥、其他供应商的 API Key 均**不可见**。
4. **独立凭据目录建议**：插件如需保存自身登录态或配置，建议存放在 `~/.config/pica-plugins/<plugin_id>/`（目录 `0700`、文件 `0600`），避免依赖环境变量。
5. **只接收归属流量**：`pica` 仅将路由到该插件对应 Provider 的（已脱敏）请求发送给插件，插件看不到全局流量。

---

## 2. 通信协议规范（NDJSON over stdio, JSON-RPC 2.0）

- **传输**：每次调用由 `pica` 启动子进程，向 `stdin` 写入**单行 JSON-RPC 2.0 请求**后关闭 `stdin`（EOF）；插件向 `stdout` 逐行输出 JSON 响应或流式通知（所有调试日志必须写到 `stderr`，严禁污染 `stdout`！）。
- **单行大小上限**：16 MiB；默认普通调用超时 30s，流式 `chat.send` / `auth.login` 超时 120s。

### 标准方法一览

| 方法 | 请求 `params` | 返回 `result` |
| :--- | :--- | :--- |
| `plugin.manifest` | `null` | `{ id, name, version, providers: string[], supports_quota: bool, supports_login: bool }` |
| `auth.status` | `null` | `{ authenticated: bool, account_label?: string, details?: string }` |
| `auth.login` | `null` | `{ authenticated: bool, account_label?: string, details?: string }` |
| `models.list` | `null` | `Array<{ id, display_name, context_window?, max_output_tokens? }>` |
| `quota.fetch` | `null` | `Array<{ member_key, window_name, remaining_pct, resets_at?, remaining_usd?, updated_at }>` |
| `chat.send` | `PluginChatRequest` | 持续发送 `stream.chunk` 通知，最后返回 `{ "ok": true }` |

### `chat.send` 请求结构

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "chat.send",
  "params": {
    "provider_id": "starter-demo",
    "model": "starter-fast",
    "system": "You are a helpful assistant.",
    "messages": [
      { "role": "user", "content": "Hello" }
    ],
    "tools": [],
    "stream": true,
    "max_tokens": 1024,
    "temperature": 0.7
  }
}
```

### `stream.chunk` 流式通知格式（`params.type` 枚举）

每条流式事件以无 `id` 的 JSON-RPC Notification 写入 `stdout`：

```json
{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"thinking_delta","text":"思考片段..."}}
{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"text_delta","text":"回答内容..."}}
{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"tool_call","id":"call_1","name":"get_weather","arguments":{"city":"Beijing"}}}
{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"usage","input_tokens":20,"output_tokens":35,"cache_read_tokens":0,"reasoning_tokens":12}}
{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"done","stop_reason":"end_turn"}}
```

流结束后，再输出对应请求 `id` 的最终应答帧：

```json
{"jsonrpc":"2.0","id":1,"result":{"ok":true}}
```

### `quota.fetch` 对接核心 `smart` / `pace` 额度感知路由

`member_key` 遵循 `pica-core` 统一格式 `<provider_id>:<model_id>`（或带 Key 标识 `<provider_id>:<model_id>:<key_ref>`）：

```json
{
  "member_key": "starter-demo:starter-fast",
  "window_name": "5h",
  "remaining_pct": 76.5,
  "resets_at": "2026-12-28T16:00:00Z",
  "remaining_usd": 12.5,
  "updated_at": "2026-12-28T13:55:00Z"
}
```

---

## 3. 快速上手（3 步跑通）

### 步骤 1：注册并启用插件（自动计算 SHA-256）

```sh
# 使用 Python 脚手架（也可换成 node/pica-plugin-starter.mjs 或编译好的 Rust 二进制）
chmod +x examples/pica-plugin-starter/python/pica-plugin-starter.py

pica plugin add starter-demo \
  "$(pwd)/examples/pica-plugin-starter/python/pica-plugin-starter.py" \
  --name "Starter Demo Plugin" \
  --providers starter-demo \
  --enable
```

或在 Web 控制台「**插件 → 注册插件**」中填入可执行文件绝对路径（SHA-256 留空将由 `pica` 自动计算并锁定）。

### 步骤 2：测活与同步额度窗口

```sh
pica plugin quota starter-demo
```

或在 Web 控制台插件卡片上点击 **`测活`**、**`模型`**、**`额度`**。

### 步骤 3：创建关联该插件的 Provider 并发起请求

在 `config.json` 或 Web 控制台/API 中添加一个 `kind: { "type": "plugin", "plugin_id": "starter-demo" }` 的供应商，即可像普通模型一样在 `Agent`、`路由组`、`脱敏` 和 `用量` 中透明使用（支持 OpenAI Chat / Responses / Anthropic / Gemini 任意入口协议自动互转！）。

> **重要提醒**：修改插件源码后，可执行文件的 SHA-256 会变化，`pica` 会按安全策略拒绝旧哈希。开发修改后重新执行一次 `pica plugin add`（或在 Web 控制台更新哈希）即可刷新校验和。
