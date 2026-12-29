//! Isolated out-of-process JSON-RPC 2.0 plugin host and SHA-256 verification layer for `pica`.

pub mod error;
pub mod host;
pub mod protocol;
pub mod verify;

pub use error::{PluginError, Result};
pub use host::PluginHost;
pub use protocol::{
    JsonRpcErrorObject, JsonRpcIncoming, JsonRpcRequest, PluginAccountSummary, PluginAuthStatus,
    PluginChatMessage, PluginChatRequest, PluginHttpFetchRequest, PluginHttpStreamEvent,
    PluginManifest, PluginModel, PluginStreamEvent, JSONRPC_VERSION, METHOD_AUTH_LOGIN,
    METHOD_AUTH_STATUS, METHOD_CHAT_SEND, METHOD_HTTP_CHUNK, METHOD_HTTP_FETCH,
    METHOD_MODELS_LIST, METHOD_PLUGIN_MANIFEST, METHOD_QUOTA_FETCH, METHOD_STREAM_CHUNK,
    PLUGIN_PROTOCOL_VERSION,
};
pub use verify::{compute_file_sha256, verify_plugin_binary};
