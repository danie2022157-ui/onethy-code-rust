//! AutoMode (Omni Fusion) routing, shared by every client.
//!
//! The engine applies this at the start of each turn when
//! `config.automode.enabled` is set, so TUI, Web UI, desktop and API all
//! behave the same. Clients may still route locally for display, but the
//! engine decision is authoritative. Subagents never re-route: they inherit
//! the parent turn's model.

use onethy_protocol::v2::{ModelInfoV2, ModelRef, ModelVariant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoTier {
    #[default]
    Auto,
    Efficiency,
    Balanced,
    Intelligence,
}

impl AutoTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Efficiency => "Efficiency",
            Self::Balanced => "Balanced",
            Self::Intelligence => "Intelligence",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Efficiency => "efficiency",
            Self::Balanced => "balanced",
            Self::Intelligence => "intelligence",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "efficiency" | "fast" => Self::Efficiency,
            "balanced" => Self::Balanced,
            "intelligence" | "high" => Self::Intelligence,
            _ => Self::Auto,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Efficiency,
            Self::Efficiency => Self::Balanced,
            Self::Balanced => Self::Intelligence,
            Self::Intelligence => Self::Auto,
        }
    }
}

/// Classify a model into a routing tier by id/name heuristics.
pub fn classify_model_tier(id: &str, name: &str) -> &'static str {
    let t = format!("{id} {name}").to_ascii_lowercase();
    if ["flash", "mini", "haiku", "nano", "lite", "small", "fast"]
        .iter()
        .any(|k| t.contains(k))
    {
        "efficiency"
    } else if [
        "opus", "gpt-5", "gpt-6", "o3", "o1", "pro", "sonnet-4", "sonnet-5", "r1", "max",
        "large",
    ]
    .iter()
    .any(|k| t.contains(k))
    {
        "intelligence"
    } else {
        "balanced"
    }
}

const COMPLEX_STEMS: &[&str] = &["refator", "migra", "implement", "otimiz"];
const COMPLEX_WORDS: &[&str] = &[
    "arquitetura",
    "debug",
    "corrija",
    "security",
    "plan",
    "design",
    "stack",
    "error",
    "crash",
    "bug",
    "test",
    "async",
    "sql",
    "rust",
];

fn prompt_is_complex(prompt: &str) -> bool {
    if prompt.chars().count() >= 240 || prompt.contains('\n') {
        return true;
    }
    // Word-boundary matching so "testamento" does not trigger "test",
    // while stems still catch "refatore"/"migração"/"implementar".
    let lower = prompt.to_ascii_lowercase();
    lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .any(|word| {
            COMPLEX_WORDS.contains(&word)
                || COMPLEX_STEMS.iter().any(|stem| word.starts_with(stem))
        })
}

/// Resolve (target tier, effort) for a prompt under the given tier setting.
pub fn classify_prompt(tier: AutoTier, prompt: &str) -> (&'static str, &'static str) {
    match tier {
        AutoTier::Efficiency => ("efficiency", "low"),
        AutoTier::Balanced => ("balanced", "medium"),
        AutoTier::Intelligence => ("intelligence", "high"),
        AutoTier::Auto => {
            if prompt_is_complex(prompt) {
                ("intelligence", "high")
            } else if prompt.chars().count() <= 64 {
                ("efficiency", "low")
            } else {
                ("balanced", "medium")
            }
        }
    }
}

fn resolve_model_variant(variants: &[ModelVariant], target: &str) -> Option<String> {
    if variants.is_empty() {
        return None;
    }
    if variants.iter().any(|v| v.id == target) {
        return Some(target.to_string());
    }
    let fallbacks: &[&str] = match target {
        "high" => &["xhigh", "max", "medium"],
        "low" => &["minimal", "medium"],
        "medium" => &["low", "high"],
        _ => &[],
    };
    for fb in fallbacks {
        if variants.iter().any(|v| v.id == *fb) {
            return Some((*fb).to_string());
        }
    }
    Some(variants[0].id.clone())
}

/// Route one prompt. Disabled AutoMode preserves the selected model and
/// effort exactly; enabled picks a model from the target tier (same provider
/// first) and the routed effort, unless a manual effort overrides it.
pub fn route_for_prompt(
    models: &[ModelInfoV2],
    selected: &ModelRef,
    manual_effort: Option<&str>,
    enabled: bool,
    tier: AutoTier,
    prompt: &str,
) -> ModelRef {
    if !enabled {
        return ModelRef {
            id: selected.id.clone(),
            provider_id: selected.provider_id.clone(),
            variant: manual_effort
                .map(ToString::to_string)
                .or_else(|| selected.variant.clone()),
        };
    }

    let (target_tier, auto_effort) = classify_prompt(tier, prompt);
    let chosen = models
        .iter()
        .find(|m| {
            m.enabled
                && m.provider_id == selected.provider_id
                && classify_model_tier(&m.id, &m.name) == target_tier
        })
        .or_else(|| {
            models
                .iter()
                .find(|m| m.enabled && classify_model_tier(&m.id, &m.name) == target_tier)
        })
        .or_else(|| {
            models
                .iter()
                .find(|m| m.provider_id == selected.provider_id && m.id == selected.id)
        });

    let (provider_id, id, variants) = match chosen {
        Some(m) => (m.provider_id.clone(), m.id.clone(), m.variants.as_slice()),
        None => (selected.provider_id.clone(), selected.id.clone(), &[][..]),
    };
    let variant = match manual_effort {
        Some(manual) => Some(manual.to_string()),
        None => resolve_model_variant(variants, auto_effort),
    };
    ModelRef {
        id,
        provider_id,
        variant,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onethy_protocol::v2::{ModelCapabilities, ModelLimit, ModelTime};

    fn mk(id: &str, name: &str, efforts: &[&str]) -> ModelInfoV2 {
        ModelInfoV2 {
            id: id.to_string(),
            model_id: id.to_string(),
            provider_id: "github-copilot".to_string(),
            canonical: None,
            model_type: Some("chat".to_string()),
            family: None,
            name: name.to_string(),
            compatibility: None,
            package: None,
            settings: serde_json::json!({}),
            headers: Default::default(),
            body: serde_json::json!({}),
            capabilities: ModelCapabilities {
                tools: true,
                input: vec!["text".to_string()],
                output: vec!["text".to_string()],
                temperature: None,
            },
            variants: efforts
                .iter()
                .map(|e| ModelVariant {
                    id: (*e).to_string(),
                    settings: Some(serde_json::json!({ "effort": e })),
                    headers: None,
                    body: None,
                })
                .collect(),
            time: ModelTime { released: 0 },
            cost: vec![],
            status: "active".to_string(),
            enabled: true,
            limit: ModelLimit {
                context: 128_000,
                input: None,
                output: Some(16_384),
            },
        }
    }

    fn models() -> Vec<ModelInfoV2> {
        vec![
            mk("gemini-3.8-flash", "Gemini 3.8 Flash", &["low", "medium"]),
            mk(
                "claude-sonnet-5",
                "Claude Sonnet 5",
                &["low", "medium", "high", "max"],
            ),
        ]
    }

    fn selected() -> ModelRef {
        ModelRef {
            id: "claude-sonnet-5".to_string(),
            provider_id: "github-copilot".to_string(),
            variant: None,
        }
    }

    #[test]
    fn disabled_preserves_manual_model_exactly() {
        let routed = route_for_prompt(
            &models(),
            &selected(),
            None,
            false,
            AutoTier::Auto,
            "oi, tudo bem?",
        );
        assert_eq!(routed.id, "claude-sonnet-5");
        assert_eq!(routed.variant, None);
    }

    #[test]
    fn simple_prompt_saves_with_efficiency() {
        let routed = route_for_prompt(
            &models(),
            &selected(),
            None,
            true,
            AutoTier::Auto,
            "oi, tudo bem?",
        );
        assert_eq!(routed.id, "gemini-3.8-flash");
        assert_eq!(routed.variant.as_deref(), Some("low"));
    }

    #[test]
    fn complex_prompt_rises_to_intelligence() {
        let routed = route_for_prompt(
            &models(),
            &selected(),
            None,
            true,
            AutoTier::Auto,
            "refatore a arquitetura async em rust e corrija o bug",
        );
        assert_eq!(routed.id, "claude-sonnet-5");
        assert_eq!(routed.variant.as_deref(), Some("high"));
    }

    #[test]
    fn forced_tier_is_respected() {
        let routed = route_for_prompt(
            &models(),
            &selected(),
            None,
            true,
            AutoTier::Intelligence,
            "oi",
        );
        assert_eq!(routed.id, "claude-sonnet-5");
        assert_eq!(routed.variant.as_deref(), Some("high"));
    }

    #[test]
    fn keyword_word_boundary_avoids_false_positive() {
        assert_eq!(
            classify_prompt(AutoTier::Auto, "meu testamento ficou pronto"),
            ("efficiency", "low")
        );
        assert_eq!(
            classify_prompt(AutoTier::Auto, "rode o test de novo"),
            ("intelligence", "high")
        );
    }
}
