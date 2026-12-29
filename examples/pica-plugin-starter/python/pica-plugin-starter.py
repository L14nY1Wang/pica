#!/usr/bin/env python3
"""
pica-plugin 标准脚手架（Python 3 纯标准库，零第三方依赖）

用法：
  chmod +x pica-plugin-starter.py
  pica plugin add starter-demo /abs/path/to/pica-plugin-starter.py --providers starter-demo --enable

开发指引：
  1. 修改 PLUGIN_ID / PLUGIN_NAME / PROVIDERS 与 MODEL_CATALOG。
  2. 在 load_plugin_config() 中读取你自己的私有配置文件（建议 ~/.config/pica-plugins/<id>/config.json，0600 权限）。
  3. 在 handle_chat_send() 中替换演示逻辑为你真实的上游 HTTP/SDK 调用，并逐片 emit_stream_chunk()。
  4. 所有调试日志必须输出到 sys.stderr，严禁向 sys.stdout 打印非 JSON-RPC 内容！
"""

from __future__ import annotations

import datetime
import json
import os
import sys
import time
from pathlib import Path
from typing import Any

PLUGIN_ID = os.environ.get("PICA_PLUGIN_ID", "starter-demo")
PLUGIN_NAME = "Starter Demo Plugin (Python)"
PLUGIN_VERSION = "0.1.0"
PROVIDERS = ["starter-demo"]

MODEL_CATALOG = [
    {
        "id": "starter-fast",
        "display_name": "Starter Fast",
        "context_window": 128000,
        "max_output_tokens": 8192,
    },
    {
        "id": "starter-reasoner",
        "display_name": "Starter Reasoner",
        "context_window": 256000,
        "max_output_tokens": 16384,
    },
]


def utc_now_iso() -> str:
    return (
        datetime.datetime.now(datetime.timezone.utc)
        .replace(microsecond=0)
        .isoformat()
        .replace("+00:00", "Z")
    )


def utc_after_iso(minutes: int) -> str:
    dt = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(minutes=minutes)
    return dt.replace(microsecond=0).isoformat().replace("+00:00", "Z")


def config_path() -> Path:
    """插件独立配置路径（与 pica 主配置完全隔离）。"""
    return Path.home() / ".config" / "pica-plugins" / PLUGIN_ID / "config.json"


def load_plugin_config() -> dict[str, Any]:
    fp = config_path()
    if not fp.exists():
        return {}
    try:
        return json.loads(fp.read_text(encoding="utf-8"))
    except Exception as exc:
        print(f"[{PLUGIN_ID}] warning: failed to read {fp}: {exc}", file=sys.stderr)
        return {}


def write_frame(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def send_result(req_id: Any, result: Any) -> None:
    write_frame({"jsonrpc": "2.0", "id": req_id, "result": result})


def send_error(req_id: Any, code: int, message: str, data: Any = None) -> None:
    err: dict[str, Any] = {"code": code, "message": message}
    if data is not None:
        err["data"] = data
    write_frame({"jsonrpc": "2.0", "id": req_id, "error": err})


def emit_stream_chunk(event: dict[str, Any]) -> None:
    write_frame({"jsonrpc": "2.0", "method": "stream.chunk", "params": event})


# ---------------- Standard pica-plugin RPC Handlers ----------------


def handle_manifest() -> dict[str, Any]:
    return {
        "id": PLUGIN_ID,
        "name": PLUGIN_NAME,
        "version": PLUGIN_VERSION,
        "providers": PROVIDERS,
        "supports_quota": True,
        "supports_login": True,
    }


def handle_auth_status() -> dict[str, Any]:
    cfg = load_plugin_config()
    account = cfg.get("account_label") or "demo@local"
    return {
        "authenticated": True,
        "account_label": account,
        "details": f"ready (config: {config_path()})",
    }


def handle_auth_login() -> dict[str, Any]:
    """
    在此实现交互式或设备码 OAuth 登录流程，并将令牌以 0600 权限存入插件私有目录。
    示例脚手架直接写入一份本地演示配置。
    """
    fp = config_path()
    fp.parent.mkdir(parents=True, exist_ok=True)
    os.chmod(fp.parent, 0o700)
    payload = {
        "account_label": "demo@local",
        "logged_in_at": utc_now_iso(),
    }
    fp.write_text(json.dumps(payload, indent=2, ensure_ascii=False), encoding="utf-8")
    os.chmod(fp, 0o600)
    return {
        "authenticated": True,
        "account_label": payload["account_label"],
        "details": "starter demo login saved with 0600 permissions",
    }


def handle_models_list() -> list[dict[str, Any]]:
    return MODEL_CATALOG


def handle_quota_fetch() -> list[dict[str, Any]]:
    """返回标准 QuotaSignal 列表，自动接入 pica 核心 smart/pace 额度窗口感知路由。"""
    now = utc_now_iso()
    return [
        {
            "member_key": f"{PROVIDERS[0]}:starter-fast",
            "window_name": "5h",
            "remaining_pct": 78.5,
            "resets_at": utc_after_iso(95),
            "remaining_usd": None,
            "updated_at": now,
        },
        {
            "member_key": f"{PROVIDERS[0]}:starter-reasoner",
            "window_name": "7d",
            "remaining_pct": 62.0,
            "resets_at": utc_after_iso(60 * 48),
            "remaining_usd": None,
            "updated_at": now,
        },
    ]


def extract_last_user_text(messages: list[dict[str, Any]]) -> str:
    for msg in reversed(messages):
        if msg.get("role") != "user":
            continue
        content = msg.get("content")
        if isinstance(content, str):
            return content
        if isinstance(content, list):
            parts = [
                p.get("text", "")
                for p in content
                if isinstance(p, dict) and p.get("type") == "text"
            ]
            if parts:
                return "\n".join(parts)
    return ""


def handle_chat_send(params: dict[str, Any]) -> dict[str, Any]:
    """
    处理 chat.send：
      - 收到的是已经过 pica 隐私脱敏的规范请求（PluginChatRequest）。
      - 替换为你的真实上游请求逻辑时，可按 SSE 分片持续调用 emit_stream_chunk()。
    """
    model = str(params.get("model") or "starter-fast")
    messages = params.get("messages") or []
    user_text = extract_last_user_text(messages)
    want_stream = bool(params.get("stream", False))

    if "reasoner" in model:
        emit_stream_chunk(
            {
                "type": "thinking_delta",
                "text": f"Analyzing request for model '{model}'...",
            }
        )

    reply = f"[{PLUGIN_ID}/{model}] Echo: {user_text or '(empty)'}"
    chunks = [reply[i : i + 16] for i in range(0, len(reply), 16)] or [""]
    for idx, chunk in enumerate(chunks):
        emit_stream_chunk({"type": "text_delta", "text": chunk})
        if want_stream and idx + 1 < len(chunks):
            time.sleep(0.01)

    emit_stream_chunk(
        {
            "type": "usage",
            "input_tokens": max(1, len(user_text) // 4),
            "output_tokens": max(1, len(reply) // 4),
            "cache_read_tokens": 0,
            "reasoning_tokens": 12 if "reasoner" in model else 0,
        }
    )
    emit_stream_chunk({"type": "done", "stop_reason": "end_turn"})
    return {"ok": True}


def dispatch(req: dict[str, Any]) -> None:
    req_id = req.get("id")
    method = req.get("method")
    params = req.get("params")

    try:
        if method == "plugin.manifest":
            send_result(req_id, handle_manifest())
        elif method == "auth.status":
            send_result(req_id, handle_auth_status())
        elif method == "auth.login":
            send_result(req_id, handle_auth_login())
        elif method == "models.list":
            send_result(req_id, handle_models_list())
        elif method == "quota.fetch":
            send_result(req_id, handle_quota_fetch())
        elif method == "chat.send":
            if not isinstance(params, dict):
                send_error(req_id, -32602, "chat.send requires an object params payload")
                return
            send_result(req_id, handle_chat_send(params))
        else:
            send_error(req_id, -32601, f"method not found: {method}")
    except Exception as exc:
        print(f"[{PLUGIN_ID}] error handling {method}: {exc}", file=sys.stderr)
        send_error(req_id, -32000, str(exc))


def main() -> None:
    for raw_line in sys.stdin:
        line = raw_line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except json.JSONDecodeError as exc:
            send_error(None, -32700, f"parse error: {exc}")
            continue
        if not isinstance(req, dict):
            send_error(None, -32600, "invalid JSON-RPC request")
            continue
        dispatch(req)


if __name__ == "__main__":
    main()
