# pica 更新路线图（Roadmap）

> 当前基线：`v0.1.2`（多协议网关、配额感知路由、流式隐私脱敏、多 Coding Agent 接线、进程隔离插件、OpenCode 桥接器、内嵌 Web 控制台及五端 `cargo-dist` 自动发布已上线）。

---

## Ver 0.1.1 — UI 精调与体验打磨（已合并发布于 `v0.1.2`）

目标：在不改变核心稳定架构的前提下，先完成前端分层与模块化解耦，再系统推进 Web 控制台的视觉统一性、信息层级与日常交互精调。

- **前端维护架构重构**
  - [x] 建立原生 `@layer tokens, base, primitives, pages` 样式分层，清理重复 Token 别名并彻底移除 `legacy.css`。
  - [x] 将 9 个业务域迁移至 `web/src/features/<domain>/` + 独立 Vite CSS Modules（`*.module.css`），全部 `.tsx` 组件控制在 450 行以内；抽离纯展示 `web/src/ui/` 与工具层 `web/src/lib/`（含 `usePolling`、`EmptyState`、全局 `StatusBanner` 及开发态 `#design` 组件画板）。
  - [x] 新增 `pnpm run check`（`tsc --noEmit && node --test && vite build`）与 `.github/workflows/ci.yml` 门禁。
- **高频核心界面视觉与交互精调**
  - [x] **实时拓扑（Routing）**：补齐交互式路由诊断抽屉、活跃来源与多供应商动效，优化节点密度与留白。
  - [x] **用量与额度（Usage / Quotas）**：仅拉取已配置供应商配额，补齐多账号/多 Key 池拆分与整窗标准 API 价格预估（USD / CNY 切换）。
  - [x] **接入与插件（Agents / Plugins）**：统一 Agent 接入/断开开关并折叠未接入项，精简插件卡片为基础元信息与启停开关。

---

## Ver 0.1.2 — OpenCode 生态桥接与多系统发布（已发布）

目标：在不破坏 `pica` 纯 Rust 单二进制与零供应链裸奔安全基线的前提下，通过独立可选桥接方案兼容 OpenCode 的 Provider Auth 插件生态，并建立多系统自动发布流水线。

- **架构原则（安全边界不变）**
  - [x] 不在 `pica` 核心二进制中内置 Bun/Node 运行时，不自动执行 `npm install` 或静默拉取远端包。
  - [x] 以独立零依赖外部桥接器 `bridges/pica-opencode-bridge` 形式接入，显式授权与 SHA-256 校验本地插件入口。
- **`pica-plugin` 协议轻量增强**
  - [x] 新增原生 HTTP 透传能力（`http.fetch` / `http.chunk`），由 `pica` 保留跨协议转换、Fail-Closed 脱敏、缓存亲和与智能路由，插件专注鉴权与请求改写。
- **OpenCode `auth` 子集适配**
  - [x] 兼容 `@opencode-ai/plugin` v1 Provider `auth` 子集（`auth.methods` 与 `auth.loader`），支持两步 CLI OAuth 登录与受保护 `0600` 凭据存储。
- **配套文档与五端发布**
  - [x] 补充 `docs/PLUGINS.md` 插件与桥接指南；落地 `cargo-dist` 五端（macOS ARM64/Intel、Linux x64/ARM64、Windows x64）发布与 Shell/PowerShell 一键安装脚本。

---

## Ver 0.1.3 — 生态补齐与插件系统完善

目标：守住「纯 Rust 单二进制、零静默外联、SHA-256 强制校验、零新增重量级子系统」的安全与轻量基线，完成两大主线：**① 内置供应商（23 → 45+）与常见 Coding Agent 补齐**；**② 插件系统闭环（CLI 安装 + Web 界面安装 + 可审计插件市场）**，显著降低开箱配置与扩展门槛。

---

### 任务 1：内置供应商与常见 Agent 补齐

#### 1.1 内置供应商预设补齐（23 → 45+）

- **对齐已有额度/余额卡但尚未入预设的高频服务（优先补齐）**
  - [ ] **编程套餐 & 国际/国内双端点**：Zhipu GLM Coding Plan（国内 `open.bigmodel.cn/api/coding/paas/v4` & 国际 `Z.AI` `api.z.ai`）、Kimi Coding（`api.kimi.com/coding`）与 Moonshot 国内版（`api.moonshot.cn/v1`）、MiniMax 国内版/套餐（`api.minimaxi.com/v1`）、Xiaomi MiMo（`token-plan-{cn,sgp,ams}.xiaomimimo.com`）、OpenCode Zen（`opencode.ai/zen/go`）、Synthetic（`api.synthetic.new`）、StepFun 阶跃星辰（`api.stepfun.com` / `api.stepfun.ai`）、SiliconFlow 国际版（`api.siliconflow.com/v1`）。
- **补齐主流国际官方与高速推理平台**
  - [ ] Cerebras、SambaNova、DeepInfra、Perplexity、Cohere、NVIDIA NIM、Hugging Face Inference、Nebius、Novita AI、Chutes、Baseten、GitHub Models。
- **补齐国内主流官方与聚合/云网关**
  - [ ] 百度千帆（Qianfan）、腾讯混元（Hunyuan）、零一万物（01.AI）、魔搭（ModelScope）、火山方舟 Coding Plan、AiHubMix、Poe、Azure OpenAI（带 `api-version` Query 模板）、Cloudflare AI Gateway、Vercel AI Gateway。
- **补齐常见本地推理引擎预设（默认 `ProviderKind::Local`，自动跳过脱敏）**
  - [ ] `vLLM`、`SGLang`、`llama.cpp`（`llama-server`）、`MLX`（`mlx_lm.server`）。
- **预设元数据与选配体验同步增强**
  - [ ] 为新增预设同步补充最新主力模型、离线定价与纯本地静态 SVG 品牌图标（严禁外部图标代理请求）。
  - [ ] 优化「添加供应商」与 `pica provider presets`：支持按分类（官方 / 编程套餐 / 聚合 / 本地 / 自定义）筛选、关键词检索，以及同厂商国内/国际/套餐端点快速切换。

#### 1.2 常见 Coding Agent 补齐（内置 7 → 主流全覆盖）

- **Tier 1 · 新增原生 Rust 内置适配器（完整支持检测、原子备份、无损回滚与目录自动同步）**
  - [ ] **Aider**（`~/.aider.conf.yml` / `.env`，支持主模型与 `weak-model` / `editor-model` 映射）。
  - [ ] **Continue**（`~/.continue/config.yaml`，覆盖 VS Code / JetBrains 开源主力）。
  - [ ] **Cline / Roo Code**（支持配置导出/安全接入与多模式模型映射，避免破坏 IDE 私有状态库）。
  - [ ] **Qwen Code**（`~/.qwen/settings.json`，阿里开源终端 Agent）。
  - [ ] **Goose**（`~/.config/goose/config.yaml`，Block 开源 Agent）。
  - [ ] **Crush / Factory Droid / Kimi CLI / OpenClaw**（按社区主流配置格式择优内置标准 JSON/YAML/TOML 适配器）。
- **Tier 2 · 声明式 YAML 模板库与引导（长尾客户端零代码接入）**
  - [ ] 新增 `pica agent templates`（及 Web 端「从模板创建 YAML」），内置 Cursor Custom OpenAI、Windsurf、Zed、Kilo Code、Trae 等常用客户端的声明式配置模板或只读接入指引（区分「可安全自动改写文件」与「仅需复制 Base URL + Client Key 填入 GUI」）。
- **已有内置 Agent 能力细化**
  - [ ] 补全 Claude Code 多槽位模型（Haiku / Sonnet / Opus / SmallFast）与 `effortLevel`，补齐 Codex `model_reasoning_effort` 与多协议偏好；确保所有新增与现有 Agent 均接入 `sync_wired_agents` 自动目录同步。

---

### 任务 2：插件系统完善（CLI 安装 + Web 界面安装 + 插件市场）

- **2.1 统一插件包规范与安全安装底座（`pica-plugin`）**
  - [ ] 定义轻量标准插件清单 `pica-plugin.json`（含 `id`、`name`、`version`、`description`、`kind`（`native` / `opencode-bridge`）、`entry`、`args`、`providers` 及归档/入口 `sha256`）。
  - [ ] 建立受管插件目录 `~/.config/pica/plugins/<id>/`：支持 `.zip` / `.tar.gz` / 本地目录安全安装，强制防御路径穿越（Zip-Slip）与符号链接逃逸，下载/解包前后双重校验 SHA-256，安装完成后锁定入口哈希写入 `config.json`。
  - [ ] 支持 OpenCode Provider Auth 插件一键桥接装配（自动串联 `pica-opencode-bridge` 与目标入口，无需手工拼接 `executable` / `--arg`）。
- **2.2 CLI 插件安装与生命周期管理（`pica plugin`）**
  - [ ] 新增 `pica plugin install <source>`：统一支持**插件市场 ID**、**本地目录 / 归档包**、以及 **GitHub Release / HTTPS 归档 URL（支持 `--sha256` 强校验）** 一键安装与注册，安装后自动通知守护进程热重载。
  - [ ] 补齐插件管理闭环命令：`pica plugin search [query]` / `pica plugin market list`（浏览市场）、`pica plugin update [id]`（显式比对版本与新 SHA-256 后升级）、`pica plugin uninstall <id> [--purge]`（解除注册并按需清理受管安装目录，默认保留用户凭据）。
- **2.3 Web 界面插件安装与管理体验（`web/src/features/plugins`）**
  - [ ] 保持「已安装插件」列表极简（仅展示基础元信息、启停开关、版本升级与卸载操作）。
  - [ ] 新增「安装插件 / 插件市场」面板或抽屉，支持三种安装入口：**① 市场一键安装**、**② 本地归档上传（`.zip` / `.tar.gz`）**、**③ 本地路径或 Release URL 注册（含 OpenCode 桥接快捷模式）**。
  - [ ] 安装前展示插件来源、版本、声明的供应商/能力范围与 SHA-256 校验摘要，需用户显式确认后落盘并自动执行 `probe` 校验。
- **2.4 轻量可审计插件市场（Plugin Marketplace）**
  - [ ] 采用纯静态可审计 JSON 索引（`registry.json`，托管于 GitHub 仓库/Release），支持在设置中配置自定义源或离线本地索引文件，零中心化后端、零埋点遥测。
  - [ ] 市场刷新严格**按需显式触发**（仅在用户点击刷新或执行 CLI 市场命令时拉取，本地缓存带过期时间；网关启动与后台绝不静默联网或静默自动更新插件）。
  - [ ] 首批上架官方与经核验的常用插件条目（如 `pica-workbuddy`、`pica-agy-native`、`pica-opencode-bridge` 及精选 OpenCode Provider 桥接模板），每条记录强制标注版本、归档地址、SHA-256、兼容模式与权限边界说明。

---

### 质量门禁与验收标准

- [ ] **安全与体积约束**：核心二进制零新增第三方运行时依赖（不内置 Bun/Node），严禁后台静默联网抓取图标/市场/更新，单二进制体积增量可控。
- [ ] **完整测试覆盖**：
  - 新增供应商预设的 URL / 协议 / 定价 / 额度卡主机匹配单测；
  - 新增内置 Agent 均通过 `detect -> wire -> verify -> disconnect` 幂等回滚与原有非模型字段保留测试；
  - 插件安装安全单测（Zip-Slip 路径穿越拦截、符号链接逃逸拦截、SHA-256 不匹配拒装、安装/升级/卸载与市场索引解析测试）；
  - `cargo test --workspace`、`pnpm --dir web run check` 与 `node --test bridges/pica-opencode-bridge/test/bridge.test.mjs` 全绿。
