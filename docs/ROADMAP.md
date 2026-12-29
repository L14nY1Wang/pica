# pica 更新路线图（Roadmap）

> 当前基线：`v0.1.0`（核心多协议网关、配额感知路由、流式隐私脱敏、多 Coding Agent 接线、进程隔离插件与内嵌 Web 控制台已完成并发布）。

---

## Ver 0.1.1 — UI 精调与体验打磨

目标：在不改变核心稳定架构的前提下，先完成前端分层与模块化解耦，再系统推进 Web 控制台的视觉统一性、信息层级与日常交互精调。

- **前端维护架构重构（`dev` 已落地）**
  - [x] 建立原生 `@layer tokens, base, primitives, pages` 样式分层，清理重复 Token 别名并彻底移除 `legacy.css`。
  - [x] 将 9 个业务域迁移至 `web/src/features/<domain>/` + 独立 Vite CSS Modules（`*.module.css`），全部 `.tsx` 组件控制在 450 行以内；抽离纯展示 `web/src/ui/` 与工具层 `web/src/lib/`（含 `usePolling`、`EmptyState`、全局 `StatusBanner` 及开发态 `#design` 组件画板）。
  - [x] 新增 `npm run check`（`tsc --noEmit && node --test && vite build`）与 `.github/workflows/ci.yml` 门禁。
- **高频核心界面视觉与交互精调（待开展）**
  - **实时拓扑（Routing）**：优化多供应商/路由组场景下的节点密度与留白、曲线脉冲动效、以及点击节点直达配置或排查的体验。
  - **用量与额度（Usage / Quotas）**：拉开第一眼核心指标（费用、缓存命中率、剩余额度与消耗节奏）和次级明细的视觉权重，降低同级信息平铺的视觉疲劳。
  - **上手引导与细节打磨**：补充零配置空状态引导，统一暗/亮双主题细节与微交互反馈。

---

## Ver 0.1.2 — OpenCode 生态桥接

目标：在不破坏 `pica` 纯 Rust 单二进制与零供应链裸奔安全基线的前提下，通过独立可选桥接方案兼容 OpenCode 的 Provider Auth 插件生态。

- **架构原则（安全边界不变）**
  - 不在 `pica` 核心二进制中内置 Bun/Node 运行时，不自动执行 `npm install` 或静默拉取远端包。
  - 以独立外部插件 `pica-opencode-bridge` 的形式接入，用户显式安装与授权本地 OpenCode 插件路径。
- **`pica-plugin` 协议轻量增强**
  - 新增可选的底层原生 HTTP 透传能力（如 `http.fetch` / 协议原始请求体转发），使 `pica` 继续负责跨协议转换、流式隐私脱敏、缓存亲和与智能路由，插件侧专注鉴权与请求改写，避免二次 SSE 解析带来的字段损耗。
- **OpenCode `auth` 子集适配**
  - 兼容 `@opencode-ai/plugin` 中 Provider 鉴权核心接口（`auth.methods` 与 `auth.loader(getAuth, provider) -> { apiKey, baseURL, fetch }`）。
  - 拦截桥接层的 `getAuth` / `setAuth`，收口凭据至受保护存储（`0600` 隔离目录或 `pica` 安全机制），避免直接污染明文配置。
  - 明确兼容性边界：专注 Provider Auth 子集，不兼容深度依赖 OpenCode TUI / Tool 宿主的扩展插件。
- **配套文档**
  - 补充 `pica` 原生插件开发指南与 `pica-opencode-bridge` 使用说明。
