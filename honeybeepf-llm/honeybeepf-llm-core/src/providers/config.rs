use serde::Deserialize;

use super::usage::FIXED_KEYS;

/// Built-in providers in the `LLM_PROVIDERS_CONFIG` format; serde skips their `note` fields.
const DEFAULT_PROVIDERS: &str = include_str!("default_providers.json");

/// Type of request text extractor to use
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RequestExtractorType {
    /// OpenAI/Anthropic style: messages[].content
    #[default]
    Messages,
    /// Gemini style: contents[].parts[].text
    Contents,
    /// Simple prompt field: prompt
    Prompt,
    /// OpenAI Responses style: input as a string or input[].content
    Input,
    /// No extraction (skip request text estimation)
    None,
}

/// Configuration for parsing usage from response JSON, read from flat keys
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(from = "FlatResponseConfig")]
pub struct ResponseConfig {
    pub tokens: TokenConfig,
    pub cache: CacheConfig,
    pub pricing: PricingConfig,
    pub identity: IdentityConfig,
    pub modalities: ModalityConfig,
}

impl ResponseConfig {
    /// Every JSON object key `parse_usage` may look up with this config, so a reader can skip all others.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        // No `..`: a new path field must be added to the list.
        let TokenConfig {
            usage_path,
            prompt_tokens,
            completion_tokens,
            completion_optional: _,
            extra_prompt_tokens,
            thoughts_tokens,
            completion_excludes_thoughts: _,
        } = &self.tokens;
        let CacheConfig {
            cache_read_tokens,
            cache_write_tokens,
            cache_write_long_ttl_tokens,
            prompt_excludes_cache: _,
        } = &self.cache;
        let PricingConfig {
            service_tier_path,
            speed,
            inference_geo,
            billed_categories: _,
        } = &self.pricing;
        let IdentityConfig {
            model_path,
            required_field,
            iterations_path,
            root_object: _,
            required_root_field,
        } = &self.identity;
        let ModalityConfig {
            input_details,
            output_details,
            cache_read_details,
            input_array,
            output_array,
            cache_read_array,
        } = &self.modalities;
        #[rustfmt::skip]
        let optional = [
            extra_prompt_tokens, thoughts_tokens, cache_read_tokens, cache_write_tokens,
            cache_write_long_ttl_tokens, service_tier_path, speed, inference_geo, required_field,
            iterations_path, required_root_field, input_details, output_details, cache_read_details,
            input_array, output_array, cache_read_array,
        ];
        [usage_path, prompt_tokens, completion_tokens, model_path]
            .into_iter()
            .chain(optional.into_iter().flatten())
            .flat_map(|path| path.split('.'))
            .chain(FIXED_KEYS)
    }
}

/// Where a response splits its input/output tokens by modality, for providers that report it.
#[derive(Debug, Clone, Default)]
pub struct ModalityConfig {
    /// OpenAI: object holding input `audio_tokens`/`image_tokens` (e.g. `prompt_tokens_details`).
    pub input_details: Option<String>,
    /// OpenAI: object holding output `audio_tokens`/`image_tokens` (e.g. `completion_tokens_details`).
    pub output_details: Option<String>,
    /// OpenAI: object holding the cached input's `audio_tokens`/`image_tokens` (Realtime
    /// `input_token_details.cached_tokens_details`).
    pub cache_read_details: Option<String>,
    /// Gemini: array of `{modality, tokenCount}` for input (e.g. `promptTokensDetails`), or of `{modality, tokens}`
    /// (Interactions `input_tokens_by_modality`).
    pub input_array: Option<String>,
    /// Gemini: array of `{modality, tokenCount}` for output (e.g. `candidatesTokensDetails`), or of
    /// `{modality, tokens}` (Interactions `output_tokens_by_modality`).
    pub output_array: Option<String>,
    /// Gemini: array of `{modality, tokenCount}` for the cached input (e.g. `cacheTokensDetails`), or of
    /// `{modality, tokens}` (Interactions `cached_tokens_by_modality`).
    pub cache_read_array: Option<String>,
}

/// Where the prompt, completion and reasoning counts are, and how they add up
#[derive(Debug, Clone)]
pub struct TokenConfig {
    /// JSON path to the usage object (e.g., "usage" or "usageMetadata")
    pub usage_path: String,

    /// Field name for prompt/input tokens within usage object
    pub prompt_tokens: String,

    /// Field name for completion/output tokens within usage object
    pub completion_tokens: String,

    /// Whether a missing `completion_tokens` field means 0 (Gemini leaves it out when nothing was generated)
    pub completion_optional: bool,

    /// Optional: field name for input tokens counted outside `prompt_tokens`, added to the input total
    pub extra_prompt_tokens: Option<String>,

    /// Optional: field name for thinking/reasoning tokens
    pub thoughts_tokens: Option<String>,

    /// Whether `completion_tokens` leaves out thinking tokens (Gemini), so the output total adds them back
    pub completion_excludes_thoughts: bool,
}

/// Where the prompt tokens read from and written to the provider cache are
#[derive(Debug, Clone, Default)]
pub struct CacheConfig {
    /// Optional: field name for prompt tokens read from the provider cache
    pub cache_read_tokens: Option<String>,

    /// Optional: field name for prompt tokens written to the provider cache
    pub cache_write_tokens: Option<String>,

    /// Optional: field name for the cache writes with the longer, pricier lifetime
    pub cache_write_long_ttl_tokens: Option<String>,

    /// Whether `prompt_tokens` leaves out cache tokens (Anthropic), so the input total adds them back
    pub prompt_excludes_cache: bool,
}

/// Fields that only feed the price modifiers
#[derive(Debug, Clone, Default)]
pub struct PricingConfig {
    /// Optional: JSON path to the served service tier (from root, e.g., "service_tier")
    pub service_tier_path: Option<String>,

    /// Optional: field name for the speed mode within the usage object
    pub speed: Option<String>,

    /// Optional: field name for the inference geography within the usage object
    pub inference_geo: Option<String>,

    /// Optional: refusal categories billed even when a server-side fallback attempt declined before
    /// output; a before-output decline in any other category records tokens but no cost.
    pub billed_categories: Option<Vec<String>>,
}

/// Which usage belongs to this provider and which model served it
#[derive(Debug, Clone)]
pub struct IdentityConfig {
    /// JSON path to model name (from root, e.g., "model" or "modelVersion")
    pub model_path: String,

    /// Optional: usage field that must be present, to tell apart providers sharing token keys
    pub required_field: Option<String>,

    /// Optional: usage field holding the per-attempt billing records of a server-side fallback
    /// response; every entry but the last (the served attempt the top-level usage already counts)
    /// is a billed attempt under its own model.
    pub iterations_path: Option<String>,

    /// Optional: the response root's `object` must equal this. A permissive entry (embeddings omit
    /// output tokens, so `completion_optional`) would otherwise claim a generation body that is
    /// missing or zeroes its completion count; requiring `object: "list"` keeps it to embeddings.
    pub root_object: Option<String>,

    /// Optional: a response root field that must be present. Where two entries read the same usage
    /// keys (Gemini embeddings and chat both use usageMetadata.promptTokenCount with
    /// completion_optional), the embeddings body's root `embedding` tells them apart.
    pub required_root_field: Option<String>,
}

// Not `#[serde(flatten)]`: it skips the config crate's conversions (`yes` or `1` as a boolean).
// Field order is part of the format: serde also reads `response` as an array in this order.
#[derive(Deserialize)]
struct FlatResponseConfig {
    #[serde(default = "default_usage_path")]
    usage_path: String,
    #[serde(default = "default_prompt_tokens")]
    prompt_tokens: String,
    #[serde(default = "default_completion_tokens")]
    completion_tokens: String,
    #[serde(default)]
    completion_optional: bool,
    extra_prompt_tokens: Option<String>,
    thoughts_tokens: Option<String>,
    #[serde(default)]
    completion_excludes_thoughts: bool,
    #[serde(alias = "cached_tokens")]
    cache_read_tokens: Option<String>,
    cache_write_tokens: Option<String>,
    cache_write_long_ttl_tokens: Option<String>,
    speed: Option<String>,
    inference_geo: Option<String>,
    #[serde(default)]
    prompt_excludes_cache: bool,
    required_field: Option<String>,
    #[serde(default = "default_model_path")]
    model_path: String,
    service_tier_path: Option<String>,
    iterations_path: Option<String>,
    billed_categories: Option<Vec<String>>,
    root_object: Option<String>,
    input_modality_details: Option<String>,
    output_modality_details: Option<String>,
    cache_read_modality_details: Option<String>,
    input_modality_array: Option<String>,
    output_modality_array: Option<String>,
    cache_read_modality_array: Option<String>,
    required_root_field: Option<String>,
}

impl From<FlatResponseConfig> for ResponseConfig {
    fn from(flat: FlatResponseConfig) -> Self {
        Self {
            tokens: TokenConfig {
                usage_path: flat.usage_path,
                prompt_tokens: flat.prompt_tokens,
                completion_tokens: flat.completion_tokens,
                completion_optional: flat.completion_optional,
                extra_prompt_tokens: flat.extra_prompt_tokens,
                thoughts_tokens: flat.thoughts_tokens,
                completion_excludes_thoughts: flat.completion_excludes_thoughts,
            },
            cache: CacheConfig {
                cache_read_tokens: flat.cache_read_tokens,
                cache_write_tokens: flat.cache_write_tokens,
                cache_write_long_ttl_tokens: flat.cache_write_long_ttl_tokens,
                prompt_excludes_cache: flat.prompt_excludes_cache,
            },
            pricing: PricingConfig {
                service_tier_path: flat.service_tier_path,
                speed: flat.speed,
                inference_geo: flat.inference_geo,
                billed_categories: flat.billed_categories,
            },
            identity: IdentityConfig {
                model_path: flat.model_path,
                required_field: flat.required_field,
                iterations_path: flat.iterations_path,
                root_object: flat.root_object,
                required_root_field: flat.required_root_field,
            },
            modalities: ModalityConfig {
                input_details: flat.input_modality_details,
                output_details: flat.output_modality_details,
                cache_read_details: flat.cache_read_modality_details,
                input_array: flat.input_modality_array,
                output_array: flat.output_modality_array,
                cache_read_array: flat.cache_read_modality_array,
            },
        }
    }
}

fn default_usage_path() -> String {
    "usage".to_string()
}
fn default_prompt_tokens() -> String {
    "prompt_tokens".to_string()
}
fn default_completion_tokens() -> String {
    "completion_tokens".to_string()
}
fn default_model_path() -> String {
    "model".to_string()
}

impl Default for TokenConfig {
    fn default() -> Self {
        Self {
            usage_path: default_usage_path(),
            prompt_tokens: default_prompt_tokens(),
            completion_tokens: default_completion_tokens(),
            completion_optional: false,
            extra_prompt_tokens: None,
            thoughts_tokens: None,
            completion_excludes_thoughts: false,
        }
    }
}

impl Default for IdentityConfig {
    fn default() -> Self {
        Self {
            model_path: default_model_path(),
            required_field: None,
            iterations_path: None,
            root_object: None,
            required_root_field: None,
        }
    }
}

/// Marks a provider's hosts as in-cluster plaintext (non-TLS) endpoints to capture at the socket
/// level, and names the port they serve plain HTTP on. Absent = TLS-only (the default).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlaintextConfig {
    /// Service port the application connects to (e.g., 8000 for vLLM).
    pub port: u16,

    /// Kubernetes namespace of the host's Service, when the host is not an FQDN that carries it.
    #[serde(default)]
    pub namespace: Option<String>,
}

/// Configuration for a single LLM provider
#[derive(Debug, Clone, Deserialize)]
pub struct ProviderConfig {
    /// Provider name (for logging/metrics)
    pub name: String,

    /// Host patterns to match (e.g., ["api.openai.com"])
    #[serde(default)]
    pub hosts: Vec<String>,

    /// Path patterns to match (e.g., ["/chat/completions"])
    #[serde(default)]
    pub paths: Vec<String>,

    /// Response parsing configuration
    #[serde(default)]
    pub response: ResponseConfig,

    /// Request text extraction type
    #[serde(default)]
    pub request_extractor: RequestExtractorType,

    /// Whether these endpoints are generation or embedding calls (the `operation` metric label).
    #[serde(default)]
    pub operation: crate::types::Operation,

    /// Present only for in-cluster plaintext capture; TLS-only providers leave it unset.
    #[serde(default)]
    pub plaintext: Option<PlaintextConfig>,

    /// Detected but never parsed for usage: each call is counted under the `agent_session` unparsed
    /// reason, because the response carries a running session total, not one call's tokens.
    #[serde(default)]
    pub record_only: bool,

    /// Detected but never parsed for usage: each call is counted under the `usage_unsupported` unparsed
    /// reason, because the response's usage fields would be read as the wrong token counts.
    #[serde(default)]
    pub usage_unsupported: bool,

    /// A gateway inside the cluster (LiteLLM, a company proxy), whose own calls to the providers are
    /// recorded too: calls to it are labeled `hop="gateway"` so totals can leave them out.
    #[serde(default)]
    pub gateway: bool,
}

impl ProviderConfig {
    /// Why this entry is not safe to run from a user's config (see `ProviderRegistry::checked`).
    fn unsafe_reason(&self) -> Option<&'static str> {
        // A provider host and a bare IP: a pattern matching both is not about any one service.
        const UNRELATED_HOSTS: [&str; 2] = ["api.anthropic.com", "198.51.100.7:443"];
        if self.hosts.is_empty()
            || self.hosts.iter().any(|h| {
                h.replace('*', "").len() < 3
                    || UNRELATED_HOSTS.iter().all(|host| host_matches(host, h))
            })
        {
            return Some(
                "it matches any host (no hosts, or a pattern like \"*\" or one under 3 characters)",
            );
        }
        let field = self
            .response
            .identity
            .model_path
            .rsplit('.')
            .next()
            .unwrap_or_default();
        if !field.to_ascii_lowercase().contains("model") {
            return Some("model_path must name a model field");
        }
        None
    }
}

/// Registry of all configured providers
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProviderRegistry {
    pub providers: Vec<ProviderConfig>,
}

impl ProviderRegistry {
    /// Load from JSON string
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// Create with default providers (OpenAI, Anthropic, Gemini, Bedrock), including their cloud endpoints
    ///
    /// # Panics
    /// If the compiled-in provider list does not parse, which a test rules out.
    pub fn with_defaults() -> Self {
        // An empty list would record nothing without any error, so fail at startup instead.
        Self::from_json(DEFAULT_PROVIDERS).expect("built-in default_providers.json must parse")
    }

    /// The providers safe to run from a user's config, and why each other one is left out: one without
    /// hosts or with a pattern of a character or two would match nearly every TLS connection on the node,
    /// and a `model_path` to a field not named for a model would copy any string the response holds.
    pub fn checked(self) -> (Self, Vec<String>) {
        let mut dropped = Vec::new();
        let providers = self
            .providers
            .into_iter()
            .filter(|p| match p.unsafe_reason() {
                Some(why) => {
                    // Debug-escaped: a name from the ConfigMap must not forge a log line.
                    dropped.push(format!("{:?} is ignored: {why}", p.name));
                    false
                }
                None => true,
            })
            .collect();
        (Self { providers }, dropped)
    }

    /// Adds `user` providers; a user provider replaces every one here with the same name.
    pub fn merge(self, user: Self) -> Self {
        let replaced: Vec<String> = user.providers.iter().map(|u| u.name.clone()).collect();
        let mut rest = user.providers;
        let mut providers = Vec::with_capacity(self.providers.len() + rest.len());
        for provider in self.providers {
            if !replaced.contains(&provider.name) {
                providers.push(provider);
                continue;
            }
            // Usage parsing tries providers in order, so replacements take the first replaced one's place.
            let (same, others): (Vec<_>, Vec<_>) =
                rest.into_iter().partition(|u| u.name == provider.name);
            providers.extend(same);
            rest = others;
        }
        providers.extend(rest);
        Self { providers }
    }

    /// Find matching provider for given host and path
    pub fn find_provider(&self, host: &str, path: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|p| {
            let host_match = p.hosts.is_empty() || p.hosts.iter().any(|h| host_matches(host, h));
            let path_match =
                p.paths.is_empty() || p.paths.iter().any(|pat| path_matches(path, pat));
            host_match && path_match
        })
    }

    /// Find a provider by path alone, ignoring the host: the first entry whose non-empty path
    /// patterns match. Shape detection uses it to pick a response parser for an LLM call to
    /// a host no entry lists; an entry without paths never matches here.
    pub fn find_provider_by_path(&self, path: &str) -> Option<&ProviderConfig> {
        self.providers
            .iter()
            .find(|p| p.paths.iter().any(|pat| path_matches(path, pat)))
    }

    /// Whether some provider can match `host`; a provider without hosts matches every host.
    pub fn may_serve_host(&self, host: &str) -> bool {
        self.providers
            .iter()
            .any(|p| p.hosts.is_empty() || p.hosts.iter().any(|h| host_matches(host, h)))
    }
}

/// Substring match; a pattern with one `*` must cover the whole host (port ignored), so regional hosts like
/// `bedrock-mantle.*.api.aws` don't widen to every `api.aws` service.
pub fn host_matches(host: &str, pattern: &str) -> bool {
    match pattern.split_once('*') {
        Some((head, tail)) => {
            let host = host.split_once(':').map_or(host, |(h, _)| h);
            host.len() >= head.len() + tail.len() && host.starts_with(head) && host.ends_with(tail)
        }
        None => host.contains(pattern),
    }
}

/// Substring match; a trailing `$` anchors the pattern to the path end, ignoring the query and one trailing `/`.
pub fn path_matches(path: &str, pattern: &str) -> bool {
    match pattern.strip_suffix('$') {
        Some(suffix) => {
            let path = path.split_once('?').map_or(path, |(p, _)| p);
            ends_with_pattern(path, suffix)
                || path
                    .strip_suffix('/')
                    .is_some_and(|p| ends_with_pattern(p, suffix))
        }
        None => path.contains(pattern),
    }
}

/// Whether `text` ends with `pattern`, where one `*` stands for any run of characters.
fn ends_with_pattern(text: &str, pattern: &str) -> bool {
    match pattern.split_once('*') {
        Some((head, tail)) => text
            .strip_suffix(tail)
            .is_some_and(|rest| rest.contains(head)),
        None => text.ends_with(pattern),
    }
}
