use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FallbackTarget {
    pub provider_id: String,
    pub model_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailoverConfig {
    pub enabled: bool,
    #[serde(default)]
    pub cooldown_secs: u64,
    #[serde(default)]
    pub fallbacks: Vec<FallbackTarget>,
}

impl Default for FailoverConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cooldown_secs: 90,
            fallbacks: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderUsageRecord {
    pub requests: u64,
    pub errors: u64,
    pub rate_limits: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_cost_usd: f64,
    pub last_error: Option<String>,
    pub cooldown_until: u64,
    pub last_used_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct StoredUsage {
    providers: HashMap<String, ProviderUsageRecord>,
}

pub struct FailoverManager {
    config_path: PathBuf,
    usage_path: PathBuf,
    config: RwLock<FailoverConfig>,
    usage: RwLock<HashMap<String, ProviderUsageRecord>>,
}

impl FailoverManager {
    pub fn load(data_dir: &Path) -> Self {
        let config_path = data_dir.join("failover.json");
        let usage_path = data_dir.join("usage-limits.json");
        let config: FailoverConfig = fs::read_to_string(&config_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let stored: StoredUsage = fs::read_to_string(&usage_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Self {
            config_path,
            usage_path,
            config: RwLock::new(config),
            usage: RwLock::new(stored.providers),
        }
    }

    pub fn config(&self) -> FailoverConfig {
        self.config.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn set_config(&self, next: FailoverConfig) -> FailoverConfig {
        let normalized = FailoverConfig {
            enabled: next.enabled,
            cooldown_secs: next.cooldown_secs.clamp(10, 3600),
            fallbacks: next.fallbacks,
        };
        if let Ok(mut g) = self.config.write() {
            *g = normalized.clone();
        }
        if let Some(parent) = self.config_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&normalized) {
            let _ = fs::write(&self.config_path, text);
        }
        normalized
    }

    fn persist_usage(&self) {
        let map = self.usage.read().map(|g| g.clone()).unwrap_or_default();
        if let Some(parent) = self.usage_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&StoredUsage { providers: map }) {
            let _ = fs::write(&self.usage_path, text);
        }
    }

    pub fn record_success(
        &self,
        provider_id: &str,
        model_id: &str,
        input_tokens: u64,
        output_tokens: u64,
        reasoning_tokens: u64,
        cost_usd: f64,
    ) {
        let key = format!("{provider_id}/{model_id}");
        if let Ok(mut g) = self.usage.write() {
            let entry = g.entry(key).or_default();
            entry.requests += 1;
            entry.input_tokens += input_tokens;
            entry.output_tokens += output_tokens;
            entry.reasoning_tokens += reasoning_tokens;
            entry.total_cost_usd += cost_usd;
            entry.cooldown_until = 0;
            entry.last_error = None;
            entry.last_used_at = now_secs();
        }
        self.persist_usage();
    }

    pub fn record_failure(&self, provider_id: &str, model_id: &str, error: &str) {
        let key = format!("{provider_id}/{model_id}");
        let is_rate = error.contains("429")
            || error.to_ascii_lowercase().contains("rate limit")
            || error.to_ascii_lowercase().contains("quota");
        let cd = self.config().cooldown_secs.max(30);
        if let Ok(mut g) = self.usage.write() {
            let entry = g.entry(key).or_default();
            entry.requests += 1;
            entry.errors += 1;
            if is_rate {
                entry.rate_limits += 1;
            }
            entry.last_error = Some(error.chars().take(240).collect());
            entry.cooldown_until = now_secs() + cd;
            entry.last_used_at = now_secs();
        }
        self.persist_usage();
    }

    pub fn is_in_cooldown(&self, provider_id: &str, model_id: &str) -> bool {
        let key = format!("{provider_id}/{model_id}");
        let now = now_secs();
        self.usage
            .read()
            .ok()
            .and_then(|g| g.get(&key).map(|r| r.cooldown_until > now))
            .unwrap_or(false)
    }

    pub fn should_failover(error: &str) -> bool {
        let lower = error.to_ascii_lowercase();
        [
            "429",
            "500",
            "502",
            "503",
            "504",
            "rate limit",
            "overloaded",
            "quota",
            "timeout",
            "timed out",
            "model_not_found",
            "model_deprecated",
            "model_not_in_accessible_catalog",
            "connection refused",
        ]
        .iter()
        .any(|p| lower.contains(p))
    }

    pub fn select_fallback(
        &self,
        failed_provider: &str,
        failed_model: &str,
        available: &[(String, String)],
    ) -> Option<FallbackTarget> {
        let cfg = self.config();
        if !cfg.enabled {
            return None;
        }
        for target in &cfg.fallbacks {
            if target.provider_id == failed_provider && target.model_id == failed_model {
                continue;
            }
            if !self.is_in_cooldown(&target.provider_id, &target.model_id)
                && available
                    .iter()
                    .any(|(p, m)| p == &target.provider_id && m == &target.model_id)
            {
                return Some(target.clone());
            }
        }
        for (p, m) in available {
            if p == failed_provider && m == failed_model {
                continue;
            }
            if !self.is_in_cooldown(p, m) {
                return Some(FallbackTarget {
                    provider_id: p.clone(),
                    model_id: m.clone(),
                });
            }
        }
        None
    }

    pub fn usage_snapshot(&self) -> Value {
        let now = now_secs();
        let cfg = self.config();
        let map = self.usage.read().map(|g| g.clone()).unwrap_or_default();
        let mut total_requests = 0u64;
        let mut total_errors = 0u64;
        let mut total_cost = 0.0f64;
        let mut items: Vec<Value> = map
            .into_iter()
            .map(|(key, rec)| {
                total_requests += rec.requests;
                total_errors += rec.errors;
                total_cost += rec.total_cost_usd;
                let cooldown_remaining = rec.cooldown_until.saturating_sub(now);
                json!({
                    "key": key,
                    "requests": rec.requests,
                    "errors": rec.errors,
                    "rateLimits": rec.rate_limits,
                    "inputTokens": rec.input_tokens,
                    "outputTokens": rec.output_tokens,
                    "reasoningTokens": rec.reasoning_tokens,
                    "totalCostUsd": (rec.total_cost_usd * 10_000.0).round() / 10_000.0,
                    "cooldownRemainingSecs": cooldown_remaining,
                    "healthy": cooldown_remaining == 0,
                    "lastError": rec.last_error,
                    "lastUsedAt": rec.last_used_at,
                })
            })
            .collect();
        items.sort_by(|a, b| b["requests"].as_u64().cmp(&a["requests"].as_u64()));
        json!({
            "failover": cfg,
            "summary": {
                "totalRequests": total_requests,
                "totalErrors": total_errors,
                "totalCostUsd": (total_cost * 10_000.0).round() / 10_000.0,
            },
            "models": items,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cooldown_and_fallback_selection_work() {
        let dir = std::env::temp_dir().join(format!("onethy-fo-{}", uuid::Uuid::new_v4().simple()));
        let mgr = FailoverManager::load(&dir);
        mgr.record_failure("openai", "gpt-a", "HTTP 429 rate limit exceeded");
        assert!(mgr.is_in_cooldown("openai", "gpt-a"));
        let picked = mgr.select_fallback(
            "openai",
            "gpt-a",
            &[
                ("openai".to_string(), "gpt-a".to_string()),
                ("anthropic".to_string(), "claude-sonnet".to_string()),
            ],
        );
        assert_eq!(picked.as_ref().map(|x| x.provider_id.as_str()), Some("anthropic"));
        let _ = fs::remove_dir_all(dir);
    }
}
