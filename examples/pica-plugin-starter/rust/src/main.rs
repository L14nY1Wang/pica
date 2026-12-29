//! Standalone Rust starter template for a `pica-plugin` (NDJSON over stdio JSON-RPC 2.0).
//!
//! Build:
//!   cargo build --release
//! Register:
//!   pica plugin add starter-rust ./target/release/pica-plugin-starter --providers starter-rust --enable

use std::env;
use std::io::{self, BufRead, Write};

use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const PLUGIN_NAME: &str = "Starter Demo Plugin (Rust)";
const PLUGIN_VERSION: &str = "0.1.0";
const PROVIDER_ID: &str = "starter-rust";

#[derive(Debug, Deserialize)]
struct RpcRequest {
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

#[derive(Debug, Serialize)]
struct RpcResponse<'a> {
    jsonrpc: &'static str,
    id: Value,
    result: &'a Value,
}

#[derive(Debug, Serialize)]
struct RpcErrorResponse<'a> {
    jsonrpc: &'static str,
    id: Value,
    error: RpcError<'a>,
}

#[derive(Debug, Serialize)]
struct RpcError<'a> {
    code: i64,
    message: &'a str,
}

#[derive(Debug, Serialize)]
struct StreamNotification<'a> {
    jsonrpc: &'static str,
    method: &'static str,
    params: &'a Value,
}

fn write_json_line<T: Serialize>(stdout: &mut impl Write, payload: &T) -> io::Result<()> {
    serde_json::to_writer(&mut *stdout, payload).map_err(io::Error::other)?;
    stdout.write_all(b"\n")?;
    stdout.flush()
}

fn send_result(stdout: &mut impl Write, id: Value, result: Value) -> io::Result<()> {
    write_json_line(
        stdout,
        &RpcResponse {
            jsonrpc: "2.0",
            id,
            result: &result,
        },
    )
}

fn send_error(stdout: &mut impl Write, id: Value, code: i64, message: &str) -> io::Result<()> {
    write_json_line(
        stdout,
        &RpcErrorResponse {
            jsonrpc: "2.0",
            id,
            error: RpcError { code, message },
        },
    )
}

fn emit_chunk(stdout: &mut impl Write, event: Value) -> io::Result<()> {
    write_json_line(
        stdout,
        &StreamNotification {
            jsonrpc: "2.0",
            method: "stream.chunk",
            params: &event,
        },
    )
}

fn extract_last_user_text(params: &Value) -> String {
    let Some(messages) = params.get("messages").and_then(Value::as_array) else {
        return String::new();
    };
    for msg in messages.iter().rev() {
        if msg.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        match msg.get("content") {
            Some(Value::String(s)) => return s.clone(),
            Some(Value::Array(parts)) => {
                let text: Vec<&str> = parts
                    .iter()
                    .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect();
                if !text.is_empty() {
                    return text.join("\n");
                }
            }
            _ => {}
        }
    }
    String::new()
}

fn main() -> io::Result<()> {
    let plugin_id = env::var("PICA_PLUGIN_ID").unwrap_or_else(|_| PROVIDER_ID.to_string());
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();

    for line_res in stdin.lock().lines() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: RpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(err) => {
                send_error(&mut stdout, Value::Null, -32700, &format!("parse error: {err}"))?;
                continue;
            }
        };
        let id = req.id.unwrap_or(Value::Null);

        match req.method.as_str() {
            "plugin.manifest" => {
                send_result(
                    &mut stdout,
                    id,
                    json!({
                        "id": plugin_id,
                        "name": PLUGIN_NAME,
                        "version": PLUGIN_VERSION,
                        "providers": [PROVIDER_ID],
                        "supports_quota": true,
                        "supports_login": true,
                    }),
                )?;
            }
            "auth.status" | "auth.login" => {
                send_result(
                    &mut stdout,
                    id,
                    json!({
                        "authenticated": true,
                        "account_label": "rust-demo@local",
                        "details": "starter plugin authenticated",
                    }),
                )?;
            }
            "models.list" => {
                send_result(
                    &mut stdout,
                    id,
                    json!([
                        {
                            "id": "rust-fast",
                            "display_name": "Rust Starter Fast",
                            "context_window": 128000,
                            "max_output_tokens": 8192
                        }
                    ]),
                )?;
            }
            "quota.fetch" => {
                let now = Utc::now();
                let resets = now + Duration::hours(3);
                send_result(
                    &mut stdout,
                    id,
                    json!([
                        {
                            "member_key": format!("{PROVIDER_ID}:rust-fast"),
                            "window_name": "5h",
                            "remaining_pct": 91.0,
                            "resets_at": resets.to_rfc3339(),
                            "remaining_usd": null,
                            "updated_at": now.to_rfc3339()
                        }
                    ]),
                )?;
            }
            "chat.send" => {
                let Some(params) = req.params else {
                    send_error(&mut stdout, id, -32602, "chat.send requires params")?;
                    continue;
                };
                let model = params
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("rust-fast");
                let user_text = extract_last_user_text(&params);
                let reply = format!("[{plugin_id}/{model}] Echo: {user_text}");

                for chunk in reply.as_bytes().chunks(16) {
                    let s = String::from_utf8_lossy(chunk);
                    emit_chunk(&mut stdout, json!({ "type": "text_delta", "text": s }))?;
                }
                emit_chunk(
                    &mut stdout,
                    json!({
                        "type": "usage",
                        "input_tokens": (user_text.len() / 4).max(1),
                        "output_tokens": (reply.len() / 4).max(1),
                        "cache_read_tokens": 0,
                        "reasoning_tokens": 0
                    }),
                )?;
                emit_chunk(
                    &mut stdout,
                    json!({ "type": "done", "stop_reason": "end_turn" }),
                )?;
                send_result(&mut stdout, id, json!({ "ok": true }))?;
            }
            other => {
                send_error(
                    &mut stdout,
                    id,
                    -32601,
                    &format!("method not found: {other}"),
                )?;
            }
        }
    }
    Ok(())
}
