use chrono::NaiveDate;
use onethy_protocol::v2::{
    CredentialEntry, IntegrationConnectionInfo, IntegrationInfo, ModelCapabilities, ModelCostCache,
    ModelCostTier, ModelInfoV2, ModelLimit, ModelRef, ModelTime, ModelVariant, ProviderInfoV2,
};
use onethy_protocol::{ProviderConfig, ProviderKind};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

const LIVE_CATALOG_URL: &str = "https://models.opencode.ai/experimental/v2.0/api.json?type=chat,decision,image";

#[derive(Debug, Clone)]
pub struct ModelRoute {
    pub provider_id: String,
    pub model_id: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub env_vars: Vec<String>,
    pub default_api_key: Option<String>,
    pub reasoning_field: Option<String>,
    pub supports_reasoning: bool,
}

#[derive(Debug, Clone)]
pub struct LoadedProviderRecord {
    pub info: ProviderInfoV2,
    pub env_vars: Vec<String>,
    pub models: Vec<ModelInfoV2>,
    pub routes: HashMap<String, ModelRoute>,
}

#[derive(Debug, Clone)]
pub struct ModelsCatalog {
    pub source_path: Option<PathBuf>,
    pub providers: BTreeMap<String, LoadedProviderRecord>,
}

#[derive(Debug, Deserialize)]
struct RawCatalogProvider {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    env: Vec<String>,
    #[serde(default)]
    models: HashMap<String, RawCatalogModel>,
}

#[derive(Debug, Deserialize)]
struct RawCatalogModel {
    #[serde(default)]
    id: Option<String>,
    #[serde(rename = "type", default)]
    model_type: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    family: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    modalities: Option<RawModalities>,
    #[serde(default)]
    capabilities: Option<RawCapabilities>,
    #[serde(default)]
    limit: Option<RawLimit>,
    #[serde(default)]
    cost: Option<Value>,
    #[serde(default)]
    api: Option<Value>,
    #[serde(default)]
    recommended_api: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct RawModalities {
    #[serde(default)]
    input: Vec<String>,
    #[serde(default)]
    output: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
struct RawCapabilities {
    #[serde(default)]
    tools: Option<RawToolsCap>,
    #[serde(default)]
    reasoning: Option<RawReasoningCap>,
    #[serde(default)]
    temperature: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
struct RawReasoningCap {
    #[serde(default)]
    supported: Option<bool>,
    #[serde(default)]
    effort: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
struct RawToolsCap {
    #[serde(default)]
    supported: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
struct RawLimit {
    #[serde(default)]
    context: Option<u64>,
    #[serde(default)]
    input: Option<u64>,
    #[serde(default)]
    output: Option<u64>,
}

impl ModelsCatalog {
    pub fn load_default() -> Self {
        let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = candidate_catalog_paths()
            .into_iter()
            .filter_map(|p| {
                let modified = std::fs::metadata(&p).ok()?.modified().ok()?;
                Some((modified, p))
            })
            .collect();
        // Prefer the newest valid catalog file so a freshly cached live catalog
        // always beats a stale bundled/env models-catalog.json.
        candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, candidate) in candidates {
            if let Ok(raw) = std::fs::read_to_string(&candidate) {
                if let Ok(mut catalog) = Self::from_json_str(&raw) {
                    catalog.source_path = Some(candidate);
                    return catalog;
                }
            }
        }
        Self::builtin_fallback()
    }

    pub fn from_json_str(raw: &str) -> Result<Self, serde_json::Error> {
        let parsed: HashMap<String, RawCatalogProvider> = serde_json::from_str(raw)?;
        Ok(Self::from_raw_map(parsed))
    }

    fn from_raw_map(parsed: HashMap<String, RawCatalogProvider>) -> Self {
        let mut providers = BTreeMap::new();

        for (provider_id, raw_prov) in parsed {
            if matches!(
                provider_id.as_str(),
                "azure-cognitive-services" | "google-vertex-anthropic"
            ) {
                continue;
            }

            let env_vars = raw_prov.env.clone();
            let provider_name = raw_prov.name.clone().unwrap_or_else(|| provider_id.clone());
            let mut models = Vec::new();
            let mut routes = HashMap::new();
            let mut default_pkg = "@opencode/ai/providers/openai-compatible".to_string();

            for (model_key, raw_model) in raw_prov.models {
                let status = raw_model
                    .status
                    .clone()
                    .unwrap_or_else(|| "active".to_string());
                if status == "deprecated" {
                    continue;
                }
                let model_type = raw_model
                    .model_type
                    .clone()
                    .unwrap_or_else(|| "chat".to_string());
                if model_type != "chat" && model_type != "image" && model_type != "decision" {
                    continue;
                }

                let model_id = raw_model.id.clone().unwrap_or_else(|| model_key.clone());
                let (kind, base_url, pkg, reasoning_field) = resolve_api_route(
                    &provider_id,
                    raw_model.api.as_ref(),
                    raw_model.recommended_api.as_deref(),
                );
                if !pkg.is_empty() {
                    default_pkg = pkg.clone();
                }

                let released = parse_release_ms(raw_model.release_date.as_deref());
                let cost_tier = parse_cost_tier(raw_model.cost.as_ref());
                let is_free = cost_tier.input == 0.0 && cost_tier.output == 0.0;
                let default_api_key = if provider_id == "opencode" && is_free {
                    Some("public".to_string())
                } else {
                    None
                };

                let modalities = raw_model.modalities.unwrap_or_default();
                let caps = raw_model.capabilities.unwrap_or_default();
                let limit = raw_model.limit.unwrap_or_default();
                let supports_reasoning = caps
                    .reasoning
                    .as_ref()
                    .and_then(|r| r.supported)
                    .unwrap_or(false);
                let variants: Vec<ModelVariant> = if supports_reasoning {
                    let raw_efforts = caps
                        .reasoning
                        .as_ref()
                        .map(|r| r.effort.clone())
                        .unwrap_or_default();
                    let efforts: Vec<String> = if raw_efforts.is_empty() {
                        vec!["low".to_string(), "medium".to_string(), "high".to_string()]
                    } else {
                        raw_efforts
                    };
                    efforts
                        .into_iter()
                        .map(|eff| ModelVariant {
                            settings: Some(json!({ "effort": eff })),
                            id: eff,
                            headers: None,
                            body: None,
                        })
                        .collect()
                } else {
                    Vec::new()
                };

                let info = ModelInfoV2 {
                    id: model_id.clone(),
                    model_id: model_id.clone(),
                    provider_id: provider_id.clone(),
                    canonical: None,
                    model_type: Some(model_type),
                    family: raw_model.family,
                    name: raw_model.name.unwrap_or_else(|| model_id.clone()),
                    compatibility: None,
                    package: Some(pkg),
                    settings: json!({}),
                    headers: BTreeMap::new(),
                    body: json!({}),
                    capabilities: ModelCapabilities {
                        tools: caps.tools.and_then(|t| t.supported).unwrap_or(true),
                        input: normalize_modalities(&modalities.input, "text"),
                        output: normalize_modalities(&modalities.output, "text"),
                        temperature: caps.temperature,
                    },
                    variants,
                    time: ModelTime { released },
                    cost: vec![cost_tier],
                    status,
                    enabled: true,
                    limit: ModelLimit {
                        context: limit.context.unwrap_or(128_000),
                        input: limit.input,
                        output: limit.output,
                    },
                };

                routes.insert(
                    model_id.clone(),
                    ModelRoute {
                        provider_id: provider_id.clone(),
                        model_id: model_id.clone(),
                        kind,
                        base_url,
                        env_vars: env_vars.clone(),
                        default_api_key,
                        reasoning_field,
                        supports_reasoning,
                    },
                );
                models.push(info);
            }

            if models.is_empty() {
                continue;
            }
            models.sort_by(|a, b| b.time.released.cmp(&a.time.released).then_with(|| a.id.cmp(&b.id)));

            let info = ProviderInfoV2 {
                id: provider_id.clone(),
                canonical: None,
                integration_id: Some(provider_id.clone()),
                name: provider_name,
                activation: if provider_id == "opencode" {
                    "enabled".to_string()
                } else {
                    "auto".to_string()
                },
                package: default_pkg,
                compatibility: None,
                settings: json!({}),
                headers: BTreeMap::new(),
                body: json!({}),
            };

            providers.insert(
                provider_id,
                LoadedProviderRecord {
                    info,
                    env_vars,
                    models,
                    routes,
                },
            );
        }

        Self {
            source_path: None,
            providers,
        }
    }

    pub fn builtin_fallback() -> Self {
        let fallback = json!({
            "opencode": {
                "name": "OpenCode",
                "env": ["OPENCODE_API_KEY"],
                "models": {
                    "big-pickle": {
                        "id": "big-pickle",
                        "type": "chat",
                        "name": "Big Pickle",
                        "family": "big-pickle",
                        "release_date": "2025-10-17",
                        "modalities": { "input": ["text"], "output": ["text"] },
                        "capabilities": { "tools": { "supported": true }, "temperature": true },
                        "limit": { "context": 200000, "input": 160000, "output": 32000 },
                        "cost": { "text": { "input": { "price": 0 }, "output": { "price": 0 } } },
                        "api": { "chat-completions": { "base_url": "https://opencode.ai/inference/openai/v1", "compatibility": { "reasoning_field": "reasoning_content" } } }
                    }
                }
            },
            "openai": {
                "name": "OpenAI",
                "env": ["OPENAI_API_KEY"],
                "models": {
                    "gpt-4.1-mini": {
                        "id": "gpt-4.1-mini",
                        "type": "chat",
                        "name": "GPT-4.1 Mini",
                        "family": "gpt",
                        "release_date": "2025-04-14",
                        "modalities": { "input": ["text", "image/png"], "output": ["text"] },
                        "capabilities": { "tools": { "supported": true }, "temperature": true },
                        "limit": { "context": 1000000, "output": 32768 },
                        "cost": { "text": { "input": { "price": 0.4 }, "output": { "price": 1.6 } } },
                        "api": { "chat-completions": { "base_url": "https://api.openai.com/v1" } }
                    }
                }
            },
            "anthropic": {
                "name": "Anthropic",
                "env": ["ANTHROPIC_API_KEY"],
                "models": {
                    "claude-sonnet-4-20250514": {
                        "id": "claude-sonnet-4-20250514",
                        "type": "chat",
                        "name": "Claude Sonnet 4",
                        "family": "claude",
                        "release_date": "2025-05-14",
                        "modalities": { "input": ["text", "image/png"], "output": ["text"] },
                        "capabilities": { "tools": { "supported": true }, "temperature": true },
                        "limit": { "context": 200000, "output": 64000 },
                        "cost": { "text": { "input": { "price": 3.0 }, "output": { "price": 15.0 } } },
                        "api": { "messages": { "base_url": "https://api.anthropic.com/v1" } }
                    }
                }
            },
            "google": {
                "name": "Google",
                "env": ["GEMINI_API_KEY", "GOOGLE_API_KEY", "GOOGLE_GENERATIVE_AI_API_KEY"],
                "models": {
                    "gemini-2.5-flash": {
                        "id": "gemini-2.5-flash",
                        "type": "chat",
                        "name": "Gemini 2.5 Flash",
                        "family": "gemini",
                        "release_date": "2025-04-17",
                        "modalities": { "input": ["text", "image/png"], "output": ["text"] },
                        "capabilities": { "tools": { "supported": true }, "temperature": true },
                        "limit": { "context": 1000000, "output": 65536 },
                        "cost": { "text": { "input": { "price": 0.15 }, "output": { "price": 0.6 } } },
                        "api": { "generate-content": { "base_url": "https://generativelanguage.googleapis.com/v1beta" } }
                    }
                }
            },
            "openrouter": {
                "name": "OpenRouter",
                "env": ["OPENROUTER_API_KEY"],
                "models": {
                    "openrouter/free": {
                        "id": "openrouter/free",
                        "type": "chat",
                        "name": "OpenRouter Free Router",
                        "family": "openrouter",
                        "release_date": "2025-06-01",
                        "modalities": { "input": ["text"], "output": ["text"] },
                        "capabilities": { "tools": { "supported": true }, "temperature": true },
                        "limit": { "context": 128000, "output": 16384 },
                        "cost": { "text": { "input": { "price": 0 }, "output": { "price": 0 } } },
                        "api": { "chat-completions": { "base_url": "https://openrouter.ai/api/v1", "compatibility": { "reasoning_field": "reasoning" } } }
                    }
                }
            }
        });
        Self::from_json_str(&fallback.to_string()).unwrap_or(Self {
            source_path: None,
            providers: BTreeMap::new(),
        })
    }

    pub fn is_provider_connected(
        &self,
        provider_id: &str,
        saved_keys: &HashMap<String, String>,
        local_active: &[String],
    ) -> bool {
        if saved_keys
            .get(provider_id)
            .is_some_and(|v| !v.trim().is_empty())
        {
            return true;
        }
        if provider_id == "opencode" {
            return std::env::var("OPENCODE_DISABLE_FREE_MODELS")
                .map(|v| v != "1" && !v.eq_ignore_ascii_case("true"))
                .unwrap_or(true);
        }
        if local_active.iter().any(|p| p == provider_id) {
            return true;
        }
        if let Some(rec) = self.providers.get(provider_id) {
            return rec
                .env_vars
                .iter()
                .any(|env_name| std::env::var(env_name).is_ok_and(|v| !v.trim().is_empty()));
        }
        false
    }

    pub fn has_explicit_key(
        &self,
        provider_id: &str,
        saved_keys: &HashMap<String, String>,
    ) -> Option<String> {
        if let Some(k) = saved_keys.get(provider_id) {
            if !k.trim().is_empty() {
                return Some(k.trim().to_string());
            }
        }
        if let Some(rec) = self.providers.get(provider_id) {
            for env_name in &rec.env_vars {
                if let Ok(val) = std::env::var(env_name) {
                    if !val.trim().is_empty() {
                        return Some(val.trim().to_string());
                    }
                }
            }
        }
        None
    }

    pub fn available_providers(
        &self,
        saved_keys: &HashMap<String, String>,
        local_active: &[String],
    ) -> Vec<ProviderInfoV2> {
        self.providers
            .iter()
            .filter(|(id, _)| self.is_provider_connected(id, saved_keys, local_active))
            .map(|(_, rec)| {
                let mut info = rec.info.clone();
                info.activation = "enabled".to_string();
                info
            })
            .collect()
    }

    pub fn available_models(
        &self,
        model_type: Option<&str>,
        saved_keys: &HashMap<String, String>,
        local_active: &[String],
    ) -> Vec<ModelInfoV2> {
        let mut out = Vec::new();
        for (provider_id, rec) in &self.providers {
            if !self.is_provider_connected(provider_id, saved_keys, local_active) {
                continue;
            }
            let explicit_key = self.has_explicit_key(provider_id, saved_keys).is_some();
            for model in &rec.models {
                if let Some(filter_type) = model_type {
                    if model.model_type.as_deref() != Some(filter_type) {
                        continue;
                    }
                }
                let mut item = model.clone();
                if provider_id == "opencode" && !explicit_key {
                    let is_free = item
                        .cost
                        .first()
                        .is_some_and(|c| c.input == 0.0 && c.output == 0.0);
                    item.enabled = is_free;
                    if !item.enabled {
                        continue;
                    }
                }
                out.push(item);
            }
        }
        out.sort_by(|a, b| {
            let a_free = a.provider_id == "opencode" && a.id == "big-pickle";
            let b_free = b.provider_id == "opencode" && b.id == "big-pickle";
            b_free
                .cmp(&a_free)
                .then_with(|| b.time.released.cmp(&a.time.released))
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    pub fn default_model_v2(
        &self,
        saved_keys: &HashMap<String, String>,
        local_active: &[String],
    ) -> Option<ModelInfoV2> {
        let models = self.available_models(Some("chat"), saved_keys, local_active);
        models
            .iter()
            .find(|m| m.provider_id == "opencode" && m.id == "big-pickle")
            .cloned()
            .or_else(|| models.into_iter().next())
    }

    pub fn default_model_ref(
        &self,
        saved_keys: &HashMap<String, String>,
        local_active: &[String],
    ) -> ModelRef {
        if let Some(m) = self.default_model_v2(saved_keys, local_active) {
            return ModelRef {
                id: m.id,
                provider_id: m.provider_id,
                variant: None,
            };
        }
        ModelRef {
            id: "big-pickle".to_string(),
            provider_id: "opencode".to_string(),
            variant: None,
        }
    }

    pub fn list_integrations(
        &self,
        credentials: &[CredentialEntry],
    ) -> Vec<IntegrationInfo> {
        self.providers
            .iter()
            .map(|(id, rec)| {
                let mut methods = vec![json!({
                    "type": "key",
                    "label": "API Key"
                })];
                if !rec.env_vars.is_empty() {
                    methods.push(json!({
                        "type": "env",
                        "names": rec.env_vars
                    }));
                }
                let oauth_label = match id.as_str() {
                    "openrouter" => Some("OpenRouter OAuth"),
                    "opencode" => Some("OpenCode Console"),
                    "github-copilot" => Some("GitHub Copilot"),
                    "openai" => Some("ChatGPT / OpenAI"),
                    "gitlab" => Some("GitLab OAuth"),
                    "google"
                        if std::env::var("GOOGLE_OAUTH_CLIENT_ID")
                            .is_ok_and(|v| !v.trim().is_empty()) =>
                    {
                        Some("Google OAuth")
                    }
                    _ => None,
                };
                if let Some(label) = oauth_label {
                    methods.push(json!({
                        "id": "oauth",
                        "type": "oauth",
                        "label": label
                    }));
                }

                let mut connections: Vec<IntegrationConnectionInfo> = credentials
                    .iter()
                    .filter(|c| c.integration_id == *id)
                    .map(|c| {
                        let is_oauth = c.value.get("method").and_then(Value::as_str) == Some("oauth")
                            || c.value.get("type").and_then(Value::as_str) == Some("oauth");
                        let method = if is_oauth { "oauth" } else { "key" };
                        IntegrationConnectionInfo::Credential {
                            id: c.id.clone(),
                            label: c
                                .label
                                .clone()
                                .filter(|l| !l.trim().is_empty())
                                .unwrap_or_else(|| {
                                    if is_oauth {
                                        "OAuth".to_string()
                                    } else {
                                        "API Key".to_string()
                                    }
                                }),
                            method: method.to_string(),
                        }
                    })
                    .collect();

                if connections.is_empty() {
                    if let Some(env_name) = rec
                        .env_vars
                        .iter()
                        .find(|e| std::env::var(e).is_ok_and(|v| !v.trim().is_empty()))
                    {
                        connections.push(IntegrationConnectionInfo::Env {
                            name: env_name.clone(),
                        });
                    }
                }

                IntegrationInfo {
                    id: id.clone(),
                    name: rec.info.name.clone(),
                    metadata: None,
                    methods,
                    connections,
                }
            })
            .collect()
    }

    pub fn model_supports_tools(&self, provider_id: &str, model_id: &str) -> bool {
        let Some(rec) = self.providers.get(provider_id) else {
            return true;
        };
        rec.models
            .iter()
            .find(|m| m.id == model_id)
            .map(|m| m.capabilities.tools)
            .unwrap_or(true)
    }

    pub fn resolve_route(&self, provider_id: &str, model_id: &str) -> Option<ModelRoute> {
        let rec = self.providers.get(provider_id)?;
        if let Some(route) = rec.routes.get(model_id) {
            return Some(route.clone());
        }
        rec.routes.values().next().map(|fallback| {
            let mut cloned = fallback.clone();
            cloned.model_id = model_id.to_string();
            cloned
        })
    }

    pub fn to_provider_config(&self, route: &ModelRoute, api_key: Option<String>) -> ProviderConfig {
        let resolved_key = api_key.or_else(|| route.default_api_key.clone());
        let label = self
            .providers
            .get(&route.provider_id)
            .map(|p| p.info.name.clone())
            .unwrap_or_else(|| route.provider_id.clone());
        ProviderConfig {
            id: route.provider_id.clone(),
            label,
            kind: route.kind,
            base_url: route.base_url.clone(),
            api_key: resolved_key,
            api_key_env: route.env_vars.first().cloned(),
            default_model: route.model_id.clone(),
            enabled: true,
        }
    }

    pub async fn fetch_live_catalog() -> Option<ModelsCatalog> {
        let client = reqwest::Client::builder()
            .http1_only()
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .ok()?;
        let resp = client.get(LIVE_CATALOG_URL).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let text = resp.text().await.ok()?;
        let mut catalog = Self::from_json_str(&text).ok()?;
        if let Some(cache_path) = default_cache_catalog_path() {
            if let Some(parent) = cache_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if std::fs::write(&cache_path, &text).is_ok() {
                catalog.source_path = Some(cache_path);
            }
        }
        Some(catalog)
    }

    pub fn spawn_background_refresh() {
        tokio::spawn(async move {
            let _ = Self::fetch_live_catalog().await;
        });
    }
}

pub async fn probe_local_providers() -> Vec<(String, LoadedProviderRecord)> {
    let Ok(client) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(450))
        .build()
    else {
        return Vec::new();
    };
    let mut found = Vec::new();

    if let Ok(resp) = client.get("http://127.0.0.1:11434/api/tags").send().await {
        if let Ok(body) = resp.json::<Value>().await {
            if let Some(models) = body.get("models").and_then(Value::as_array) {
                let mut model_infos = Vec::new();
                let mut routes = HashMap::new();
                for m in models {
                    if let Some(name) = m.get("name").and_then(Value::as_str) {
                        model_infos.push(local_model_info("ollama", name));
                        routes.insert(
                            name.to_string(),
                            ModelRoute {
                                provider_id: "ollama".to_string(),
                                model_id: name.to_string(),
                                kind: ProviderKind::OpenAiCompatible,
                                base_url: "http://127.0.0.1:11434/v1".to_string(),
                                env_vars: Vec::new(),
                                default_api_key: Some("ollama".to_string()),
                                reasoning_field: Some("reasoning".to_string()),
                                supports_reasoning: false,
                            },
                        );
                    }
                }
                if !model_infos.is_empty() {
                    found.push((
                        "ollama".to_string(),
                        LoadedProviderRecord {
                            info: ProviderInfoV2 {
                                id: "ollama".to_string(),
                                canonical: None,
                                integration_id: None,
                                name: "Ollama (Local)".to_string(),
                                activation: "enabled".to_string(),
                                package: "@opencode/ai/providers/openai-compatible".to_string(),
                                compatibility: None,
                                settings: json!({}),
                                headers: BTreeMap::new(),
                                body: json!({}),
                            },
                            env_vars: Vec::new(),
                            models: model_infos,
                            routes,
                        },
                    ));
                }
            }
        }
    }

    if let Ok(resp) = client.get("http://127.0.0.1:1234/v1/models").send().await {
        if let Ok(body) = resp.json::<Value>().await {
            if let Some(models) = body.get("data").and_then(Value::as_array) {
                let mut model_infos = Vec::new();
                let mut routes = HashMap::new();
                for m in models {
                    if let Some(name) = m.get("id").and_then(Value::as_str) {
                        model_infos.push(local_model_info("lmstudio", name));
                        routes.insert(
                            name.to_string(),
                            ModelRoute {
                                provider_id: "lmstudio".to_string(),
                                model_id: name.to_string(),
                                kind: ProviderKind::OpenAiCompatible,
                                base_url: "http://127.0.0.1:1234/v1".to_string(),
                                env_vars: Vec::new(),
                                default_api_key: Some("lm-studio".to_string()),
                                reasoning_field: None,
                                supports_reasoning: false,
                            },
                        );
                    }
                }
                if !model_infos.is_empty() {
                    found.push((
                        "lmstudio".to_string(),
                        LoadedProviderRecord {
                            info: ProviderInfoV2 {
                                id: "lmstudio".to_string(),
                                canonical: None,
                                integration_id: None,
                                name: "LM Studio (Local)".to_string(),
                                activation: "enabled".to_string(),
                                package: "@opencode/ai/providers/openai-compatible".to_string(),
                                compatibility: None,
                                settings: json!({}),
                                headers: BTreeMap::new(),
                                body: json!({}),
                            },
                            env_vars: Vec::new(),
                            models: model_infos,
                            routes,
                        },
                    ));
                }
            }
        }
    }

    found
}

fn local_model_info(provider_id: &str, name: &str) -> ModelInfoV2 {
    ModelInfoV2 {
        id: name.to_string(),
        model_id: name.to_string(),
        provider_id: provider_id.to_string(),
        canonical: None,
        model_type: Some("chat".to_string()),
        family: None,
        name: name.to_string(),
        compatibility: None,
        package: Some("@opencode/ai/providers/openai-compatible".to_string()),
        settings: json!({}),
        headers: BTreeMap::new(),
        body: json!({}),
        capabilities: ModelCapabilities {
            tools: true,
            input: vec!["text".to_string()],
            output: vec!["text".to_string()],
            temperature: Some(true),
        },
        variants: Vec::new(),
        time: ModelTime {
            released: chrono::Utc::now().timestamp_millis(),
        },
        cost: vec![ModelCostTier::default()],
        status: "active".to_string(),
        enabled: true,
        limit: ModelLimit {
            context: 128_000,
            input: None,
            output: Some(16_384),
        },
    }
}

fn candidate_catalog_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(env_path) = std::env::var("ONETHY_MODELS_CATALOG") {
        paths.push(PathBuf::from(env_path));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            paths.push(dir.join("models-catalog.json"));
        }
    }
    if let Some(cache) = default_cache_catalog_path() {
        paths.push(cache);
    }
    paths.push(PathBuf::from("assets/models-catalog.json"));
    paths.push(PathBuf::from("models-catalog.json"));
    paths
}

fn default_cache_catalog_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("onethycode").join("models-catalog.json"))
}

fn resolve_api_route(
    provider_id: &str,
    api: Option<&Value>,
    recommended_api: Option<&str>,
) -> (ProviderKind, String, String, Option<String>) {
    if let Some(api_obj) = api.and_then(Value::as_object) {
        if recommended_api == Some("responses") {
            if let Some(responses) = api_obj.get("responses") {
                let base = responses
                    .get("base_url")
                    .and_then(Value::as_str)
                    .unwrap_or("https://api.openai.com/v1")
                    .to_string();
                let pkg = responses
                    .pointer("/sdk/opencodeai")
                    .and_then(Value::as_str)
                    .unwrap_or("@opencode/ai/providers/openai")
                    .to_string();
                return (ProviderKind::OpenAiResponses, base, pkg, None);
            }
        }
        if let Some(chat) = api_obj.get("chat-completions") {
            let base = chat
                .get("base_url")
                .and_then(Value::as_str)
                .unwrap_or("https://api.openai.com/v1")
                .to_string();
            let pkg = chat
                .pointer("/sdk/opencodeai")
                .and_then(Value::as_str)
                .unwrap_or("@opencode/ai/providers/openai-compatible")
                .to_string();
            let reasoning = chat
                .pointer("/compatibility/reasoning_field")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            return (ProviderKind::OpenAiCompatible, base, pkg, reasoning);
        }
        if let Some(messages) = api_obj.get("messages") {
            let base = messages
                .get("base_url")
                .and_then(Value::as_str)
                .unwrap_or("https://api.anthropic.com")
                .to_string();
            let pkg = messages
                .pointer("/sdk/opencodeai")
                .and_then(Value::as_str)
                .unwrap_or("@opencode/ai/providers/anthropic")
                .to_string();
            return (ProviderKind::Anthropic, base, pkg, None);
        }
        if let Some(gen) = api_obj.get("generate-content") {
            let base = gen
                .get("base_url")
                .and_then(Value::as_str)
                .unwrap_or("https://generativelanguage.googleapis.com/v1beta")
                .to_string();
            let pkg = gen
                .pointer("/sdk/opencodeai")
                .and_then(Value::as_str)
                .unwrap_or("@opencode/ai/providers/google")
                .to_string();
            return (ProviderKind::Gemini, base, pkg, None);
        }
        if let Some(responses) = api_obj.get("responses") {
            let base = responses
                .get("base_url")
                .and_then(Value::as_str)
                .unwrap_or("https://api.openai.com/v1")
                .to_string();
            let pkg = responses
                .pointer("/sdk/opencodeai")
                .and_then(Value::as_str)
                .unwrap_or("@opencode/ai/providers/openai")
                .to_string();
            return (ProviderKind::OpenAiResponses, base, pkg, None);
        }
    }

    match provider_id {
        "anthropic" => (
            ProviderKind::Anthropic,
            "https://api.anthropic.com".to_string(),
            "@opencode/ai/providers/anthropic".to_string(),
            None,
        ),
        "google" => (
            ProviderKind::Gemini,
            "https://generativelanguage.googleapis.com/v1beta".to_string(),
            "@opencode/ai/providers/google".to_string(),
            None,
        ),
        "openrouter" => (
            ProviderKind::OpenAiCompatible,
            "https://openrouter.ai/api/v1".to_string(),
            "@opencode/ai/providers/openrouter".to_string(),
            Some("reasoning".to_string()),
        ),
        _ => (
            ProviderKind::OpenAiCompatible,
            "https://api.openai.com/v1".to_string(),
            "@opencode/ai/providers/openai-compatible".to_string(),
            None,
        ),
    }
}

fn parse_release_ms(date: Option<&str>) -> i64 {
    let Some(raw) = date else {
        return 1_750_000_000_000;
    };
    if let Ok(naive) = NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d") {
        if let Some(dt) = naive.and_hms_opt(0, 0, 0) {
            return dt.and_utc().timestamp_millis();
        }
    }
    1_750_000_000_000
}

fn parse_cost_tier(cost: Option<&Value>) -> ModelCostTier {
    let Some(text) = cost.and_then(|c| c.get("text")) else {
        return ModelCostTier::default();
    };
    let input = text
        .pointer("/input/price")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let output = text
        .pointer("/output/price")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let read = text
        .pointer("/input/cache/read")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let write = text
        .pointer("/input/cache/write")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    ModelCostTier {
        tier: None,
        input,
        output,
        cache: ModelCostCache { read, write },
    }
}

fn normalize_modalities(values: &[String], default_val: &str) -> Vec<String> {
    let mut out = Vec::new();
    for v in values {
        let mapped = if v.starts_with("image/") || v == "image" {
            "image"
        } else if v.starts_with("audio/") || v == "audio" {
            "audio"
        } else if v.starts_with("video/") || v == "video" {
            "video"
        } else if v == "application/pdf" || v == "pdf" {
            "pdf"
        } else {
            "text"
        };
        if !out.iter().any(|existing: &String| existing == mapped) {
            out.push(mapped.to_string());
        }
    }
    if out.is_empty() {
        out.push(default_val.to_string());
    }
    out
}

pub fn save_catalog_copy(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(from, to)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_catalog_enables_opencode_big_pickle_free() {
        let catalog = ModelsCatalog::builtin_fallback();
        let saved = HashMap::new();
        let providers = catalog.available_providers(&saved, &[]);
        assert!(providers.iter().any(|p| p.id == "opencode"));

        let models = catalog.available_models(Some("chat"), &saved, &[]);
        let bp = models
            .iter()
            .find(|m| m.provider_id == "opencode" && m.id == "big-pickle")
            .expect("big-pickle must be enabled by default");
        assert_eq!(bp.limit.context, 200_000);
        assert_eq!(bp.cost[0].input, 0.0);

        let route = catalog.resolve_route("opencode", "big-pickle").unwrap();
        assert_eq!(route.default_api_key.as_deref(), Some("public"));
        assert_eq!(route.base_url, "https://opencode.ai/inference/openai/v1");
    }

    #[test]
    fn openrouter_fallback_route_and_tool_capability_helper() {
        let catalog = ModelsCatalog::builtin_fallback();
        let mut saved = HashMap::new();
        saved.insert("openrouter".to_string(), "sk-or-test".to_string());

        let providers = catalog.available_providers(&saved, &[]);
        assert!(providers.iter().any(|p| p.id == "openrouter"));

        let models = catalog.available_models(Some("chat"), &saved, &[]);
        assert!(models
            .iter()
            .any(|m| m.provider_id == "openrouter" && m.id == "openrouter/free"));

        let route = catalog.resolve_route("openrouter", "openrouter/free").unwrap();
        assert_eq!(route.base_url, "https://openrouter.ai/api/v1");
        assert_eq!(route.reasoning_field.as_deref(), Some("reasoning"));

        let (kind, base, pkg, reasoning) = resolve_api_route("openrouter", None, None);
        assert_eq!(kind, ProviderKind::OpenAiCompatible);
        assert_eq!(base, "https://openrouter.ai/api/v1");
        assert_eq!(pkg, "@opencode/ai/providers/openrouter");
        assert_eq!(reasoning.as_deref(), Some("reasoning"));

        let no_tools_json = json!({
            "openrouter": {
                "name": "OpenRouter",
                "env": ["OPENROUTER_API_KEY"],
                "models": {
                    "test/no-tools:free": {
                        "id": "test/no-tools:free",
                        "type": "chat",
                        "name": "No Tools Free",
                        "capabilities": { "tools": { "supported": false } },
                        "cost": { "text": { "input": { "price": 0 }, "output": { "price": 0 } } }
                    }
                }
            }
        });
        let parsed = ModelsCatalog::from_json_str(&no_tools_json.to_string()).unwrap();
        assert!(!parsed.model_supports_tools("openrouter", "test/no-tools:free"));
        assert!(parsed.model_supports_tools("openrouter", "unknown/model"));
    }

    #[test]
    fn responses_api_routes_to_openai_responses_kind() {
        let catalog_json = json!({
            "openai": {
                "name": "OpenAI",
                "env": ["OPENAI_API_KEY"],
                "models": {
                    "gpt-5-codex": {
                        "id": "gpt-5-codex",
                        "type": "chat",
                        "name": "GPT-5 Codex",
                        "recommended_api": "responses",
                        "api": {
                            "chat-completions": { "base_url": "https://api.openai.com/v1" },
                            "responses": { "base_url": "https://api.openai.com/v1" }
                        }
                    },
                    "responses-only": {
                        "id": "responses-only",
                        "type": "chat",
                        "name": "Responses Only",
                        "api": {
                            "responses": { "base_url": "https://opencode.ai/inference/openai/v1" }
                        }
                    }
                }
            }
        });
        let parsed = ModelsCatalog::from_json_str(&catalog_json.to_string()).unwrap();
        let r1 = parsed.resolve_route("openai", "gpt-5-codex").unwrap();
        assert_eq!(r1.kind, ProviderKind::OpenAiResponses);
        assert_eq!(r1.base_url, "https://api.openai.com/v1");
        let r2 = parsed.resolve_route("openai", "responses-only").unwrap();
        assert_eq!(r2.kind, ProviderKind::OpenAiResponses);
        assert_eq!(r2.base_url, "https://opencode.ai/inference/openai/v1");
    }

    #[test]
    fn reasoning_capabilities_populate_variants_and_route_flag() {
        let catalog_json = json!({
            "github-copilot": {
                "name": "GitHub Copilot",
                "env": ["GITHUB_TOKEN"],
                "models": {
                    "claude-sonnet-5": {
                        "id": "claude-sonnet-5",
                        "type": "chat",
                        "name": "Claude Sonnet 5",
                        "capabilities": {
                            "tools": { "supported": true },
                            "reasoning": { "supported": true, "effort": ["low", "high"] }
                        },
                        "api": {
                            "chat-completions": { "base_url": "https://api.githubcopilot.com" }
                        }
                    }
                }
            }
        });
        let parsed = ModelsCatalog::from_json_str(&catalog_json.to_string()).unwrap();
        let route = parsed.resolve_route("github-copilot", "claude-sonnet-5").unwrap();
        assert!(route.supports_reasoning);
        let mut keys = HashMap::new();
        keys.insert("github-copilot".to_string(), "ghp_test".to_string());
        let models = parsed.available_models(None, &keys, &[]);
        let m = models.iter().find(|m| m.id == "claude-sonnet-5").unwrap();
        assert_eq!(m.variants.len(), 2);
        assert_eq!(m.variants[0].id, "low");
        assert_eq!(m.variants[1].settings.as_ref().unwrap()["effort"], "high");
    }
}
