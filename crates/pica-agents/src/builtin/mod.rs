pub mod agy;
pub mod agy_cli;
pub mod claude_code;
pub mod codex;
pub mod gemini_cli;
pub mod omp;
pub mod opencode;

pub use agy::AgyDesktopAdapter;
pub use agy_cli::{build_agy_launch_spec, AgyCliAdapter};
pub use claude_code::ClaudeCodeAdapter;
pub use codex::CodexAdapter;
pub use gemini_cli::GeminiCliAdapter;
pub use omp::OmpAdapter;
pub use opencode::OpenCodeAdapter;

use crate::types::AgentAdapter;

/// Returns all built-in coding-agent adapters in canonical display order.
pub fn builtin_adapters() -> Vec<Box<dyn AgentAdapter>> {
    vec![
        Box::new(OmpAdapter),
        Box::new(AgyCliAdapter),
        Box::new(AgyDesktopAdapter),
        Box::new(ClaudeCodeAdapter),
        Box::new(CodexAdapter),
        Box::new(GeminiCliAdapter),
        Box::new(OpenCodeAdapter),
    ]
}
