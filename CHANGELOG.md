# Changelog

All notable changes to `pica` will be documented in this file.

## [0.1.2] - 2026-12-30

### Added
- **Standalone OpenCode Plugin Bridge (`bridges/pica-opencode-bridge`)**: Zero-dependency Node.js 20+ stdio bridge adapting `@opencode-ai/plugin` v1 Provider `auth` plugins to `pica`'s native `http.fetch` / `http.chunk` passthrough protocol, complete with two-step CLI OAuth login and `docs/PLUGINS.md`.
- **Native Plugin HTTP Passthrough (`http.fetch` / `http.chunk`)**: Out-of-process plugins can handle upstream authentication and URL rewriting while `pica` retains protocol translation, fail-closed redaction, SSE streaming, rate-limit header ingestion, and group failover.
- **Multi-Account & Multi-Key Quotas with Standard API Valuation**: Aggregated pool totals and per-account / per-key breakdowns (WorkBuddy, TokenCake, Zhipu, Kimi, MiniMax, Xiaomi MiMo, Synthetic, OpenCode Zen), calendar-month cycle inference, and real-time full-window standard API price estimates with USD / CNY toggle.
- **Web Console UI Refinement**: Interactive routing topology diagnostics drawer, unified Agent connect/disconnect toggle switch with collapsed disconnected rows, simplified Plugins metadata view, and modular CSS architecture.
- **Operations & Resilience**: Sticky session affinity persistence across restarts (`affinity.json`), multi-key failover for model discovery and connectivity tests, redacted configuration export/import (`pica config export` / `import`), and RFC 6598 CGNAT/VPN + IPv6 ULA same-origin LAN admin support.
- **Multi-OS Release Automation**: Automated `cargo-dist` release pipeline publishing single-binary archives, checksums, and Shell / PowerShell installers for macOS (Apple Silicon & Intel), Linux (x86_64 & ARM64), and Windows (x86_64).
