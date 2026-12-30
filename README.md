# pica

> **鹊属（*Pica*）—— `magpie` 的轻量、安全全 Rust 重构版**

一个单一静态二进制的本地 LLM Token 网关与 Agent 模型管理工具：保留核心的**多协议互转、多模型路由与额度窗口感知、规则级隐私脱敏、主力 Agent 无损配置切换与进程隔离插件机制**，砍掉全部臃肿模块与不安全外联。

## 核心安全基线

- **零遥测、零多余外联**：不内置任何埋点统计（无 PostHog / 无图标代理 / 无合作伙伴列表拉取），除你显式配置的上游 API 外绝不发起网络请求。
- **默认强制本地鉴权**：仅监听 `127.0.0.1:3426`，默认拒绝无 Key 或任意 token 访问；首次运行生成 `0600` 权限强随机本机密钥（`pica-local-...`），严格校验 `Origin` 防御网页 CSRF 盗刷。
- **凭据加密与内存清零**：macOS 默认使用系统 Keychain（严格限定在 `ai.pica.secrets` 服务名下，**绝不读取其他软件的钥匙串条目**）；无头环境自动回退至 AES-256-GCM 加密本地 Vault（支持 `PICA_VAULT_PASSPHRASE` Argon2id）；运行时密钥与脱敏原文通过 `zeroize`/`secrecy` 在释放时立即清零，`config.json` 零明文密钥。
- **隐私脱敏 Fail-Closed**：纯确定性线性时间正则 + 校验位（Luhn / GB 11643-1999），支持流式 SSE 跨分片与 Tool-Call JSON 参数实时还原，原文仅驻内存绝不落盘；引擎异常时返回 `503` 绝不降级裸发原文。
- **零供应链裸奔插件**：不内置 Bun/npm 运行时、不自动拉包、不静默更新。Agent 扩展支持**零代码声明式 YAML**；可选订阅/自定义 Provider 插件走独立进程 `stdio JSON-RPC 2.0`，每次启动均校验 SHA-256 并清洗子进程环境变量。

## 架构概览

| Crate / 目录 | 职责 |
| :--- | :--- |
| `crates/pica-core` | 配置管理、Keychain / AES-256-GCM Vault、本地鉴权与受限 Client Key、SQLite 用量/额度/脱敏审计、12 种内置预设 |
| `crates/pica-proto` | 四协议互转（OpenAI Chat / OpenAI Responses / Anthropic Messages / Gemini）与 SSE 流式状态机 |
| `crates/pica-router` | 路由组（`order` / `rotate` / `usage` / **`smart` 最快重置优先** / **`pace` 均衡速率优先**）、缓存粘性、退避熔断、限流响应头采集 |
| `crates/pica-redact` | 规则级密钥与 PII 脱敏引擎（`off` / `redact` / `warn` / `block`）与跨分片流式还原缓冲 |
| `crates/pica-agents` | 无损配置接管与一键回滚：内置 **`omp`、`agy-cli`、`agy`** + Claude Code / Codex / Gemini CLI / OpenCode + 声明式 YAML 扩展 + Profile |
| `crates/pica-plugin` | 可选外部进程插件宿主（SHA-256 校验、环境变量清洗、NDJSON JSON-RPC 2.0 流式协议） |
| `crates/pica-gateway` | `axum` 本地网关、强制鉴权/Origin 守卫、`/v1/*` + `/api/*` 管理接口与 `rust-embed` 内嵌 Web 控制台 |
| `crates/pica-cli` | 最终单二进制 CLI（`pica`） |
| `web/` | 轻量本地 Web 控制台（Vite + Preact + TypeScript，构建产物 ~33 KB gzipped，零外部 CDN） |

## 安装

### 预编译二进制（推荐，支持 macOS / Linux / Windows）

**macOS / Linux：**

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/L14nY1Wang/pica/releases/latest/download/pica-cli-installer.sh | sh
```

**Windows (PowerShell)：**

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/L14nY1Wang/pica/releases/latest/download/pica-cli-installer.ps1 | iex"
```

也可以直接从 [GitHub Releases](https://github.com/L14nY1Wang/pica/releases) 下载对应平台的压缩包并核对 `sha256.sum`。

## 从源码构建

```sh
# 1. 构建内嵌 Web 控制台
cd web && pnpm install && pnpm build && cd ..

# 2. 编译单二进制 Release 版本
cargo build --release

# 产物位于 ./target/release/pica
```

## 快速上手

```sh
# 查看预设供应商
pica provider presets

# 添加供应商（密钥直接存入 Keychain / 加密 Vault，不写明文进 config.json）
pica provider add deepseek --key sk-...
pica provider add anthropic --key sk-ant-...

# 创建带额度窗口感知的路由组（order | rotate | usage | smart | pace）
pica group add coding \
  --models deepseek/deepseek-chat,anthropic/claude-sonnet-4-5 \
  --strategy smart

# 一键接入主力 Agent（自动原子备份原配置，可随时 disconnect 无损还原）
pica agent ls
pica agent use omp group/coding
pica agent use agy-cli group/coding
pica agent use agy group/coding

# agy cli 不改动原生 settings.json，通过旁路 pica-settings.json 启动：
pica agy run

# 保存/切换多套方案（Profile）
pica profile save work
pica profile use work

# 测试规则级隐私脱敏
pica redact test "token=sk-ant-api03-secret1234567890abcdef"

# 启动本地网关 + 打开内嵌 Web 控制台（默认 127.0.0.1:3426）
pica web

# 安全与环境自检
pica doctor
```

## 声明式 YAML Agent 扩展（零代码执行）

在 `~/.config/pica/agents.d/<name>.yaml` 中放置清单即可接入任意新 Agent：

```yaml
id: my-agent
name: My Custom Agent
protocol: openai_chat
detect_paths:
  - "~/.my-agent/config.json"
files:
  - path: "~/.my-agent/config.json"
    format: json # json | yaml | toml | env
    set:
      "api.baseUrl": "{{gateway_url}}/v1"
      "api.apiKey": "{{api_key}}"
      "model": "{{model}}"
```

## 环境变量

- `PICA_HOME`：自定义配置与数据目录（默认 `~/.config/pica`）。
- `PICA_NO_KEYCHAIN=1` / `PICA_VAULT_ONLY=1`：强制使用 AES-256-GCM 加密本地 Vault，不访问系统钥匙串。
- `PICA_VAULT_PASSPHRASE`：使用 Argon2id 口令派生 Vault 主密钥（适用于无头服务器/Docker）。

## 许可证

[MIT + No Capture License (MITNC-1.1)](./LICENSE) (`LicenseRef-MITNC-1.1`)
