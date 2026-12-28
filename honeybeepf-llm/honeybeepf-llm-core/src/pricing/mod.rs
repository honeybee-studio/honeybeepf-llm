//! Price table and the cost of one call from its parsed usage.

mod model_name;
mod table;

use std::collections::HashMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::Error as _;

use crate::types::{ModalityTokens, UsageInfo};
use model_name::{from_bedrock, from_fine_tune, without_date};
use table::{Modalities, ModalityRate, NEUTRAL_GEOS, Rates, RawTable};

struct ModelPrices {
    provider: String,
    standard: Rates,
    tiers: HashMap<String, Rates>,
    speed: HashMap<String, f64>,
    geo: HashMap<String, f64>,
    /// A user file's `price_multiplier` for this built-in entry's provider, else 1.
    price_multiplier: f64,
}

/// Models a user price file replaced in the table, and models it added.
#[derive(Debug, Default, PartialEq)]
pub struct Overrides {
    pub replaced: Vec<String>,
    pub added: Vec<String>,
}

/// Where one provider's prices were copied from, and when.
#[derive(Debug, Clone, PartialEq)]
pub struct PriceSource {
    pub provider: String,
    pub url: String,
    pub checked: String,
}

/// Why a call has no cost; its tokens are counted as unpriced instead of costing $0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unpriced {
    UnknownModel,
    /// A price the call needs is absent or past its last day.
    MissingPrice,
    UnsupportedModifier,
    /// Cache counts larger than the prompt total they are part of.
    InconsistentUsage,
}

impl Unpriced {
    /// Value of the `reason` label on the unpriced token counter.
    pub fn as_str(self) -> &'static str {
        match self {
            Unpriced::UnknownModel => "unknown_model",
            Unpriced::MissingPrice => "missing_price",
            Unpriced::UnsupportedModifier => "unsupported_modifier",
            Unpriced::InconsistentUsage => "inconsistent_usage",
        }
    }
}

/// Cost of one call in USD, split the way providers bill it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Cost {
    /// Prompt tokens that were neither read from nor written to the cache.
    pub input: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    /// All output tokens; reasoning is billed at the output price.
    pub output: f64,
}

pub struct PriceTable {
    version: String,
    sources: Vec<PriceSource>,
    models: HashMap<String, ModelPrices>,
    price_multipliers: HashMap<String, f64>,
}

impl PriceTable {
    /// The table shipped with the agent, copied from the providers' pricing pages.
    pub fn builtin() -> Result<Self, serde_json::Error> {
        Self::from_json(include_str!("../prices.json"))
    }

    /// Load and check a table; a typo, duplicate, bad date or negative price is an error.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        let raw: RawTable = serde_json::from_str(json)?;
        let mut models = HashMap::new();
        let mut sources = Vec::new();
        let mut price_multipliers = HashMap::new();
        for p in raw.providers {
            p.check().map_err(|why| invalid(&p.name, why))?;
            if let Some(price_multiplier) = p.price_multiplier
                && price_multipliers
                    .insert(p.name.clone(), price_multiplier)
                    .is_some()
            {
                return Err(invalid(&p.name, "price_multiplier is listed twice"));
            }
            for (name, standard) in p.models {
                let tiers = p
                    .tiers
                    .iter()
                    .filter_map(|(tier, m)| Some((tier.clone(), m.get(&name)?.clone())))
                    .collect();
                let prices = ModelPrices {
                    provider: p.name.clone(),
                    standard,
                    tiers,
                    speed: p.speed.get(&name).cloned().unwrap_or_default(),
                    geo: p.geo.get(&name).cloned().unwrap_or_default(),
                    price_multiplier: 1.0,
                };
                if models.contains_key(&name) {
                    return Err(invalid(&p.name, format!("{name} is listed twice")));
                }
                models.insert(name, prices);
            }
            sources.push(PriceSource {
                provider: p.name,
                url: p.source,
                checked: p.checked,
            });
        }
        // YYYY-MM-DD dates (checked above) sort as strings; the hash tells apart two tables of the same day.
        let newest = sources
            .iter()
            .map(|s| s.checked.as_str())
            .max()
            .unwrap_or_default();
        let derived = format!("{newest}.{:08x}", fnv1a(json));
        Ok(Self {
            version: raw.version.unwrap_or(derived),
            sources,
            models,
            price_multipliers,
        })
    }

    /// Merge a user price file over this table per model; a rejected file changes nothing.
    pub fn merge_custom(&mut self, json: &str) -> Result<Overrides, serde_json::Error> {
        let custom = Self::from_json(json)?;
        let known = |p: &&String| self.sources.iter().any(|s| s.provider == **p);
        if let Some(p) = custom.price_multipliers.keys().find(|p| !known(p)) {
            return Err(invalid(p, "price_multiplier matches no built-in provider"));
        }
        for m in self.models.values_mut() {
            m.price_multiplier = custom
                .price_multipliers
                .get(&m.provider)
                .copied()
                .unwrap_or(1.0);
        }
        let mut overrides = Overrides::default();
        for (name, prices) in custom.models {
            match self.models.insert(name.clone(), prices) {
                Some(_) => overrides.replaced.push(name),
                None => overrides.added.push(name),
            }
        }
        overrides.replaced.sort();
        overrides.added.sort();
        self.sources.extend(custom.sources);
        self.version = format!("{}+custom-{:08x}", self.version, fnv1a(json));
        Ok(overrides)
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn sources(&self) -> &[PriceSource] {
        &self.sources
    }

    /// Cost of one call at today's (UTC) prices; see [`PriceTable::cost_on`].
    pub fn cost(&self, usage: &UsageInfo) -> Result<Cost, Unpriced> {
        self.cost_on(usage, today())
    }

    /// Cost of one call on `day` (days since 1970-01-01 UTC); an amount only when every price it needs is known.
    pub fn cost_on(&self, usage: &UsageInfo, day: u32) -> Result<Cost, Unpriced> {
        let (model, rates, factor) = self.resolve(usage, day)?;
        let read = usage.cache_read_tokens.unwrap_or(0);
        let write = usage.cache_write_tokens.unwrap_or(0);
        let long = usage.cache_write_long_ttl_tokens.unwrap_or(0).min(write);
        let (mut uncached, mut short) = (uncached_input(usage)?, write - long);
        // Without a cache-write price a write is plain input; one absent only from a tier is a gap.
        let listed = |rates: &Rates| rates.cache_write.is_some();
        if !listed(rates) && !model.standard.on(day).is_ok_and(listed) {
            uncached += short;
            short = 0;
        }
        let price = |tokens: u64, rate: Option<f64>| token_cost(tokens, rate, factor);
        Ok(Cost {
            // Input, cache reads and output are split by modality (text is the remainder); the uncached
            // input's split leaves out the cached modalities. Cache writes keep the base rates.
            input: direction_cost(
                uncached,
                usage
                    .input_modalities
                    .saturating_sub(usage.cache_read_modalities),
                rates.input,
                &rates.modalities,
                |rate| rate.input,
                factor,
            )?,
            cache_read: direction_cost(
                read,
                usage.cache_read_modalities,
                rates.cache_read,
                &rates.modalities,
                |rate| rate.cache_read,
                factor,
            )?,
            cache_write: price(short, rates.cache_write)? + price(long, rates.cache_write_long)?,
            output: direction_cost(
                usage.completion_tokens,
                usage.output_modalities,
                rates.output,
                &rates.modalities,
                |rate| rate.output,
                factor,
            )?,
        })
    }

    /// Most USD a call's uncached input could save if cached, rebilled at the model's cache-read price.
    /// The bool is false when the model has no cache-read price and the bound falls back to full input cost.
    pub fn cache_savings_ceiling(&self, usage: &UsageInfo) -> Result<(f64, bool), Unpriced> {
        self.cache_savings_ceiling_on(usage, today())
    }

    /// [`PriceTable::cache_savings_ceiling`] on `day` (days since 1970-01-01 UTC).
    pub fn cache_savings_ceiling_on(
        &self,
        usage: &UsageInfo,
        day: u32,
    ) -> Result<(f64, bool), Unpriced> {
        let (_, rates, factor) = self.resolve(usage, day)?;
        let uncached = uncached_input(usage)?;
        // Split by modality like the input cost, so audio or image input is rebilled at its own rates.
        let split = usage
            .input_modalities
            .saturating_sub(usage.cache_read_modalities);
        let at = |base: Option<f64>, rate_of: fn(&ModalityRate) -> Option<f64>| {
            direction_cost(uncached, split, base, &rates.modalities, rate_of, factor)
        };
        let input = at(rates.input, |rate| rate.input)?;
        match rates.cache_read {
            Some(_) => Ok((
                (input - at(rates.cache_read, |rate| rate.cache_read)?).max(0.0),
                true,
            )),
            None => Ok((input, false)),
        }
    }

    /// A call's model, and its rates and price factor after service tier, prompt-size threshold and date.
    fn resolve(
        &self,
        usage: &UsageInfo,
        day: u32,
    ) -> Result<(&ModelPrices, &Rates, f64), Unpriced> {
        let name = usage.model.as_deref().ok_or(Unpriced::UnknownModel)?;
        // A Converse path names the model by its Bedrock ID; the call is priced as the provider's own API.
        // A fine-tuned model is priced per base snapshot, apart from the base model's own rates.
        let model = [Some(name), from_bedrock(name), from_fine_tune(name)]
            .into_iter()
            .flatten()
            .find_map(|n| {
                self.models
                    .get(n)
                    .or_else(|| without_date(n).and_then(|n| self.models.get(n)))
            })
            .ok_or(Unpriced::UnknownModel)?;
        let rates = match usage.service_tier.as_deref() {
            // Groq reports its default tier as `on_demand`.
            None | Some("default" | "auto" | "standard" | "on_demand") => Some(&model.standard),
            // OpenAI's Fast tier is reported as `priority`; accept either name.
            Some("fast") => model.tiers.get("priority"),
            Some(tier) => model.tiers.get(tier),
        }
        .ok_or(Unpriced::UnsupportedModifier)?
        .on(day)?;
        // A tier without its own threshold still switches at the standard one.
        let limit = match rates.above_tokens {
            Some(limit) => Some(limit),
            None => model.standard.on(day)?.above_tokens,
        };
        let rates = match limit {
            Some(limit) if usage.prompt_tokens > limit => {
                rates.above.as_deref().ok_or(Unpriced::MissingPrice)?
            }
            _ => rates,
        };
        let factor = model.price_multiplier
            * multiplier(&model.speed, usage.speed.as_deref(), &["standard"])?
            * multiplier(&model.geo, usage.inference_geo.as_deref(), NEUTRAL_GEOS)?;
        Ok((model, rates, factor))
    }
}

/// One direction's cost: each non-text modality takes its tokens from the total at its own rate (or the
/// base rate) and the rest is text; modality tokens above the total are the cached part, billed in the
/// cache bucket.
fn direction_cost(
    total: u64,
    split: ModalityTokens,
    base_rate: Option<f64>,
    modality_rates: &Modalities,
    rate_of: fn(&ModalityRate) -> Option<f64>,
    factor: f64,
) -> Result<f64, Unpriced> {
    let rate_for = |rate: &Option<ModalityRate>| rate.as_ref().and_then(rate_of).or(base_rate);
    let mut remaining = total;
    let mut take = |tokens: u64| {
        let taken = tokens.min(remaining);
        remaining -= taken;
        taken
    };
    let audio_tokens = take(split.audio);
    let image_tokens = take(split.image);
    let video_tokens = take(split.video);
    let text_tokens = remaining;
    Ok(token_cost(text_tokens, base_rate, factor)?
        + token_cost(audio_tokens, rate_for(&modality_rates.audio), factor)?
        + token_cost(image_tokens, rate_for(&modality_rates.image), factor)?
        + token_cost(video_tokens, rate_for(&modality_rates.video), factor)?)
}

/// USD for `tokens` at `rate` per million tokens times `factor`; zero tokens need no price.
fn token_cost(tokens: u64, rate: Option<f64>, factor: f64) -> Result<f64, Unpriced> {
    match (tokens, rate) {
        (0, _) => Ok(0.0),
        (_, Some(rate)) => Ok(tokens as f64 * rate * factor / 1_000_000.0),
        (_, None) => Err(Unpriced::MissingPrice),
    }
}

/// Prompt tokens billed at the input price: the prompt minus the cache reads and writes within it.
fn uncached_input(usage: &UsageInfo) -> Result<u64, Unpriced> {
    let read = usage.cache_read_tokens.unwrap_or(0);
    let write = usage.cache_write_tokens.unwrap_or(0);
    read.checked_add(write)
        .and_then(|cached| usage.prompt_tokens.checked_sub(cached))
        .ok_or(Unpriced::InconsistentUsage)
}

/// Days since 1970-01-01 (UTC) today, saturating if the clock is implausibly far ahead.
fn today() -> u32 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    u32::try_from(secs / 86_400).unwrap_or(u32::MAX)
}

fn invalid(provider: &str, why: impl fmt::Display) -> serde_json::Error {
    serde_json::Error::custom(format!("{provider}: {why}"))
}

/// FNV-1a: stable across builds, so the version label changes only with the file.
fn fnv1a(s: &str) -> u32 {
    s.bytes().fold(0x811c_9dc5, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

fn multiplier(
    map: &HashMap<String, f64>,
    v: Option<&str>,
    neutral: &[&str],
) -> Result<f64, Unpriced> {
    match v {
        None => Ok(1.0),
        Some(v) if neutral.contains(&v) => Ok(1.0),
        Some(v) => map.get(v).copied().ok_or(Unpriced::UnsupportedModifier),
    }
}
