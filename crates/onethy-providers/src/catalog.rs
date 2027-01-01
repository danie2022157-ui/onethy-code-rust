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
    /// True for user-defined (custom/personalized) providers saved from the UI.
    pub custom: bool,
}

#[derive(Debug, Clone)]
pub struct ModelsCatalog {
    pub source_path: Option<PathBuf>,
    pub providers: BTreeMap<String, LoadedProviderRecord>,
    pub copilot_synced: bool,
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
                "azure-cognitive-services"
                    | "google-vertex-anthropic"
                    | "nvidia"
                    | "opencode"
                    | "opencode-go"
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
                let default_api_key = None;

                let modalities = raw_model.modalities.unwrap_or_default();
                let caps = raw_model.capabilities.unwrap_or_default();
                let limit = raw_model.limit.unwrap_or_default();
                let inferred_efforts = if model_type == "chat" {
                    infer_reasoning_efforts(&model_id)
                } else {
                    &[]
                };
                let supports_reasoning = caps
                    .reasoning
                    .as_ref()
                    .and_then(|r| r.supported)
                    .unwrap_or(false)
                    || !inferred_efforts.is_empty();
                let variants: Vec<ModelVariant> = if supports_reasoning {
                    let raw_efforts = caps
                        .reasoning
                        .as_ref()
                        .map(|r| r.effort.clone())
                        .unwrap_or_default();
                    let efforts: Vec<String> = if !raw_efforts.is_empty() {
                        raw_efforts
                    } else if !inferred_efforts.is_empty() {
                        inferred_efforts.iter().map(|s| (*s).to_string()).collect()
                    } else {
                        vec!["low".to_string(), "medium".to_string(), "high".to_string()]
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
            models.sort_by(compare_models_organized);

            let info = ProviderInfoV2 {
                id: provider_id.clone(),
                canonical: None,
                integration_id: Some(provider_id.clone()),
                name: provider_name,
                activation: "auto".to_string(),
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
                    custom: false,
                },
            );
        }

        Self {
            source_path: None,
            providers,
            copilot_synced: false,
        }
    }

    pub fn builtin_fallback() -> Self {
        let fallback = json!({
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
                        "capabilities": { "tools": { "supported": true }, "reasoning": { "supported": true, "effort": ["low", "medium", "high", "max"] }, "temperature": true },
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
                        "capabilities": { "tools": { "supported": true }, "reasoning": { "supported": true, "effort": ["low", "medium", "high"] }, "temperature": true },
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
            copilot_synced: false,
        })
    }

    /// Replace all custom (user-defined) providers with the ones stored in config.
    /// Builtin/catalog providers and locally discovered ones are preserved.
    pub fn set_custom_providers(&mut self, providers: &serde_json::Map<String, Value>) {
        self.providers.retain(|_, rec| !rec.custom);
        for (id, value) in providers {
            if value.is_null() {
                continue;
            }
            if let Some(record) = custom_provider_record(id, value) {
                self.providers.insert(id.clone(), record);
            }
        }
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
        // Custom providers configured by the user are always available, even
        // when they do not require an API key (e.g. local OpenAI-compatible servers).
        if self
            .providers
            .get(provider_id)
            .is_some_and(|rec| rec.custom)
        {
            return true;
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
            let openai_codex_only = provider_id.eq_ignore_ascii_case("openai")
                && self
                    .has_explicit_key(provider_id, saved_keys)
                    .as_deref()
                    .is_some_and(crate::is_jwt_token);
            for model in &rec.models {
                if !model.enabled {
                    continue;
                }
                if let Some(filter_type) = model_type {
                    if model.model_type.as_deref() != Some(filter_type) {
                        continue;
                    }
                }
                if openai_codex_only {
                    let allowed = if model.model_type.as_deref() == Some("image") {
                        crate::is_codex_compatible_image_model(&model.id)
                    } else {
                        crate::is_codex_compatible_model(&model.id)
                    };
                    if !allowed {
                        continue;
                    }
                }
                out.push(model.clone());
            }
        }
        out.sort_by(compare_models_organized);
        out
    }

    pub fn apply_copilot_models(
        &mut self,
        mut models: Vec<ModelInfoV2>,
        mut routes: HashMap<String, ModelRoute>,
    ) {
        if let Some(rec) = self.providers.get_mut("github-copilot") {
            let prev_by_id: HashMap<String, ModelInfoV2> = rec
                .models
                .iter()
                .map(|m| (m.id.to_ascii_lowercase(), m.clone()))
                .collect();
            let prev_by_norm: HashMap<String, ModelInfoV2> = rec
                .models
                .iter()
                .map(|m| (m.id.to_ascii_lowercase().replace('-', "."), m.clone()))
                .collect();

            for model in &mut models {
                if model.variants.is_empty() {
                    let key = model.id.to_ascii_lowercase();
                    let norm = key.replace('-', ".");
                    let inherited = prev_by_id
                        .get(&key)
                        .or_else(|| prev_by_norm.get(&norm))
                        .filter(|prev| !prev.variants.is_empty())
                        .map(|prev| prev.variants.clone());
                    if let Some(vars) = inherited {
                        model.variants = vars;
                    } else {
                        model.variants = variants_from_efforts(infer_reasoning_efforts(&model.id));
                    }
                }
                if !model.variants.is_empty() {
                    if let Some(route) = routes.get_mut(&model.id) {
                        route.supports_reasoning = true;
                    }
                }
            }
            rec.models = models;
            rec.routes = routes;
            self.copilot_synced = true;
        }
    }

    pub fn default_model_v2(
        &self,
        saved_keys: &HashMap<String, String>,
        local_active: &[String],
    ) -> Option<ModelInfoV2> {
        self.available_models(Some("chat"), saved_keys, local_active)
            .into_iter()
            .next()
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
            id: String::new(),
            provider_id: String::new(),
            variant: None,
        }
    }

    pub fn list_integrations(
        &self,
        credentials: &[CredentialEntry],
    ) -> Vec<IntegrationInfo> {
        let mut out: Vec<IntegrationInfo> = self
            .providers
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
            .collect();

        // Saved credentials whose integration_id is not a builtin/custom provider
        // (e.g. legacy or personal integrations) must still be visible and manageable.
        let mut orphans: BTreeMap<String, Vec<&CredentialEntry>> = BTreeMap::new();
        for cred in credentials {
            if self.providers.contains_key(&cred.integration_id) {
                continue;
            }
            orphans
                .entry(cred.integration_id.clone())
                .or_default()
                .push(cred);
        }
        for (integration_id, creds) in orphans {
            let name = creds
                .iter()
                .find_map(|c| {
                    c.label
                        .clone()
                        .filter(|l| !l.trim().is_empty())
                })
                .unwrap_or_else(|| integration_id.clone());
            let connections = creds
                .iter()
                .map(|c| {
                    let is_oauth = c.value.get("method").and_then(Value::as_str) == Some("oauth")
                        || c.value.get("type").and_then(Value::as_str) == Some("oauth");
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
                        method: if is_oauth { "oauth" } else { "key" }.to_string(),
                    }
                })
                .collect();
            out.push(IntegrationInfo {
                id: integration_id,
                name,
                metadata: None,
                methods: vec![json!({
                    "type": "key",
                    "label": "API Key"
                })],
                connections,
            });
        }
        out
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
        if let Some(fallback) = rec.routes.values().next() {
            let mut cloned = fallback.clone();
            cloned.model_id = model_id.to_string();
            return Some(cloned);
        }
        if rec.custom {
            let raw_base = rec
                .info
                .settings
                .get("baseURL")
                .or_else(|| rec.info.settings.get("base_url"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let base_url = normalize_provider_base_url(raw_base);
            if !base_url.is_empty() {
                let kind = custom_package_kind(&rec.info.package);
                let default_api_key = rec
                    .info
                    .settings
                    .get("apiKey")
                    .or_else(|| rec.info.settings.get("api_key"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                return Some(ModelRoute {
                    provider_id: provider_id.to_string(),
                    model_id: model_id.to_string(),
                    kind,
                    base_url,
                    env_vars: Vec::new(),
                    default_api_key,
                    reasoning_field: None,
                    supports_reasoning: false,
                });
            }
        }
        None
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
                            custom: false,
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
                            custom: false,
                        },
                    ));
                }
            }
        }
    }

    found
}

fn variants_from_efforts(efforts: &[&str]) -> Vec<ModelVariant> {
    efforts
        .iter()
        .map(|eff| ModelVariant {
            settings: Some(json!({ "effort": eff })),
            id: (*eff).to_string(),
            headers: None,
            body: None,
        })
        .collect()
}

/// Infers standard reasoning effort levels for reasoning-capable model families
/// when upstream `/models` endpoints (e.g. GitHub Copilot, custom OpenAI-compatible
/// providers, local servers) omit explicit `reasoning_effort` arrays.
fn infer_reasoning_efforts(model_id: &str) -> &'static [&'static str] {
    let id = model_id.trim().to_ascii_lowercase();
    if id.is_empty()
        || id.contains("image")
        || id.contains("embed")
        || id.contains("whisper")
        || id.contains("tts")
        || id.contains("audio")
        || id.contains("realtime")
        || id.contains("decision")
    {
        return &[];
    }
    if id.starts_with("gpt-5")
        || id.starts_with("gpt-6")
        || id.contains("/gpt-5")
        || id.contains("/gpt-6")
        || id.contains("codex")
    {
        return &["low", "medium", "high", "xhigh"];
    }
    if id.contains("claude-opus-4")
        || id.contains("claude-sonnet-4")
        || id.contains("claude-opus-5")
        || id.contains("claude-sonnet-5")
        || id.contains("claude-haiku-4.5")
        || id.contains("claude-haiku-4-5")
        || id.contains("claude-haiku-5")
        || id.contains("claude-fable")
        || id.contains("claude-3-7")
        || id.contains("claude-3.7")
    {
        return &["low", "medium", "high", "max"];
    }
    if id.starts_with("o1")
        || id.starts_with("o3")
        || id.starts_with("o4")
        || id.contains("/o1")
        || id.contains("/o3")
        || id.contains("/o4")
        || id.contains("gemini-2.5")
        || id.contains("gemini-3")
        || id.contains("deepseek-r1")
        || id.contains("deepseek-v3")
        || id.contains("deepseek-v4")
        || id.contains("deepseek-reasoner")
        || id.contains("qwen3")
        || id.contains("qwq")
        || id.contains("grok-3")
        || id.contains("grok-4")
        || id.contains("kimi")
        || id.contains("glm-4.5")
        || id.contains("glm-4.6")
        || id.contains("glm-5")
        || id.contains("minimax")
        || id.contains("nemotron")
        || id.contains("big-pickle")
        || id.contains("thinking")
        || id.contains("reason")
    {
        return &["low", "medium", "high"];
    }
    &[]
}

fn local_model_info(provider_id: &str, name: &str) -> ModelInfoV2 {
    let variants = variants_from_efforts(infer_reasoning_efforts(name));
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
        variants,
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

/// Matches legacy `normalizeProviderBaseURL` in `packages/client/src/custom-provider.ts`.
pub fn normalize_provider_base_url(base_url: &str) -> String {
    let mut normalized = base_url
        .replace(['\r', '\n', '\t'], "")
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim()
        .trim_end_matches('/')
        .to_string();
    if normalized.is_empty() {
        return String::new();
    }
    let lower = normalized.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        let is_local = lower.starts_with("localhost")
            || lower.starts_with("127.0.0.1")
            || lower.starts_with("0.0.0.0")
            || lower.starts_with("[::1]");
        normalized = if is_local {
            format!("http://{normalized}")
        } else {
            format!("https://{normalized}")
        };
    }
    let lower_full = normalized.to_ascii_lowercase();
    for suffix in [
        "/chat/completions",
        "/completions",
        "/responses",
        "/messages",
        "/models",
    ] {
        if lower_full.ends_with(suffix) {
            normalized.truncate(normalized.len() - suffix.len());
            break;
        }
    }
    normalized.trim_end_matches('/').to_string()
}

fn custom_package_kind(package: &str) -> ProviderKind {
    let pkg_lower = package.to_ascii_lowercase();
    if pkg_lower.contains("anthropic") {
        ProviderKind::Anthropic
    } else if pkg_lower.contains("google") || pkg_lower.contains("gemini") {
        ProviderKind::Gemini
    } else if pkg_lower.contains("responses") {
        ProviderKind::OpenAiResponses
    } else {
        ProviderKind::OpenAiCompatible
    }
}

/// Parses GitHub Copilot `/models` JSON following legacy `packages/core/src/github-copilot/models.ts`.
pub fn parse_copilot_models_json(
    raw: &str,
    base_url: &str,
) -> Result<(Vec<ModelInfoV2>, HashMap<String, ModelRoute>), serde_json::Error> {
    let root: Value = serde_json::from_str(raw)?;
    let items = root
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let base = base_url.trim_end_matches('/');
    let any_picker_enabled = items.iter().any(|it| {
        it.pointer("/policy/state").and_then(Value::as_str) != Some("disabled")
            && it.get("model_picker_enabled").and_then(Value::as_bool) == Some(true)
    });
    let any_policy_enabled = items.iter().any(|it| {
        it.pointer("/policy/state").and_then(Value::as_str) == Some("enabled")
    });
    let mut models = Vec::new();
    let mut routes = HashMap::new();

    for item in items {
        if item.pointer("/policy/state").and_then(Value::as_str) == Some("disabled") {
            continue;
        }
        let Some(id) = item.get("id").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        let Some(max_output) = item
            .pointer("/capabilities/limits/max_output_tokens")
            .and_then(Value::as_u64)
        else {
            continue;
        };
        let Some(max_prompt) = item
            .pointer("/capabilities/limits/max_prompt_tokens")
            .and_then(Value::as_u64)
        else {
            continue;
        };
        let Some(tool_calls) = item
            .pointer("/capabilities/supports/tool_calls")
            .and_then(Value::as_bool)
        else {
            continue;
        };
        let endpoints: Vec<&str> = item
            .get("supported_endpoints")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let use_messages = endpoints.contains(&"/v1/messages");
        let use_responses = !use_messages && endpoints.contains(&"/responses");
        let (kind, route_base, pkg) = if use_messages {
            (
                ProviderKind::Anthropic,
                format!("{base}/v1"),
                "@opencode/ai/providers/anthropic".to_string(),
            )
        } else if use_responses {
            (
                ProviderKind::OpenAiResponses,
                base.to_string(),
                "@ai-sdk/github-copilot".to_string(),
            )
        } else {
            (
                ProviderKind::OpenAiCompatible,
                base.to_string(),
                "@ai-sdk/github-copilot".to_string(),
            )
        };

        let vision = item
            .pointer("/capabilities/supports/vision")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || item
                .pointer("/capabilities/limits/vision/supported_media_types")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .any(|m| m.starts_with("image/"))
                });
        let mut input_modalities = vec!["text".to_string()];
        if vision {
            input_modalities.push("image".to_string());
        }

        let efforts: Vec<String> = item
            .pointer("/capabilities/supports/reasoning_effort")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let max_thinking_budget = item
            .pointer("/capabilities/supports/max_thinking_budget")
            .and_then(Value::as_u64);
        let adaptive_thinking = item
            .pointer("/capabilities/supports/adaptive_thinking")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || item
                .pointer("/capabilities/supports/thinking")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            || item
                .pointer("/capabilities/supports/reasoning")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let variants: Vec<ModelVariant> = if !efforts.is_empty() {
            efforts
                .into_iter()
                .map(|eff| ModelVariant {
                    settings: Some(json!({ "effort": eff })),
                    id: eff,
                    headers: None,
                    body: None,
                })
                .collect()
        } else if max_thinking_budget.is_some() || adaptive_thinking {
            variants_from_efforts(&["low", "medium", "high", "max"])
        } else {
            variants_from_efforts(infer_reasoning_efforts(id))
        };
        let supports_reasoning = !variants.is_empty();

        let name = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_string();
        let family = item
            .pointer("/capabilities/family")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        // GitHub Copilot returns `model_picker_enabled: false` for every model on some
        // individual/free accounts (API 2026-08-01). Models without an explicit `policy`
        // object are unrestricted base models; only `disabled` / `unconfigured` policies
        // block usage (already filtered above, but respected here as well).
        let policy_state = item.pointer("/policy/state").and_then(Value::as_str);
        let policy_allows = !matches!(policy_state, Some("disabled" | "unconfigured"));
        let enabled = if any_picker_enabled {
            item.get("model_picker_enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true)
                && policy_allows
        } else if any_policy_enabled {
            policy_allows
                && !id.contains("search")
                && !id.contains("embedding")
                && !id.starts_with("copilot-")
        } else {
            policy_allows
        };
        let context = item
            .pointer("/capabilities/limits/max_context_window_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(max_prompt);
        let released = item
            .get("version")
            .and_then(Value::as_str)
            .and_then(|v| v.strip_prefix(&format!("{id}-")).or(Some(v)))
            .map(|d| parse_release_ms(Some(d)))
            .unwrap_or(0);

        models.push(ModelInfoV2 {
            id: id.to_string(),
            model_id: id.to_string(),
            provider_id: "github-copilot".to_string(),
            canonical: None,
            model_type: Some("chat".to_string()),
            family,
            name,
            compatibility: None,
            package: Some(pkg),
            settings: json!({}),
            headers: BTreeMap::new(),
            body: json!({}),
            capabilities: ModelCapabilities {
                tools: tool_calls,
                input: input_modalities,
                output: vec!["text".to_string()],
                temperature: Some(true),
            },
            variants,
            time: ModelTime { released },
            cost: vec![ModelCostTier::default()],
            status: "active".to_string(),
            enabled,
            limit: ModelLimit {
                context,
                input: Some(max_prompt),
                output: Some(max_output),
            },
        });
        routes.insert(
            id.to_string(),
            ModelRoute {
                provider_id: "github-copilot".to_string(),
                model_id: id.to_string(),
                kind,
                base_url: route_base,
                env_vars: vec!["GITHUB_TOKEN".to_string()],
                default_api_key: None,
                reasoning_field: None,
                supports_reasoning,
            },
        );
    }

    models.sort_by(compare_models_organized);
    Ok((models, routes))
}

pub async fn fetch_copilot_models(
    base_url: &str,
    token: &str,
) -> Option<(Vec<ModelInfoV2>, HashMap<String, ModelRoute>)> {
    let client = reqwest::Client::builder()
        .http1_only()
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .ok()?;
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let resp = client
        .get(&url)
        .bearer_auth(token.trim())
        .header("X-GitHub-Api-Version", "2026-08-01")
        .header("User-Agent", "opencode/latest/1.4.0/desktop")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let text = resp.text().await.ok()?;
    let (models, routes) = parse_copilot_models_json(&text, base_url).ok()?;
    if models.is_empty() {
        return None;
    }
    Some((models, routes))
}

fn custom_provider_record(id: &str, value: &Value) -> Option<LoadedProviderRecord> {
    let obj = value.as_object()?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(id)
        .to_string();
    let package = obj
        .get("package")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("@opencode/ai/providers/openai-compatible")
        .to_string();
    let mut settings = obj
        .get("settings")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let raw_base_url = settings
        .get("baseURL")
        .or_else(|| settings.get("base_url"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let base_url = normalize_provider_base_url(raw_base_url);
    if !base_url.is_empty() {
        if let Some(s_obj) = settings.as_object_mut() {
            s_obj.insert("baseURL".to_string(), json!(base_url));
        }
    }
    let default_api_key = settings
        .get("apiKey")
        .or_else(|| settings.get("api_key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let kind = custom_package_kind(&package);

    let raw_models = obj
        .get("models")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut models = Vec::new();
    let mut routes = HashMap::new();
    let released = chrono::Utc::now().timestamp_millis();
    for (model_id, raw_model) in raw_models {
        let model_name = raw_model
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&model_id)
            .to_string();
        let raw_type = raw_model
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("chat")
            .trim()
            .to_ascii_lowercase();
        let model_type = match raw_type.as_str() {
            "image" | "images" => "image",
            "decision" => "decision",
            "chat" | "text" | "language" | "llm" | "completion" | "completions" => "chat",
            _ => "chat",
        }
        .to_string();
        let is_image = model_type == "image";
        let explicit_efforts: Vec<String> = raw_model
            .pointer("/capabilities/reasoning/effort")
            .or_else(|| raw_model.get("variants"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| {
                        v.as_str()
                            .or_else(|| v.get("id").and_then(Value::as_str))
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let explicit_reasoning = raw_model
            .pointer("/capabilities/reasoning/supported")
            .or_else(|| raw_model.get("reasoning"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let variants: Vec<ModelVariant> = if is_image {
            Vec::new()
        } else if !explicit_efforts.is_empty() {
            explicit_efforts
                .into_iter()
                .map(|eff| ModelVariant {
                    settings: Some(json!({ "effort": eff })),
                    id: eff,
                    headers: None,
                    body: None,
                })
                .collect()
        } else {
            let inferred = infer_reasoning_efforts(&model_id);
            if !inferred.is_empty() {
                variants_from_efforts(inferred)
            } else if explicit_reasoning {
                variants_from_efforts(&["low", "medium", "high"])
            } else {
                Vec::new()
            }
        };
        let supports_reasoning = !variants.is_empty();
        models.push(ModelInfoV2 {
            id: model_id.clone(),
            model_id: model_id.clone(),
            provider_id: id.to_string(),
            canonical: None,
            model_type: Some(model_type),
            family: None,
            name: model_name,
            compatibility: None,
            package: Some(package.clone()),
            settings: json!({}),
            headers: BTreeMap::new(),
            body: json!({}),
            capabilities: ModelCapabilities {
                tools: !is_image,
                input: vec!["text".to_string()],
                output: if is_image {
                    vec!["image".to_string()]
                } else {
                    vec!["text".to_string()]
                },
                temperature: Some(true),
            },
            variants,
            time: ModelTime { released },
            cost: vec![ModelCostTier::default()],
            status: "active".to_string(),
            enabled: true,
            limit: ModelLimit {
                context: 128_000,
                input: None,
                output: Some(16_384),
            },
        });
        if !base_url.is_empty() {
            routes.insert(
                model_id.clone(),
                ModelRoute {
                    provider_id: id.to_string(),
                    model_id,
                    kind,
                    base_url: base_url.clone(),
                    env_vars: Vec::new(),
                    default_api_key: default_api_key.clone(),
                    reasoning_field: None,
                    supports_reasoning,
                },
            );
        }
    }

    Some(LoadedProviderRecord {
        info: ProviderInfoV2 {
            id: id.to_string(),
            canonical: None,
            integration_id: Some(id.to_string()),
            name,
            activation: "enabled".to_string(),
            package,
            compatibility: None,
            settings,
            headers: BTreeMap::new(),
            body: obj.get("body").cloned().unwrap_or_else(|| json!({})),
        },
        env_vars: Vec::new(),
        models,
        routes,
        custom: true,
    })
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

fn is_dated_snapshot_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() < 11 {
        return false;
    }
    let tail = &bytes[bytes.len() - 11..];
    tail[0] == b'-'
        && tail[1..5].iter().all(u8::is_ascii_digit)
        && tail[5] == b'-'
        && tail[6..8].iter().all(u8::is_ascii_digit)
        && tail[8] == b'-'
        && tail[9..11].iter().all(u8::is_ascii_digit)
}

fn model_generation_score(id: &str) -> i32 {
    let l = id.to_ascii_lowercase();
    if l.starts_with("gpt-6.3") {
        960
    } else if l.starts_with("gpt-6.2") {
        950
    } else if l.starts_with("gpt-6.1") {
        940
    } else if l.starts_with("gpt-6") {
        930
    } else if l.starts_with("gpt-5.6") {
        910
    } else if l.starts_with("gpt-5.5") {
        900
    } else if l.starts_with("gpt-5") {
        885
    } else if l.contains("claude-opus-4.6") || l.contains("claude-4.6-opus") {
        955
    } else if l.contains("claude-sonnet-4.6") || l.contains("claude-4.6-sonnet") {
        945
    } else if l.contains("claude-opus-4.5") || l.contains("claude-4.5-opus") {
        935
    } else if l.contains("claude-sonnet-4.5") || l.contains("claude-4.5-sonnet") {
        925
    } else if l.contains("claude-opus-4") || l.contains("claude-sonnet-4") {
        905
    } else if l.contains("claude-haiku-4.5") || l.contains("claude-4.5-haiku") {
        875
    } else if l.starts_with("gemini-3") {
        945
    } else if l.starts_with("gemini-2.5-pro") {
        920
    } else if l.starts_with("gemini-2.5-flash") {
        880
    } else if l.starts_with("o3") || l.starts_with("o4") {
        895
    } else if l.contains("deepseek-r1") || l.contains("deepseek-v3") || l.contains("qwen3") {
        865
    } else if l.starts_with("gpt-4.1") || l.starts_with("gpt-4o") {
        820
    } else {
        750
    }
}

fn compare_models_organized(a: &ModelInfoV2, b: &ModelInfoV2) -> std::cmp::Ordering {
    let a_snap = is_dated_snapshot_id(&a.id);
    let b_snap = is_dated_snapshot_id(&b.id);
    a_snap
        .cmp(&b_snap)
        .then_with(|| model_generation_score(&b.id).cmp(&model_generation_score(&a.id)))
        .then_with(|| b.variants.is_empty().cmp(&a.variants.is_empty()).reverse())
        .then_with(|| b.limit.context.cmp(&a.limit.context))
        .then_with(|| b.time.released.cmp(&a.time.released))
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.id.cmp(&b.id))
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
    fn fallback_catalog_excludes_opencode_and_big_pickle() {
        let catalog = ModelsCatalog::builtin_fallback();
        let saved = HashMap::new();
        let providers = catalog.available_providers(&saved, &[]);
        assert!(!providers.iter().any(|p| p.id == "opencode"));

        let models = catalog.available_models(Some("chat"), &saved, &[]);
        assert!(!models.iter().any(|m| m.provider_id == "opencode"));
        assert!(!models.iter().any(|m| m.id == "big-pickle"));
        assert!(catalog.resolve_route("opencode", "big-pickle").is_none());
    }

    #[test]
    fn custom_providers_are_registered_with_routes_and_connections() {
        let mut catalog = ModelsCatalog::builtin_fallback();
        let mut custom = serde_json::Map::new();
        custom.insert(
            "meu-provedor".to_string(),
            json!({
                "name": "Meu Provedor",
                "package": "@opencode/ai/providers/openai-compatible",
                "settings": { "baseURL": "https://api.example.com/v1" },
                "models": {
                    "modelo-1": { "name": "Modelo 1", "type": "chat" },
                    "llama-3.3-custom": { "name": "Llama custom", "type": "text" },
                    "vision-custom": { "name": "Vision custom", "type": "images" }
                }
            }),
        );
        catalog.set_custom_providers(&custom);

        let saved = HashMap::new();
        let providers = catalog.available_providers(&saved, &[]);
        assert!(providers.iter().any(|p| p.id == "meu-provedor"));

        let models = catalog.available_models(Some("chat"), &saved, &[]);
        assert!(models
            .iter()
            .any(|m| m.provider_id == "meu-provedor" && m.id == "modelo-1"));
        assert!(models
            .iter()
            .any(|m| m.provider_id == "meu-provedor" && m.id == "llama-3.3-custom"));
        assert!(!models
            .iter()
            .any(|m| m.provider_id == "meu-provedor" && m.id == "vision-custom"));
        assert_eq!(
            catalog
                .available_models(Some("image"), &saved, &[])
                .iter()
                .find(|m| m.provider_id == "meu-provedor" && m.id == "vision-custom")
                .and_then(|m| m.model_type.as_deref()),
            Some("image")
        );

        let route = catalog.resolve_route("meu-provedor", "modelo-1").unwrap();
        assert_eq!(route.base_url, "https://api.example.com/v1");
        assert_eq!(route.kind, ProviderKind::OpenAiCompatible);

        let entries = catalog.list_integrations(&[]);
        assert!(entries.iter().any(|i| i.id == "meu-provedor"));

        catalog.set_custom_providers(&serde_json::Map::new());
        assert!(!catalog
            .available_providers(&saved, &[])
            .iter()
            .any(|p| p.id == "meu-provedor"));
    }

    #[test]
    fn custom_provider_normalizes_url_inline_key_and_empty_models_route() {
        assert_eq!(
            normalize_provider_base_url("  https://api.example.com/v1/chat/completions/  "),
            "https://api.example.com/v1"
        );
        assert_eq!(
            normalize_provider_base_url("localhost:11434/v1/models"),
            "http://localhost:11434/v1"
        );
        assert_eq!(
            normalize_provider_base_url("proxy.internal/openai/"),
            "https://proxy.internal/openai"
        );

        let mut catalog = ModelsCatalog::builtin_fallback();
        let mut custom = serde_json::Map::new();
        custom.insert(
            "meu-proxy".to_string(),
            json!({
                "name": "Meu Proxy",
                "package": "@opencode/ai/providers/openai-compatible",
                "settings": {
                    "baseURL": "https://proxy.example.com/v1/chat/completions",
                    "apiKey": "sk-inline-test"
                }
            }),
        );
        catalog.set_custom_providers(&custom);

        let route = catalog.resolve_route("meu-proxy", "custom-model").unwrap();
        assert_eq!(route.base_url, "https://proxy.example.com/v1");
        assert_eq!(route.default_api_key.as_deref(), Some("sk-inline-test"));
        assert_eq!(route.kind, ProviderKind::OpenAiCompatible);
    }

    #[test]
    fn openai_codex_jwt_filters_models_while_api_key_keeps_all() {
        let catalog_json = json!({
            "openai": {
                "name": "OpenAI",
                "env": ["OPENAI_API_KEY"],
                "models": {
                    "gpt-6-luna": { "id": "gpt-6-luna", "type": "chat", "name": "GPT-6 Luna" },
                    "gpt-5.6-sol": { "id": "gpt-5.6-sol", "type": "chat", "name": "GPT-5.6 Sol" },
                    "gpt-5.6": { "id": "gpt-5.6", "type": "chat", "name": "GPT-5.6" },
                    "gpt-5.4-mini": { "id": "gpt-5.4-mini", "type": "chat", "name": "GPT-5.4 Mini" },
                    "gpt-5.5-pro": { "id": "gpt-5.5-pro", "type": "chat", "name": "GPT-5.5 Pro" },
                    "chat-latest": { "id": "chat-latest", "type": "chat", "name": "Chat Latest" },
                    "omni-moderation-latest": { "id": "omni-moderation-latest", "type": "chat", "name": "Omni Mod" }
                }
            }
        });
        let catalog = ModelsCatalog::from_json_str(&catalog_json.to_string()).unwrap();

        let mut jwt_keys = HashMap::new();
        jwt_keys.insert("openai".to_string(), "eyJhbGciOiJSUzI1NiJ9.e30.sig".to_string());
        let jwt_ids: Vec<String> = catalog
            .available_models(Some("chat"), &jwt_keys, &[])
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert!(jwt_ids.contains(&"gpt-6-luna".to_string()));
        assert!(jwt_ids.contains(&"gpt-5.6-sol".to_string()));
        assert!(!jwt_ids.contains(&"gpt-5.6".to_string()));
        assert!(!jwt_ids.contains(&"gpt-5.4-mini".to_string()));
        assert!(!jwt_ids.contains(&"gpt-5.5-pro".to_string()));
        assert!(!jwt_ids.contains(&"chat-latest".to_string()));
        assert!(!jwt_ids.contains(&"omni-moderation-latest".to_string()));

        let mut api_keys = HashMap::new();
        api_keys.insert("openai".to_string(), "sk-proj-test".to_string());
        let api_ids: Vec<String> = catalog
            .available_models(Some("chat"), &api_keys, &[])
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert!(api_ids.contains(&"gpt-5.4-mini".to_string()));
        assert!(api_ids.contains(&"omni-moderation-latest".to_string()));
    }

    #[test]
    fn parses_copilot_models_endpoint_routing_and_usable_filter() {
        let raw = json!({
            "data": [
                {
                    "id": "claude-sonnet-4.5",
                    "name": "Claude Sonnet 4.5",
                    "version": "claude-sonnet-4.5-2026-01-01",
                    "model_picker_enabled": true,
                    "supported_endpoints": ["/v1/messages", "/chat/completions"],
                    "capabilities": {
                        "family": "claude",
                        "limits": { "max_output_tokens": 16000, "max_prompt_tokens": 128000 },
                        "supports": { "tool_calls": true, "vision": true, "max_thinking_budget": 16000 }
                    }
                },
                {
                    "id": "gpt-5.2-codex",
                    "name": "GPT-5.2 Codex",
                    "version": "gpt-5.2-codex-2026-02-01",
                    "model_picker_enabled": true,
                    "supported_endpoints": ["/responses"],
                    "capabilities": {
                        "family": "gpt",
                        "limits": { "max_output_tokens": 32000, "max_prompt_tokens": 200000 },
                        "supports": { "tool_calls": true, "reasoning_effort": ["low", "medium", "high"] }
                    }
                },
                {
                    "id": "disabled-model",
                    "name": "Disabled",
                    "version": "1",
                    "model_picker_enabled": true,
                    "policy": { "state": "disabled" },
                    "capabilities": {
                        "family": "other",
                        "limits": { "max_output_tokens": 1000, "max_prompt_tokens": 8000 },
                        "supports": { "tool_calls": true }
                    }
                }
            ]
        });
        let (models, routes) =
            parse_copilot_models_json(&raw.to_string(), "https://api.githubcopilot.com").unwrap();
        assert_eq!(models.len(), 2);
        assert!(!models.iter().any(|m| m.id == "disabled-model"));
        assert_eq!(routes["claude-sonnet-4.5"].kind, ProviderKind::Anthropic);
        assert_eq!(
            routes["claude-sonnet-4.5"].base_url,
            "https://api.githubcopilot.com/v1"
        );
        assert_eq!(routes["gpt-5.2-codex"].kind, ProviderKind::OpenAiResponses);
        assert!(routes["gpt-5.2-codex"].supports_reasoning);

        // When GitHub Copilot reports `model_picker_enabled: false` for all models,
        // fall back to `policy.state == "enabled"` so active models still appear in chat.
        let all_false_raw = json!({
            "data": [
                {
                    "id": "gpt-6-luna",
                    "name": "GPT-6 Luna",
                    "version": "gpt-6-luna-2026-06-01",
                    "model_picker_enabled": false,
                    "policy": { "state": "enabled" },
                    "supported_endpoints": ["/responses"],
                    "capabilities": {
                        "family": "gpt",
                        "limits": { "max_output_tokens": 128000, "max_prompt_tokens": 872000 },
                        "supports": { "tool_calls": true }
                    }
                },
                {
                    "id": "copilot-search-a",
                    "name": "Search A",
                    "version": "1",
                    "model_picker_enabled": false,
                    "supported_endpoints": ["/chat/completions"],
                    "capabilities": {
                        "family": "search",
                        "limits": { "max_output_tokens": 16000, "max_prompt_tokens": 244000 },
                        "supports": { "tool_calls": true }
                    }
                }
            ]
        });
        let (fallback_models, _) =
            parse_copilot_models_json(&all_false_raw.to_string(), "https://api.githubcopilot.com")
                .unwrap();
        let mut cp_cat = ModelsCatalog::from_json_str(&json!({
            "github-copilot": { "name": "GitHub Copilot", "env": ["GITHUB_TOKEN"], "models": {} }
        }).to_string()).unwrap();
        cp_cat.providers.insert(
            "github-copilot".to_string(),
            LoadedProviderRecord {
                info: ProviderInfoV2 {
                    id: "github-copilot".to_string(),
                    canonical: None,
                    integration_id: Some("github-copilot".to_string()),
                    name: "GitHub Copilot".to_string(),
                    activation: "enabled".to_string(),
                    package: "@ai-sdk/github-copilot".to_string(),
                    compatibility: None,
                    settings: json!({}),
                    headers: BTreeMap::new(),
                    body: json!({}),
                },
                env_vars: vec!["GITHUB_TOKEN".to_string()],
                models: fallback_models,
                routes: HashMap::new(),
                custom: false,
            },
        );
        let mut cp_keys = HashMap::new();
        cp_keys.insert("github-copilot".to_string(), "ghu_test".to_string());
        let visible: Vec<String> = cp_cat
            .available_models(Some("chat"), &cp_keys, &[])
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(visible, vec!["gpt-6-luna".to_string()]);
    }

    #[test]
    fn nvidia_is_excluded_from_catalog() {
        let catalog_json = json!({
            "nvidia": {
                "name": "Nvidia",
                "models": {
                    "llama": { "id": "llama", "type": "chat", "name": "Llama" }
                }
            }
        });
        let parsed = ModelsCatalog::from_json_str(&catalog_json.to_string()).unwrap();
        assert!(!parsed.providers.contains_key("nvidia"));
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

    #[test]
    fn copilot_live_sync_preserves_catalog_variants_and_infers_efforts() {
        let catalog_json = json!({
            "github-copilot": {
                "name": "GitHub Copilot",
                "env": ["GITHUB_TOKEN"],
                "models": {
                    "claude-sonnet-4.5": {
                        "id": "claude-sonnet-4.5",
                        "type": "chat",
                        "name": "Claude Sonnet 4.5",
                        "capabilities": {
                            "tools": { "supported": true },
                            "reasoning": { "supported": true, "effort": ["low", "medium", "high", "max"] }
                        },
                        "api": {
                            "chat-completions": { "base_url": "https://api.githubcopilot.com" }
                        }
                    }
                }
            }
        });
        let mut catalog = ModelsCatalog::from_json_str(&catalog_json.to_string()).unwrap();
        let live_raw = json!({
            "data": [
                {
                    "id": "claude-sonnet-4.5",
                    "name": "Claude Sonnet 4.5",
                    "model_picker_enabled": true,
                    "capabilities": {
                        "family": "claude",
                        "limits": { "max_output_tokens": 16000, "max_prompt_tokens": 200000 },
                        "supports": { "tool_calls": true }
                    }
                },
                {
                    "id": "gpt-5.4",
                    "name": "GPT-5.4",
                    "model_picker_enabled": true,
                    "capabilities": {
                        "family": "gpt",
                        "limits": { "max_output_tokens": 32000, "max_prompt_tokens": 200000 },
                        "supports": { "tool_calls": true }
                    }
                }
            ]
        });
        let (models, routes) =
            parse_copilot_models_json(&live_raw.to_string(), "https://api.githubcopilot.com")
                .unwrap();
        catalog.apply_copilot_models(models, routes);
        let mut keys = HashMap::new();
        keys.insert("github-copilot".to_string(), "ghu_test".to_string());
        let visible = catalog.available_models(Some("chat"), &keys, &[]);
        let sonnet = visible.iter().find(|m| m.id == "claude-sonnet-4.5").unwrap();
        let sonnet_ids: Vec<&str> = sonnet.variants.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(sonnet_ids, vec!["low", "medium", "high", "max"]);
        let gpt5 = visible.iter().find(|m| m.id == "gpt-5.4").unwrap();
        let gpt5_ids: Vec<&str> = gpt5.variants.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(gpt5_ids, vec!["low", "medium", "high", "xhigh"]);
    }
}
