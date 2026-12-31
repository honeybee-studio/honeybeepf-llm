use serde_json::Value;

use super::config::{
    CacheConfig, IdentityConfig, ProviderConfig, TokenConfig, host_matches, path_matches,
};
use super::request::{RequestExtractor, get_extractor};
use crate::byte_utils::get_nested_value;
use crate::types::{ModalityTokens, UsageInfo, model_name};

/// Keys looked up here by name, whatever the configured paths are.
#[rustfmt::skip]
pub(super) const FIXED_KEYS: [&str; 12] = [
    "audio_tokens", "category", "content", "from", "image_tokens", "modality", "model", "object",
    "tokenCount", "tokens", "trigger", "type",
];

/// `usage.iterations` entry types the top-level usage leaves out whether or not a fallback ran.
const ADVISOR: &str = "advisor_message";
const COMPACTION: &str = "compaction";

/// A provider instance created from configuration
pub struct ConfigurableProvider {
    config: ProviderConfig,
    extractor: Box<dyn RequestExtractor>,
}

impl ConfigurableProvider {
    pub fn new(config: ProviderConfig) -> Self {
        let extractor = get_extractor(&config.request_extractor);
        Self { config, extractor }
    }

    pub fn name(&self) -> &str {
        &self.config.name
    }

    /// Check if this provider matches the given host and path
    pub fn matches(&self, host: &str, path: &str) -> bool {
        let host_match =
            self.config.hosts.is_empty() || self.config.hosts.iter().any(|h| host_matches(host, h));
        let path_match =
            self.config.paths.is_empty() || self.config.paths.iter().any(|p| path_matches(path, p));
        host_match && path_match
    }

    /// Check if request JSON looks like this provider's format
    pub fn detect_request(&self, json: &Value) -> bool {
        // Try to extract text - if we get something, it's likely a match
        let text = self.extractor.extract(json);
        !text.is_empty()
    }

    /// Extract text from request for token estimation
    pub fn extract_request_text(&self, json: &Value) -> String {
        self.extractor.extract(json)
    }

    /// Parse usage from response JSON using configured paths
    pub fn parse_usage(&self, json: &Value) -> Option<UsageInfo> {
        if self.config.usage_unsupported {
            return None;
        }
        let response = &self.config.response;
        if let Some(want) = &response.identity.root_object
            && text(json, "object").as_deref() != Some(want)
        {
            return None;
        }
        if let Some(field) = &response.identity.required_root_field
            && get_nested_value(json, field).is_none()
        {
            return None;
        }
        let usage = get_nested_value(json, &response.tokens.usage_path)?;
        if !is_own_usage(&response.identity, usage) {
            return None;
        }

        let mut info = self.read_usage(usage, json)?;
        let entries = response
            .identity
            .iterations_path
            .as_ref()
            .and_then(|path| get_nested_value(usage, path))
            .and_then(Value::as_array);

        // The top level sums only the `message` entries; each advisor call is billed apart at its own
        // model's rates, each compaction at this response's.
        for entry in entries.into_iter().flatten() {
            let kind = entry_type(entry);
            if kind != Some(ADVISOR) && kind != Some(COMPACTION) {
                continue;
            }
            let Some(mut apart) = self.read_usage(entry, entry) else {
                continue;
            };
            if kind == Some(COMPACTION) {
                apart.compaction = true;
                // The entry has no model, speed or region of its own.
                apart.model.clone_from(&info.model);
                apart.speed.clone_from(&info.speed);
                apart.inference_geo.clone_from(&info.inference_geo);
            } else if apart.model.is_some() {
                apart.advisor = true;
            } else {
                continue;
            }
            info.iterations.push(apart);
        }

        // Server-side fallback: the served attempt is the final `fallback_message` entry that the
        // top-level usage already counts, so engage only when that entry is last.
        if let Some(entries) = entries
            && let Some(served) = entries.last()
            && entry_type(served) == Some("fallback_message")
        {
            // A mid-output streaming fallback names the requested (declined) model at the top level,
            // so take the served model from the fallback_message entry.
            if let Some(model) = text(served, &response.identity.model_path).and_then(model_name) {
                info.model = Some(model);
            }
            // The earlier entries are the declined attempts, each billed under its own model. The
            // refusal category is read from the `content` fallback block that names the same
            // declined model in `from.model`, not by position: block and attempt counts can differ.
            let categories = fallback_categories(json);
            for entry in entries[..entries.len() - 1]
                .iter()
                .filter(|e| !matches!(entry_type(e), Some(ADVISOR | COMPACTION)))
            {
                if let Some(mut attempt) = self.read_usage(entry, entry)
                    && attempt.model.is_some()
                {
                    // Suppress cost only where the provider declares billed_categories: a before-output
                    // decline (no output tokens) in any other category records tokens but no cost; a
                    // mid-output decline always bills.
                    if let Some(billed) = &response.pricing.billed_categories
                        && attempt.completion_tokens == 0
                    {
                        let category = attempt
                            .model
                            .as_deref()
                            .and_then(|model| category_of(&categories, model));
                        attempt.cost_suppressed = !is_billed_category(category, billed);
                    }
                    info.iterations.push(attempt);
                }
            }
        }
        Some(info)
    }

    /// One attempt's usage: `usage` holds the token counts, `root` the model name and service tier.
    fn read_usage(&self, usage: &Value, root: &Value) -> Option<UsageInfo> {
        let response = &self.config.response;
        let tokens = read_tokens(&response.tokens, usage)?;
        let cache = read_cache(&response.cache, usage, tokens.prompt);
        let prompt = if response.cache.prompt_excludes_cache {
            tokens
                .prompt
                .saturating_add(cache.read.unwrap_or(0))
                .saturating_add(cache.write.unwrap_or(0))
        } else {
            tokens.prompt
        };
        let pricing = &response.pricing;

        let modalities = &response.modalities;
        Some(UsageInfo {
            prompt_tokens: prompt,
            completion_tokens: tokens.completion,
            input_modalities: read_modalities(
                usage,
                &modalities.input_details,
                &modalities.input_array,
            )
            .clamped_to(prompt),
            output_modalities: read_modalities(
                usage,
                &modalities.output_details,
                &modalities.output_array,
            )
            .clamped_to(tokens.completion),
            cache_read_modalities: read_modalities(
                usage,
                &modalities.cache_read_details,
                &modalities.cache_read_array,
            )
            .clamped_to(cache.read.unwrap_or(0)),
            thoughts_tokens: tokens.thoughts,
            cache_read_tokens: cache.read,
            cache_write_tokens: cache.write,
            cache_write_long_ttl_tokens: cache.write_long_ttl,
            model: text(root, &response.identity.model_path).and_then(model_name),
            operation: self.config.operation,
            service_tier: optional_text(root, &pricing.service_tier_path),
            speed: optional_text(usage, &pricing.speed),
            inference_geo: optional_text(usage, &pricing.inference_geo),
            iterations: Vec::new(),
            cost_suppressed: false,
            advisor: false,
            compaction: false,
        })
    }
}

fn entry_type(entry: &Value) -> Option<&str> {
    entry.get("type").and_then(Value::as_str)
}

struct Tokens {
    prompt: u64,
    completion: u64,
    thoughts: Option<u64>,
}

struct Cache {
    read: Option<u64>,
    write: Option<u64>,
    write_long_ttl: Option<u64>,
}

/// The response's `content` fallback blocks as (declined model, refusal category) pairs, keyed by
/// the block's `from.model`; a block without that model cannot be matched and is dropped.
fn fallback_categories(root: &Value) -> Vec<(String, Option<String>)> {
    let Some(blocks) = root.get("content").and_then(Value::as_array) else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("fallback"))
        .filter_map(|b| {
            let from = get_nested_value(b, "from.model").and_then(Value::as_str)?;
            let category = get_nested_value(b, "trigger.category")
                .and_then(Value::as_str)
                .map(str::to_string);
            Some((from.to_string(), category))
        })
        .collect()
}

/// The refusal category recorded for a declined model; `None` when no block named it or it carried none.
fn category_of<'a>(blocks: &'a [(String, Option<String>)], model: &str) -> Option<&'a str> {
    blocks
        .iter()
        .find(|(from, _)| from == model)
        .and_then(|(_, category)| category.as_deref())
}

/// Whether a before-output decline in this category is billed; an unknown category never is.
fn is_billed_category(category: Option<&str>, billed: &[String]) -> bool {
    category.is_some_and(|c| billed.iter().any(|b| b == c))
}

fn is_own_usage(config: &IdentityConfig, usage: &Value) -> bool {
    config
        .required_field
        .as_ref()
        .is_none_or(|field| get_nested_value(usage, field).is_some())
}

/// Prompt, completion and reasoning counts; `None` when a required count is missing.
fn read_tokens(config: &TokenConfig, usage: &Value) -> Option<Tokens> {
    let prompt =
        get_nested_value(usage, &config.prompt_tokens).and_then(serde_json::Value::as_u64)?;
    let completion = match get_nested_value(usage, &config.completion_tokens) {
        Some(v) => v.as_u64()?,
        None if config.completion_optional => 0,
        None => return None,
    };
    let prompt =
        prompt.saturating_add(optional_count(usage, &config.extra_prompt_tokens).unwrap_or(0));
    let thoughts = optional_count(usage, &config.thoughts_tokens);
    let completion = if config.completion_excludes_thoughts {
        completion.saturating_add(thoughts.unwrap_or(0))
    } else {
        completion
    };
    Some(Tokens {
        prompt,
        completion,
        thoughts,
    })
}

fn read_cache(config: &CacheConfig, usage: &Value, prompt: u64) -> Cache {
    let read = optional_count(usage, &config.cache_read_tokens);
    let mut write = optional_count(usage, &config.cache_write_tokens);
    if !config.prompt_excludes_cache {
        // OpenAI has reported writes that repeat the tokens read; a prompt token is billed once.
        let unread = prompt.saturating_sub(read.unwrap_or(0));
        write = write.map(|write| write.min(unread));
    }
    // The breakdown and the total can come from different SSE events; keep it inside the total.
    let write_long_ttl = optional_count(usage, &config.cache_write_long_ttl_tokens)
        .zip(write)
        .map(|(long, all)| long.min(all));
    Cache {
        read,
        write,
        write_long_ttl,
    }
}

/// Non-text modality tokens for one direction, from an OpenAI `*_tokens_details` object or a Gemini array of
/// `{modality, tokenCount}` (generateContent) or `{modality, tokens}` (Interactions, lowercase modality); TEXT,
/// DOCUMENT and unknown modalities fall into text (the remainder).
fn read_modalities(
    usage: &Value,
    details: &Option<String>,
    array: &Option<String>,
) -> ModalityTokens {
    let mut modalities = ModalityTokens::default();
    if let Some(obj) = details.as_ref().and_then(|p| get_nested_value(usage, p)) {
        modalities.audio = obj.get("audio_tokens").and_then(Value::as_u64).unwrap_or(0);
        modalities.image = obj.get("image_tokens").and_then(Value::as_u64).unwrap_or(0);
    }
    if let Some(arr) = array
        .as_ref()
        .and_then(|p| get_nested_value(usage, p))
        .and_then(Value::as_array)
    {
        for el in arr {
            let count = el
                .get("tokenCount")
                .or_else(|| el.get("tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let modality = el
                .get("modality")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let slot = match modality.to_ascii_uppercase().as_str() {
                "AUDIO" => &mut modalities.audio,
                "IMAGE" => &mut modalities.image,
                "VIDEO" => &mut modalities.video,
                _ => continue,
            };
            *slot = slot.saturating_add(count);
        }
    }
    modalities
}

fn optional_count(root: &Value, path: &Option<String>) -> Option<u64> {
    path.as_ref()
        .and_then(|path| get_nested_value(root, path))
        .and_then(serde_json::Value::as_u64)
}

fn text(root: &Value, path: &str) -> Option<String> {
    get_nested_value(root, path)
        .and_then(|v| v.as_str())
        .map(std::string::ToString::to_string)
}

fn optional_text(root: &Value, path: &Option<String>) -> Option<String> {
    path.as_ref().and_then(|path| text(root, path))
}
