use pica_types::AppConfig;
use serde::{Deserialize, Serialize};

use crate::error::{Result, RouterError};

/// Deterministic key identifying a provider/model/credential tuple for routing,
/// health tracking, quota signals, and sticky affinity.
pub fn format_member_key(provider_id: &str, model_id: &str, key_ref: Option<&str>) -> String {
    match key_ref {
        Some(k) if !k.is_empty() => format!("{provider_id}:{model_id}:{k}"),
        _ => format!("{provider_id}:{model_id}"),
    }
}

/// Parsed routing target from an incoming model identifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelTarget {
    Group {
        group_id: String,
    },
    Direct {
        provider_id: String,
        model_id: String,
    },
}

impl ModelTarget {
    /// Parses a requested model string against `config`:
    ///
    /// 1. `group/<group_id>` -> `ModelTarget::Group`
    /// 2. `pica/<provider_id>/<model_id>` -> `ModelTarget::Direct` (preserving slashes in `model_id`)
    /// 3. Exact existing group id -> `ModelTarget::Group`
    /// 4. `<provider_id>/<model_id>` -> `ModelTarget::Direct` (preserving slashes in `model_id`)
    /// 5. Bare `<model_id>` -> first enabled provider owning that model, else `config.default_group`.
    pub fn parse(raw: &str, config: &AppConfig) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(RouterError::EmptyModel);
        }

        if let Some(rest) = trimmed.strip_prefix("group/") {
            let group_id = rest.trim();
            if group_id.is_empty() {
                return Err(RouterError::InvalidTarget(trimmed.to_string()));
            }
            return Ok(Self::Group {
                group_id: group_id.to_string(),
            });
        }

        if let Some(rest) = trimmed.strip_prefix("pica/") {
            return parse_direct_pair(rest, trimmed);
        }

        // Check group ids before splitting on '/' so group ids always take precedence
        // (including if a group id is disabled, failing closed instead of rerouting elsewhere).
        if config.find_group(trimmed).is_some() {
            return Ok(Self::Group {
                group_id: trimmed.to_string(),
            });
        }

        if trimmed.contains('/') {
            return parse_direct_pair(trimmed, trimmed);
        }

        if let Some(provider) = config
            .providers
            .iter()
            .find(|p| p.enabled && p.models.iter().any(|m| m.id == trimmed && m.enabled))
        {
            return Ok(Self::Direct {
                provider_id: provider.id.clone(),
                model_id: trimmed.to_string(),
            });
        }

        if let Some(default_group) = config.default_group.as_deref().map(str::trim) {
            if !default_group.is_empty() {
                return Ok(Self::Group {
                    group_id: default_group.to_string(),
                });
            }
        }

        Err(RouterError::TargetNotFound(trimmed.to_string()))
    }
}

fn parse_direct_pair(pair: &str, original: &str) -> Result<ModelTarget> {
    let Some((provider_id, model_id)) = pair.split_once('/') else {
        return Err(RouterError::InvalidTarget(original.to_string()));
    };
    if provider_id.trim().is_empty() || model_id.trim().is_empty() {
        return Err(RouterError::InvalidTarget(original.to_string()));
    }
    Ok(ModelTarget::Direct {
        provider_id: provider_id.to_string(),
        model_id: model_id.to_string(),
    })
}

/// One ordered upstream attempt produced by [`crate::RouterEngine::plan_route`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteCandidate {
    pub provider_id: String,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_ref: Option<String>,
    pub member_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    pub reason: String,
    /// Optional per-key cooldown override in seconds from `ProviderKeyEntry.cooldown_secs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_secs: Option<u64>,
}

impl RouteCandidate {
    /// Returns the `provider_id:key_ref` sliding-window key when a non-empty `key_ref` is present.
    pub fn provider_key_window_key(&self) -> Option<String> {
        self.key_ref
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|kr| format!("{}:{}", self.provider_id, kr))
    }
}

/// Detailed failover plan produced by [`crate::RouterEngine::plan_route_detailed`].
///
/// Carries the ordered candidates along with the group's failover, retry, and cooldown policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutePlan {
    pub candidates: Vec<RouteCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    /// Maximum failover retries after the initial attempt (`0` = unlimited / try all candidates).
    #[serde(default)]
    pub max_retries: u32,
    #[serde(default = "pica_types::default_failover_on_statuses")]
    pub failover_on_statuses: Vec<u16>,
    #[serde(default = "default_cooldown_base")]
    pub cooldown_base_secs: u64,
    #[serde(default = "default_cooldown_max")]
    pub cooldown_max_secs: u64,
}

fn default_cooldown_base() -> u64 {
    crate::health::BASE_COOLDOWN_SECS
}

fn default_cooldown_max() -> u64 {
    crate::health::MAX_COOLDOWN_SECS
}

impl RoutePlan {
    pub fn direct(candidates: Vec<RouteCandidate>) -> Self {
        Self {
            candidates,
            group_id: None,
            max_retries: 0,
            failover_on_statuses: pica_types::default_failover_on_statuses(),
            cooldown_base_secs: default_cooldown_base(),
            cooldown_max_secs: default_cooldown_max(),
        }
    }
}
