use super::litellm::{ModelPricing, TimePeriodPrice};
use super::{CatalogSource, SourceOrder};
use crate::{model_aliases, provider_identity, TokenBreakdown};
use jiff::civil::Weekday;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

const MAX_LOOKUP_CACHE_ENTRIES: usize = 512;
const TIERED_PRICING_THRESHOLD_128K_TOKENS: f64 = 128_000.0;
const TIERED_PRICING_THRESHOLD_200K_TOKENS: f64 = 200_000.0;
const TIERED_PRICING_THRESHOLD_256K_TOKENS: f64 = 256_000.0;
const TIERED_PRICING_THRESHOLD_272K_TOKENS: f64 = 272_000.0;

#[derive(Clone, PartialEq, Eq, Hash)]
struct LookupKey {
    model_id: String,
    provider_scope: Option<String>,
}

struct CatalogKey {
    raw: String,
    model_id: String,
    scope: CatalogScope,
}

enum CatalogScope {
    Unscoped,
    Provider(String),
    Route,
}

pub struct PricingLookup {
    litellm: Arc<HashMap<String, ModelPricing>>,
    openrouter: Arc<HashMap<String, ModelPricing>>,
    models_dev: Arc<HashMap<String, ModelPricing>>,
    litellm_keys: Arc<[CatalogKey]>,
    openrouter_keys: Arc<[CatalogKey]>,
    models_dev_keys: Arc<[CatalogKey]>,
    order: SourceOrder,
    lookup_cache: RwLock<HashMap<LookupKey, Option<LookupResult>>>,
}

#[derive(Clone)]
pub struct LookupResult {
    pub pricing: ModelPricing,
    pub pricing_source: String,
    pub matched_key: String,
    pub billing_provider: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PricingComputationError {
    #[error("prompt token counts exceed i64::MAX")]
    TokenCountOverflow,
    #[error("output and reasoning token counts exceed i64::MAX")]
    OutputReasoningTokenOverflow,
    #[error("invalid pricing timestamp in milliseconds: {timestamp_ms}")]
    InvalidTimestamp { timestamp_ms: i64 },
    #[error("pricing produced a non-finite {component} cost")]
    NonFiniteCost { component: &'static str },
    #[error("unsupported service tier `{tier}`")]
    UnsupportedServiceTier { tier: String },
    #[error("service tier `{tier}` has no valid {component} rate in the selected pricing row")]
    MissingServiceTierRate {
        tier: String,
        component: &'static str,
    },
    #[error("one-hour cache writes have no valid rate in the selected pricing row")]
    MissingCacheWrite1hRate,
    #[error(
        "aggregate usage cannot establish per-request pricing above {threshold} prompt tokens"
    )]
    AmbiguousRequestTier { threshold: i64 },
    #[error("custom pricing for billing provider `{provider}` has no {component} rate")]
    MissingBillingRate {
        provider: String,
        component: &'static str,
    },
}

impl PricingLookup {
    pub fn new(
        litellm: HashMap<String, ModelPricing>,
        openrouter: HashMap<String, ModelPricing>,
    ) -> Self {
        Self::new_with_models_dev(litellm, openrouter, HashMap::new())
    }

    pub fn new_with_models_dev(
        litellm: HashMap<String, ModelPricing>,
        openrouter: HashMap<String, ModelPricing>,
        models_dev: HashMap<String, ModelPricing>,
    ) -> Self {
        Self::new_with_models_dev_and_order(litellm, openrouter, models_dev, SourceOrder::default())
    }

    pub fn new_with_models_dev_and_order(
        litellm: HashMap<String, ModelPricing>,
        openrouter: HashMap<String, ModelPricing>,
        models_dev: HashMap<String, ModelPricing>,
        order: SourceOrder,
    ) -> Self {
        let litellm_keys = sorted_catalog_keys(&litellm, CatalogSource::Litellm);
        let openrouter_keys = sorted_catalog_keys(&openrouter, CatalogSource::Openrouter);
        let models_dev_keys = sorted_catalog_keys(&models_dev, CatalogSource::ModelsDev);

        Self {
            litellm: Arc::new(litellm),
            openrouter: Arc::new(openrouter),
            models_dev: Arc::new(models_dev),
            litellm_keys: litellm_keys.into(),
            openrouter_keys: openrouter_keys.into(),
            models_dev_keys: models_dev_keys.into(),
            order,
            lookup_cache: RwLock::new(HashMap::with_capacity(64)),
        }
    }

    pub fn lookup(&self, model_id: &str) -> Option<LookupResult> {
        self.lookup_with_provider(model_id, None)
    }

    pub(super) fn with_order(&self, order: SourceOrder) -> Self {
        Self {
            litellm: Arc::clone(&self.litellm),
            openrouter: Arc::clone(&self.openrouter),
            models_dev: Arc::clone(&self.models_dev),
            litellm_keys: Arc::clone(&self.litellm_keys),
            openrouter_keys: Arc::clone(&self.openrouter_keys),
            models_dev_keys: Arc::clone(&self.models_dev_keys),
            order,
            lookup_cache: RwLock::new(HashMap::with_capacity(64)),
        }
    }

    pub fn lookup_with_provider(
        &self,
        model_id: &str,
        provider_id: Option<&str>,
    ) -> Option<LookupResult> {
        let canonical_model_id = model_aliases::canonicalize_model_id(model_id);
        self.lookup_canonical_with_provider(&canonical_model_id, provider_id)
    }

    pub(super) fn lookup_canonical_with_provider(
        &self,
        canonical_model_id: &str,
        provider_id: Option<&str>,
    ) -> Option<LookupResult> {
        let provider_scope = resolved_provider_scope(provider_id, canonical_model_id);
        // Cache only public row selection. Billing overrides precede this lookup,
        // and request size, tier and time still apply to each usage record.
        let key = LookupKey {
            model_id: canonical_model_id.to_owned(),
            provider_scope: provider_scope.map(str::to_owned),
        };
        if let Some(cached) = self
            .lookup_cache
            .read()
            .expect("pricing lookup lock poisoned")
            .get(&key)
        {
            return cached.clone();
        }

        let result = self.lookup_canonical(canonical_model_id, None, provider_scope);
        let mut cache = self
            .lookup_cache
            .write()
            .expect("pricing lookup lock poisoned");
        if cache.len() >= MAX_LOOKUP_CACHE_ENTRIES {
            let evict_count = cache.len() / 4;
            let keys_to_remove: Vec<_> = cache.keys().take(evict_count).cloned().collect();
            for key in keys_to_remove {
                cache.remove(&key);
            }
        }
        cache.insert(key, result.clone());
        result
    }

    pub fn lookup_with_pricing_source(
        &self,
        model_id: &str,
        forced_pricing_source: Option<&str>,
    ) -> Option<LookupResult> {
        self.lookup_with_pricing_source_and_provider(model_id, forced_pricing_source, None)
    }

    pub fn lookup_with_pricing_source_and_provider(
        &self,
        model_id: &str,
        forced_pricing_source: Option<&str>,
        provider_id: Option<&str>,
    ) -> Option<LookupResult> {
        let canonical_model_id = model_aliases::canonicalize_model_id(model_id);
        self.lookup_canonical_with_pricing_source_and_provider(
            &canonical_model_id,
            forced_pricing_source,
            provider_id,
        )
    }

    pub(super) fn lookup_canonical_with_pricing_source_and_provider(
        &self,
        model_id: &str,
        forced_pricing_source: Option<&str>,
        provider_id: Option<&str>,
    ) -> Option<LookupResult> {
        if forced_pricing_source.is_none() {
            return self.lookup_canonical_with_provider(model_id, provider_id);
        }
        let provider_scope = resolved_provider_scope(provider_id, model_id);
        self.lookup_canonical(model_id, forced_pricing_source, provider_scope)
    }

    fn lookup_canonical(
        &self,
        model_id: &str,
        forced_pricing_source: Option<&str>,
        provider_scope: Option<&str>,
    ) -> Option<LookupResult> {
        let model_id = pricing_model_id(model_id);
        let mut result = match forced_pricing_source {
            None => self.lookup_auto(model_id, provider_scope),
            Some(source) if source.eq_ignore_ascii_case("litellm") => lookup_catalog(
                &self.litellm,
                &self.litellm_keys,
                "LiteLLM",
                model_id,
                provider_scope,
            ),
            Some(source) if source.eq_ignore_ascii_case("openrouter") => lookup_catalog(
                &self.openrouter,
                &self.openrouter_keys,
                "OpenRouter",
                model_id,
                provider_scope,
            ),
            Some(source) if source.eq_ignore_ascii_case("models.dev") => lookup_catalog(
                &self.models_dev,
                &self.models_dev_keys,
                "Models.dev",
                model_id,
                provider_scope,
            ),
            Some(_) => None,
        }?;
        super::request_rates::normalize_openai_cache_writes(&mut result, provider_scope);
        Some(result)
    }

    fn lookup_auto(&self, model_id: &str, provider_scope: Option<&str>) -> Option<LookupResult> {
        if model_aliases::is_deepseek_v4_model(model_id) {
            let time_priced = lookup_catalog(
                &self.openrouter,
                &self.openrouter_keys,
                "OpenRouter",
                model_id,
                provider_scope,
            )
            .filter(|result| has_time_period_pricing(&result.pricing));
            if time_priced.is_some() {
                return time_priced;
            }
        }

        if let Some(provider_scope) = provider_scope {
            for source in self.order.sources() {
                let (dataset, keys, label) = self.catalog(*source);
                if let Some(result) =
                    lookup_provider_scoped_exact(dataset, keys, label, model_id, provider_scope)
                {
                    return Some(result);
                }
            }
        }

        for source in self.order.sources() {
            let (dataset, keys, label) = self.catalog(*source);
            if let Some(result) = lookup_unscoped_exact(dataset, keys, label, model_id) {
                return Some(result);
            }
        }

        None
    }

    pub(super) fn prices(&self) -> impl Iterator<Item = &ModelPricing> {
        self.litellm
            .values()
            .chain(self.openrouter.values())
            .chain(self.models_dev.values())
    }

    fn catalog(
        &self,
        source: CatalogSource,
    ) -> (&HashMap<String, ModelPricing>, &[CatalogKey], &'static str) {
        match source {
            CatalogSource::Litellm => (&self.litellm, &self.litellm_keys, "LiteLLM"),
            CatalogSource::Openrouter => (&self.openrouter, &self.openrouter_keys, "OpenRouter"),
            CatalogSource::ModelsDev => (&self.models_dev, &self.models_dev_keys, "Models.dev"),
        }
    }
}

/// These Gemini models dropped the version from their names but kept their price keys.
pub(super) fn pricing_model_id(model_id: &str) -> &str {
    for (name, key) in [
        ("gemini-neon", "gemini-4-neon"),
        ("gemini-hydrogen", "gemini-4-hydrogen"),
        ("gemini-argon", "gemini-4-argon"),
        ("gemini-carbon", "gemini-4-carbon"),
    ] {
        if model_id.eq_ignore_ascii_case(name) {
            return key;
        }
    }
    model_id
}

/// A qualified GPT route names its tariff owner before the first slash.
pub(crate) fn gpt_route_owner<'a>(model: &str, route: &'a str) -> Option<&'a str> {
    let (owner, _) = route.split_once('/')?;
    model
        .get(..4)?
        .eq_ignore_ascii_case("gpt-")
        .then_some(owner)
}

fn sorted_catalog_keys(
    dataset: &HashMap<String, ModelPricing>,
    source: CatalogSource,
) -> Vec<CatalogKey> {
    let mut keys: Vec<CatalogKey> = dataset
        .iter()
        .map(|(raw, pricing)| {
            let model = raw
                .rsplit_once('/')
                .map_or(raw.as_str(), |(_, model)| model);
            let lower = model.to_ascii_lowercase();
            let scope = match (
                source,
                gpt_route_owner(model, raw),
                pricing.litellm_provider.as_deref(),
            ) {
                (CatalogSource::Litellm, Some(owner), _) => CatalogScope::Provider(
                    provider_identity::normalize_provider_for_grouping(owner),
                ),
                _ if raw.contains('/') => CatalogScope::Route,
                (CatalogSource::Litellm, _, Some("openai")) if lower.starts_with("gpt-") => {
                    CatalogScope::Provider("openai".into())
                }
                (CatalogSource::Litellm, _, Some("anthropic")) if lower.starts_with("claude-") => {
                    CatalogScope::Provider("anthropic".into())
                }
                _ => CatalogScope::Unscoped,
            };
            CatalogKey {
                raw: raw.clone(),
                model_id: model_aliases::normalize_claude_catalog_model(model),
                scope,
            }
        })
        .collect();
    keys.sort_by(|left, right| {
        // Within one provider and catalog, prefer its declared native row.
        left.raw
            .contains('/')
            .cmp(&right.raw.contains('/'))
            .then_with(|| {
                left.raw
                    .bytes()
                    .map(|b| b.to_ascii_lowercase())
                    .cmp(right.raw.bytes().map(|b| b.to_ascii_lowercase()))
            })
            .then_with(|| left.raw.cmp(&right.raw))
    });
    keys
}

fn resolved_provider_scope<'a>(provider_id: Option<&'a str>, model_id: &str) -> Option<&'a str> {
    if let Some(observed) = provider_id
        .map(str::trim)
        .filter(|provider| !provider.is_empty() && !provider.eq_ignore_ascii_case("unknown"))
    {
        return Some(gpt_route_owner(model_id, observed).unwrap_or(observed));
    }

    provider_identity::inferred_provider_from_model(model_id)
}

fn lookup_catalog(
    dataset: &HashMap<String, ModelPricing>,
    keys: &[CatalogKey],
    pricing_source: &str,
    model_id: &str,
    provider_scope: Option<&str>,
) -> Option<LookupResult> {
    provider_scope
        .and_then(|provider_scope| {
            lookup_provider_scoped_exact(dataset, keys, pricing_source, model_id, provider_scope)
        })
        .or_else(|| lookup_unscoped_exact(dataset, keys, pricing_source, model_id))
}

fn lookup_provider_scoped_exact(
    dataset: &HashMap<String, ModelPricing>,
    keys: &[CatalogKey],
    pricing_source: &str,
    model_id: &str,
    provider_scope: &str,
) -> Option<LookupResult> {
    keys.iter()
        .filter(|key| {
            key.model_id.eq_ignore_ascii_case(model_id)
                && match &key.scope {
                    CatalogScope::Unscoped => false,
                    CatalogScope::Provider(owner) => {
                        provider_identity::normalize_provider_for_grouping(provider_scope) == *owner
                    }
                    CatalogScope::Route => {
                        provider_identity::matches_provider_hint(&key.raw, Some(provider_scope))
                    }
                }
        })
        .find_map(|key| {
            dataset
                .get(&key.raw)
                .and_then(|pricing| lookup_result_if_usable(pricing, pricing_source, &key.raw))
        })
}

fn lookup_unscoped_exact(
    dataset: &HashMap<String, ModelPricing>,
    keys: &[CatalogKey],
    pricing_source: &str,
    model_id: &str,
) -> Option<LookupResult> {
    keys.iter()
        .filter(|key| {
            matches!(key.scope, CatalogScope::Unscoped)
                && key.model_id.eq_ignore_ascii_case(model_id)
        })
        .find_map(|key| {
            dataset
                .get(&key.raw)
                .and_then(|pricing| lookup_result_if_usable(pricing, pricing_source, &key.raw))
        })
}

fn is_valid_price_value(value: f64) -> bool {
    value.is_finite() && value >= 0.0
}

pub(super) fn has_any_usable_pricing(pricing: &ModelPricing) -> bool {
    ordinary_rates(pricing).any(is_valid_price_value)
}

fn ordinary_rates(pricing: &ModelPricing) -> impl Iterator<Item = f64> + '_ {
    [
        pricing.input_cost_per_token_above_100k_tokens,
        pricing.output_cost_per_token_above_100k_tokens,
        pricing.cache_read_input_token_cost_above_100k_tokens,
        pricing.cache_creation_input_token_cost_above_100k_tokens,
        pricing.cache_creation_input_token_cost_above_1hr_above_100k_tokens,
        pricing.input_cost_per_token,
        pricing.output_cost_per_token,
        pricing.cache_read_input_token_cost,
        pricing.cache_creation_input_token_cost,
        pricing.input_cost_per_token_above_128k_tokens,
        pricing.input_cost_per_token_above_200k_tokens,
        pricing.input_cost_per_token_above_256k_tokens,
        pricing.input_cost_per_token_above_272k_tokens,
        pricing.output_cost_per_token_above_128k_tokens,
        pricing.output_cost_per_token_above_200k_tokens,
        pricing.output_cost_per_token_above_256k_tokens,
        pricing.output_cost_per_token_above_272k_tokens,
        pricing.cache_read_input_token_cost_above_200k_tokens,
        pricing.cache_read_input_token_cost_above_272k_tokens,
        pricing.cache_creation_input_token_cost_above_200k_tokens,
        pricing.cache_creation_input_token_cost_above_1hr,
        pricing.cache_creation_input_token_cost_above_1hr_above_200k_tokens,
    ]
    .into_iter()
    .flatten()
    .chain(
        pricing
            .time_period_prices
            .iter()
            .flatten()
            .flat_map(|period| {
                [
                    period.input_cost_per_token,
                    period.output_cost_per_token,
                    period.cache_read_input_token_cost,
                    period.cache_creation_input_token_cost,
                ]
                .into_iter()
                .flatten()
            }),
    )
}

// Source validation bounds the sum of all non-negative token buckets by
// i64::MAX. Rates partition those buckets, so twice that total leaves ample
// room for rounding in the sum of tier costs. Larger rates are still valid,
// but we must compute each cost to observe possible non-finite rejections.
pub(super) fn costs_always_finite(pricing: &ModelPricing) -> bool {
    all_rates(pricing).all(|rate| (rate * (2.0 * i64::MAX as f64)).is_finite())
}

pub(super) fn all_rates(pricing: &ModelPricing) -> impl Iterator<Item = f64> + '_ {
    let tiers = &pricing.service_tiers;
    ordinary_rates(pricing).chain(
        [
            pricing.cache_creation_input_token_cost_above_272k_tokens,
            tiers.input_cost_per_token_priority,
            tiers.output_cost_per_token_priority,
            tiers.cache_read_input_token_cost_priority,
            tiers.cache_creation_input_token_cost_priority,
            tiers.input_cost_per_token_above_272k_tokens_priority,
            tiers.output_cost_per_token_above_272k_tokens_priority,
            tiers.cache_read_input_token_cost_above_272k_tokens_priority,
            tiers.cache_creation_input_token_cost_above_272k_tokens_priority,
            tiers.input_cost_per_token_flex,
            tiers.output_cost_per_token_flex,
            tiers.cache_read_input_token_cost_flex,
            tiers.cache_creation_input_token_cost_flex,
            tiers.input_cost_per_token_above_272k_tokens_flex,
            tiers.output_cost_per_token_above_272k_tokens_flex,
            tiers.cache_read_input_token_cost_above_272k_tokens_flex,
            tiers.cache_creation_input_token_cost_above_272k_tokens_flex,
        ]
        .into_iter()
        .flatten(),
    )
}

fn has_time_period_pricing(pricing: &ModelPricing) -> bool {
    pricing
        .time_period_prices
        .as_ref()
        .is_some_and(|periods| !periods.is_empty())
}

fn utc_weekday_name(weekday: Weekday) -> &'static str {
    match weekday {
        Weekday::Monday => "monday",
        Weekday::Tuesday => "tuesday",
        Weekday::Wednesday => "wednesday",
        Weekday::Thursday => "thursday",
        Weekday::Friday => "friday",
        Weekday::Saturday => "saturday",
        Weekday::Sunday => "sunday",
    }
}

fn time_period_matches(period: &TimePeriodPrice, timestamp: &jiff::civil::DateTime) -> bool {
    if let Some(days) = period.utc_days.as_ref() {
        let weekday = utc_weekday_name(timestamp.weekday());
        if !days.iter().any(|day| day.eq_ignore_ascii_case(weekday)) {
            return false;
        }
    }

    match (period.utc_start, period.utc_end) {
        (None, None) => true,
        (Some(start), Some(end)) if start < end => {
            let hhmm =
                u32::from(timestamp.hour() as u8) * 100 + u32::from(timestamp.minute() as u8);
            hhmm >= start && hhmm < end
        }
        (Some(start), Some(end)) if start > end => {
            let hhmm =
                u32::from(timestamp.hour() as u8) * 100 + u32::from(timestamp.minute() as u8);
            hhmm >= start || hhmm < end
        }
        _ => false,
    }
}

pub(super) fn effective_pricing_at(
    pricing: &ModelPricing,
    timestamp_ms: Option<i64>,
) -> Result<Cow<'_, ModelPricing>, PricingComputationError> {
    let Some(periods) = pricing.time_period_prices.as_ref() else {
        return Ok(Cow::Borrowed(pricing));
    };
    let Some(timestamp_ms) = timestamp_ms else {
        return Ok(Cow::Borrowed(pricing));
    };
    let timestamp = jiff::Timestamp::from_millisecond(timestamp_ms)
        .ok()
        .ok_or(PricingComputationError::InvalidTimestamp { timestamp_ms })?;

    let mut effective = None;
    for period in periods.iter().filter(|period| {
        time_period_matches(period, &jiff::tz::TimeZone::UTC.to_datetime(timestamp))
    }) {
        let effective = effective.get_or_insert_with(|| pricing.clone());
        if let Some(price) = period.input_cost_per_token {
            effective.input_cost_per_token = Some(price);
        }
        if let Some(price) = period.output_cost_per_token {
            effective.output_cost_per_token = Some(price);
        }
        if let Some(price) = period.cache_read_input_token_cost {
            effective.cache_read_input_token_cost = Some(price);
        }
        if let Some(price) = period.cache_creation_input_token_cost {
            effective.cache_creation_input_token_cost = Some(price);
        }
    }

    Ok(match effective {
        Some(effective) => Cow::Owned(effective),
        None => Cow::Borrowed(pricing),
    })
}

fn lookup_result_if_usable(
    pricing: &ModelPricing,
    pricing_source: &str,
    matched_key: &str,
) -> Option<LookupResult> {
    has_any_usable_pricing(pricing).then(|| LookupResult {
        pricing: pricing.clone(),
        pricing_source: pricing_source.into(),
        matched_key: matched_key.into(),
        billing_provider: None,
    })
}

pub fn compute_cost(
    pricing: &ModelPricing,
    usage: &TokenBreakdown,
) -> Result<f64, PricingComputationError> {
    let safe_price = |price: Option<f64>| {
        price
            .filter(|value| is_valid_price_value(*value))
            .unwrap_or(0.0)
    };
    let tiered_cost = |tokens: f64,
                       base: Option<f64>,
                       tiers: &[(f64, Option<f64>)],
                       component: &'static str|
     -> Result<f64, PricingComputationError> {
        let mut cost = 0.0;
        let mut lower_bound = 0.0;
        let mut active_price = safe_price(base);

        for (threshold, tier_price) in tiers {
            let Some(tier_price) = tier_price.filter(|value| is_valid_price_value(*value)) else {
                continue;
            };

            if !threshold.is_finite() || *threshold <= lower_bound {
                continue;
            }

            if tokens <= *threshold {
                let cost = cost + (tokens - lower_bound).max(0.0) * active_price;
                return finite_cost(cost, component);
            }

            cost += (*threshold - lower_bound) * active_price;
            cost = finite_cost(cost, component)?;
            lower_bound = *threshold;
            active_price = tier_price;
        }

        finite_cost(
            cost + (tokens - lower_bound).max(0.0) * active_price,
            component,
        )
    };

    let input = usage.input.max(0) as f64;
    let output = usage
        .output
        .max(0)
        .checked_add(usage.reasoning.max(0))
        .ok_or(PricingComputationError::OutputReasoningTokenOverflow)? as f64;
    let cache_read = usage.cache_read.max(0) as f64;
    let cache_write_1h = usage.cache_write_1h.max(0).min(usage.cache_write.max(0));
    let cache_write = (usage.cache_write.max(0) - cache_write_1h) as f64;
    let cache_write_1h = cache_write_1h as f64;
    if cache_write_1h > 0.0
        && !pricing
            .cache_creation_input_token_cost_above_1hr
            .is_some_and(is_valid_price_value)
    {
        return Err(PricingComputationError::MissingCacheWrite1hRate);
    }

    let input_cost = tiered_cost(
        input,
        pricing.input_cost_per_token,
        &[
            (
                TIERED_PRICING_THRESHOLD_128K_TOKENS,
                pricing.input_cost_per_token_above_128k_tokens,
            ),
            (
                TIERED_PRICING_THRESHOLD_200K_TOKENS,
                pricing.input_cost_per_token_above_200k_tokens,
            ),
            (
                TIERED_PRICING_THRESHOLD_256K_TOKENS,
                pricing.input_cost_per_token_above_256k_tokens,
            ),
            (
                TIERED_PRICING_THRESHOLD_272K_TOKENS,
                pricing.input_cost_per_token_above_272k_tokens,
            ),
        ],
        "input",
    )?;
    let output_cost = tiered_cost(
        output,
        pricing.output_cost_per_token,
        &[
            (
                TIERED_PRICING_THRESHOLD_128K_TOKENS,
                pricing.output_cost_per_token_above_128k_tokens,
            ),
            (
                TIERED_PRICING_THRESHOLD_200K_TOKENS,
                pricing.output_cost_per_token_above_200k_tokens,
            ),
            (
                TIERED_PRICING_THRESHOLD_256K_TOKENS,
                pricing.output_cost_per_token_above_256k_tokens,
            ),
            (
                TIERED_PRICING_THRESHOLD_272K_TOKENS,
                pricing.output_cost_per_token_above_272k_tokens,
            ),
        ],
        "output",
    )?;
    let cache_read_cost = tiered_cost(
        cache_read,
        pricing.cache_read_input_token_cost,
        &[
            (
                TIERED_PRICING_THRESHOLD_200K_TOKENS,
                pricing.cache_read_input_token_cost_above_200k_tokens,
            ),
            (
                TIERED_PRICING_THRESHOLD_272K_TOKENS,
                pricing.cache_read_input_token_cost_above_272k_tokens,
            ),
        ],
        "cache-read",
    )?;
    let cache_write_cost = tiered_cost(
        cache_write,
        pricing.cache_creation_input_token_cost,
        &[
            (
                TIERED_PRICING_THRESHOLD_200K_TOKENS,
                pricing.cache_creation_input_token_cost_above_200k_tokens,
            ),
            (
                TIERED_PRICING_THRESHOLD_272K_TOKENS,
                pricing.cache_creation_input_token_cost_above_272k_tokens,
            ),
        ],
        "cache-write",
    )?;

    let cache_write_1h_cost = tiered_cost(
        cache_write_1h,
        pricing.cache_creation_input_token_cost_above_1hr,
        &[(
            TIERED_PRICING_THRESHOLD_200K_TOKENS,
            pricing.cache_creation_input_token_cost_above_1hr_above_200k_tokens,
        )],
        "cache-write-1h",
    )?;

    finite_cost(
        input_cost + output_cost + cache_read_cost + cache_write_cost + cache_write_1h_cost,
        "total",
    )
}

fn finite_cost(cost: f64, component: &'static str) -> Result<f64, PricingComputationError> {
    if cost.is_finite() {
        Ok(cost)
    } else {
        Err(PricingComputationError::NonFiniteCost { component })
    }
}

#[cfg(test)]
#[path = "lookup_tests.rs"]
mod tests;
