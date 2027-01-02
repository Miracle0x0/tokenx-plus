pub mod cache;
pub mod custom;
mod http;
pub use http::CatalogFetchError;
pub mod litellm;
pub mod lookup;
pub mod models_dev;
pub mod openrouter;
mod provenance;
mod request_rates;
mod service_tier;
use provenance::CostEstimate;
pub use provenance::{CostProvenance, PriceOrigin};
pub use service_tier::ServiceTierPricing;

use custom::CustomPricing;
use lookup::{compute_cost, LookupResult, PricingLookup};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use crate::{model_aliases, TokenBreakdown};

pub use litellm::{ModelPricing, TimePeriodPrice};
pub use lookup::PricingComputationError;

mod source_order;
pub use source_order::{CatalogSource, SourceOrder};

const CACHED_CATALOG_FILES: [&str; 3] = [
    "pricing-litellm.json",
    "pricing-openrouter.json",
    "pricing-models-dev.json",
];
const MAX_CUSTOM_SNAPSHOT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CATALOG_SNAPSHOT_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct UsagePricingContext<'a> {
    pub timestamp_ms: Option<i64>,
    pub service_tier: Option<&'a str>,
    pub billing_provider: Option<&'a str>,
    pub is_aggregate: bool,
    /// Raw model key and recorded dollars remaining after detail reconciliation.
    pub claude_snapshot_usd: Option<(&'a str, f64)>,
}

pub type PricingDiagnostics = Vec<PricingDiagnostic>;
pub(crate) type PricingDiagnosticSink<'a> = Option<&'a mut PricingDiagnostics>;

/// Machine-readable effect of one pricing diagnostic.
///
/// The message is presentation-only. Availability must be derived exclusively
/// from this kind so wording changes cannot silently alter application state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PricingDiagnosticKind {
    Warning,
    /// Usage-derived failure that must survive catalog-diagnostic rebinding.
    ServiceTierUnavailable,
    /// Usage-derived failure for an observed one-hour cache write.
    CacheWrite1hUnavailable,
    BillingRateUnavailable,
    RequestTierUnavailable,
    CachedFallback,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PricingDiagnostic {
    kind: PricingDiagnosticKind,
    message: String,
}

impl PricingDiagnostic {
    pub fn new(kind: PricingDiagnosticKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn warning(message: impl Into<String>) -> Self {
        Self::new(PricingDiagnosticKind::Warning, message)
    }

    pub fn cached_fallback(message: impl Into<String>) -> Self {
        Self::new(PricingDiagnosticKind::CachedFallback, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(PricingDiagnosticKind::Unavailable, message)
    }

    pub fn kind(&self) -> PricingDiagnosticKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

/// Pricing availability for one usage generation.
///
/// This describes catalog resolution, not usage completeness. Tokens remain
/// authoritative even when pricing is unavailable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PricingStatus {
    /// Pricing is usable without diagnostics.
    #[default]
    Available,
    /// Pricing is usable, but one or more sources are incomplete.
    AvailableWithWarnings,
    /// Online refresh failed and an older on-disk cache was used.
    CachedFallback,
    /// No pricing service could be initialized.
    Unavailable,
}

impl PricingStatus {
    pub fn from_diagnostics(diagnostics: &[PricingDiagnostic]) -> Self {
        if diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind() == PricingDiagnosticKind::Unavailable)
        {
            Self::Unavailable
        } else if diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind() == PricingDiagnosticKind::CachedFallback)
        {
            Self::CachedFallback
        } else if diagnostics.is_empty() {
            Self::Available
        } else {
            Self::AvailableWithWarnings
        }
    }
}

pub(crate) fn emit_warning(sink: &mut PricingDiagnosticSink<'_>, message: String) {
    if let Some(diagnostics) = sink.as_mut() {
        (**diagnostics).push(PricingDiagnostic::warning(message));
    } else {
        eprintln!("{message}");
    }
}

// @keep: documents non-obvious filtering behavior — without this, the next person
// will wonder why github_copilot entries disappear from the pricing data.
/// Provider prefixes in LiteLLM data that use subscription-based pricing ($0.00)
/// and should be excluded from pay-per-token cost estimation.
const EXCLUDED_LITELLM_PREFIXES: &[&str] = &["github_copilot/"];

pub struct PricingService {
    custom: CustomPricing,
    lookup: PricingLookup,
}

type PricingDataset = HashMap<String, ModelPricing>;

struct PublicPricingCatalogs {
    litellm: PricingDataset,
    openrouter: PricingDataset,
    models_dev: PricingDataset,
}

#[derive(Default)]
struct ResolvedPublicPricingCatalogs {
    litellm: Option<PricingDataset>,
    openrouter: Option<PricingDataset>,
    models_dev: Option<PricingDataset>,
}

struct CapturedPublicPricingCatalogs {
    litellm: CatalogSeed,
    openrouter: CatalogSeed,
    models_dev: CatalogSeed,
    reusable_files: Option<[CatalogLease; 3]>,
}

#[derive(Clone, PartialEq, Eq)]
struct PricingFileStamp {
    size: u64,
    modified: std::time::SystemTime,
    identity: crate::input_record_cache::InputFileIdentity,
}

impl PricingFileStamp {
    fn capture(file: &fs::File) -> std::io::Result<Self> {
        let metadata = file.metadata()?;
        #[cfg(unix)]
        let identity = crate::input_record_cache::input_file_identity(&metadata);
        #[cfg(windows)]
        let identity = crate::input_record_cache::input_file_identity_from_open_file(file)?;
        Ok(Self {
            size: metadata.len(),
            modified: metadata.modified()?,
            identity,
        })
    }
}

#[derive(Clone)]
struct CatalogLease {
    path: std::path::PathBuf,
    stamp: PricingFileStamp,
}

impl CatalogLease {
    fn can_reuse(&self) -> bool {
        let current = fs::File::open(&self.path).and_then(|file| PricingFileStamp::capture(&file));
        current.is_ok_and(|stamp| {
            stamp == self.stamp
                && cache::is_fresh_at(stamp.modified, std::time::SystemTime::now()) == Ok(true)
        })
    }
}

enum CatalogSeed {
    Fresh(PricingDataset),
    Stale(PricingDataset),
    Unavailable(PricingDiagnostic),
}

struct CatalogResolution {
    data: Option<PricingDataset>,
    diagnostics: PricingDiagnostics,
}

impl PricingService {
    pub fn new(
        litellm_data: HashMap<String, ModelPricing>,
        openrouter_data: HashMap<String, ModelPricing>,
    ) -> Self {
        Self::new_with_custom(CustomPricing::default(), litellm_data, openrouter_data)
    }

    pub fn new_with_custom(
        custom: CustomPricing,
        litellm_data: HashMap<String, ModelPricing>,
        openrouter_data: HashMap<String, ModelPricing>,
    ) -> Self {
        Self::new_with_custom_and_models_dev(custom, litellm_data, openrouter_data, HashMap::new())
    }

    pub fn new_with_custom_and_models_dev(
        custom: CustomPricing,
        litellm_data: HashMap<String, ModelPricing>,
        openrouter_data: HashMap<String, ModelPricing>,
        models_dev_data: HashMap<String, ModelPricing>,
    ) -> Self {
        Self::new_with_custom_and_order(
            custom,
            litellm_data,
            openrouter_data,
            models_dev_data,
            SourceOrder::default(),
        )
    }

    pub fn new_with_custom_and_order(
        custom: CustomPricing,
        litellm_data: HashMap<String, ModelPricing>,
        openrouter_data: HashMap<String, ModelPricing>,
        models_dev_data: HashMap<String, ModelPricing>,
        order: SourceOrder,
    ) -> Self {
        Self {
            custom,
            lookup: PricingLookup::new_with_models_dev_and_order(
                litellm_data,
                openrouter_data,
                models_dev_data,
                order,
            ),
        }
    }

    pub(crate) fn costs_always_finite(&self) -> bool {
        self.lookup
            .prices()
            .chain(self.custom.entries().map(|(_, price)| price))
            .chain(self.custom.scoped_entries().map(|(_, _, price)| price))
            .all(lookup::costs_always_finite)
    }

    // @keep: the retain logic is non-trivial (lowercase + prefix match); this doc
    // explains *why* these entries are dropped, not just *what* the code does.
    /// Filter out LiteLLM entries from subscription-based providers (e.g. github_copilot/)
    /// whose $0.00 pricing is meaningless for per-token cost estimation.
    fn filter_litellm_data(
        mut data: HashMap<String, ModelPricing>,
    ) -> HashMap<String, ModelPricing> {
        data.retain(|key, _| {
            let lower = key.to_lowercase();
            !EXCLUDED_LITELLM_PREFIXES
                .iter()
                .any(|prefix| lower.starts_with(prefix))
        });
        data
    }

    async fn fetch_public_catalogs(cache_dir: &Path) -> Result<PublicPricingCatalogs, String> {
        let (litellm_result, openrouter_data, models_dev_result) = tokio::join!(
            litellm::fetch(cache_dir),
            openrouter::fetch_all_models(cache_dir),
            models_dev::fetch(cache_dir)
        );

        let litellm_data = litellm_result.map_err(|e| e.to_string())?;
        let litellm_data = Self::filter_litellm_data(litellm_data);
        let models_dev_data = match models_dev_result {
            Ok(data) => data,
            Err(e) => {
                eprintln!("[tokenx] models.dev fetch failed: {}", e);
                HashMap::new()
            }
        };

        Ok(PublicPricingCatalogs {
            litellm: litellm_data,
            openrouter: openrouter_data,
            models_dev: models_dev_data,
        })
    }

    fn from_resolved_datasets(
        custom: CustomPricing,
        litellm_data: Option<HashMap<String, ModelPricing>>,
        openrouter_data: Option<HashMap<String, ModelPricing>>,
        models_dev_data: Option<HashMap<String, ModelPricing>>,
    ) -> Option<Self> {
        if custom.is_empty()
            && litellm_data.is_none()
            && openrouter_data.is_none()
            && models_dev_data.is_none()
        {
            return None;
        }

        Some(Self::new_with_custom_and_models_dev(
            custom,
            Self::filter_litellm_data(litellm_data.unwrap_or_default()),
            openrouter_data.unwrap_or_default(),
            models_dev_data.unwrap_or_default(),
        ))
    }

    /// Fetch a fresh immutable pricing catalog.
    ///
    /// No process-global service is retained: each explicit refresh observes
    /// the current custom-pricing file and the catalogs fetched in that call.
    pub async fn fetch_current_with_order(
        custom_path: &Path,
        cache_dir: &Path,
        order: SourceOrder,
    ) -> Result<Arc<PricingService>, String> {
        Self::fetch_public_catalogs(cache_dir)
            .await
            .map(|catalogs| {
                Arc::new(Self::new_with_custom_and_order(
                    CustomPricing::load_from_path(custom_path),
                    catalogs.litellm,
                    catalogs.openrouter,
                    catalogs.models_dev,
                    order,
                ))
            })
    }

    pub fn lookup_with_pricing_source(
        &self,
        model_id: &str,
        forced_pricing_source: Option<&str>,
    ) -> Option<LookupResult> {
        let model_id = model_aliases::canonicalize_model_id(model_id);
        self.lookup_canonical_with_pricing_source(&model_id, forced_pricing_source)
    }

    /// Look up a final mapped identity without applying default mappings again.
    pub fn lookup_canonical_with_pricing_source(
        &self,
        model_id: &str,
        forced_pricing_source: Option<&str>,
    ) -> Option<LookupResult> {
        self.lookup_canonical_with_billing_provider(model_id, forced_pricing_source, None, None)
    }

    pub fn lookup_with_pricing_source_and_provider(
        &self,
        model_id: &str,
        forced_pricing_source: Option<&str>,
        provider_id: Option<&str>,
    ) -> Option<LookupResult> {
        let canonical_model_id = model_aliases::canonicalize_model_id(model_id);
        self.lookup_canonical_with_billing_provider(
            &canonical_model_id,
            forced_pricing_source,
            provider_id,
            None,
        )
    }

    pub fn lookup_canonical_with_billing_provider(
        &self,
        canonical_model_id: &str,
        forced_pricing_source: Option<&str>,
        provider_id: Option<&str>,
        billing_provider: Option<&str>,
    ) -> Option<LookupResult> {
        match forced_pricing_source {
            Some(pricing_source) if pricing_source.eq_ignore_ascii_case("custom") => {
                return self.lookup_custom(canonical_model_id, billing_provider);
            }
            None => {
                if let Some(result) = self.lookup_custom(canonical_model_id, billing_provider) {
                    return Some(result);
                }
            }
            Some(_) => {}
        }

        self.lookup
            .lookup_canonical_with_pricing_source_and_provider(
                canonical_model_id,
                forced_pricing_source,
                provider_id,
            )
    }

    pub fn calculate_cost(
        &self,
        model_id: &str,
        input: i64,
        output: i64,
        cache_read: i64,
        cache_write: i64,
        reasoning: i64,
    ) -> Result<f64, PricingComputationError> {
        let usage = TokenBreakdown {
            input,
            output,
            cache_read,
            cache_write,
            cache_write_1h: 0,
            reasoning,
        };
        self.calculate_cost_with_provider(model_id, None, &usage)
    }

    pub fn calculate_cost_with_provider(
        &self,
        model_id: &str,
        provider_id: Option<&str>,
        usage: &TokenBreakdown,
    ) -> Result<f64, PricingComputationError> {
        self.calculate_cost_with_provider_and_time(model_id, provider_id, usage, None)
    }

    pub fn calculate_cost_with_provider_and_time(
        &self,
        model_id: &str,
        provider_id: Option<&str>,
        usage: &TokenBreakdown,
        timestamp_ms: Option<i64>,
    ) -> Result<f64, PricingComputationError> {
        let canonical_model_id = model_aliases::canonicalize_model_id(model_id);
        self.calculate_canonical_cost_with_provider_and_time(
            &canonical_model_id,
            provider_id,
            usage,
            UsagePricingContext {
                timestamp_ms,
                ..Default::default()
            },
        )
    }

    pub(crate) fn calculate_canonical_cost_with_provider_and_time(
        &self,
        canonical_model_id: &str,
        provider_id: Option<&str>,
        usage: &TokenBreakdown,
        context: UsagePricingContext<'_>,
    ) -> Result<f64, PricingComputationError> {
        self.estimate_canonical_usage(canonical_model_id, provider_id, usage, context)
            .map(|estimate| estimate.cost)
    }

    pub(crate) fn estimate_canonical_usage(
        &self,
        canonical_model_id: &str,
        provider_id: Option<&str>,
        usage: &TokenBreakdown,
        context: UsagePricingContext<'_>,
    ) -> Result<CostEstimate, PricingComputationError> {
        let Some(result) = self.lookup_canonical_with_billing_provider(
            canonical_model_id,
            None,
            provider_id,
            context.billing_provider,
        ) else {
            if usage.cache_write_1h > 0 {
                return Err(PricingComputationError::MissingCacheWrite1hRate);
            }
            if let Some(tier) = context.service_tier.filter(|tier| *tier != "default") {
                return Err(PricingComputationError::MissingServiceTierRate {
                    tier: tier.to_string(),
                    component: "model",
                });
            }
            return Ok(CostEstimate {
                cost: 0.0,
                origin: None,
                complete: false,
            });
        };
        let pricing = if model_aliases::is_deepseek_v4_model(canonical_model_id) {
            lookup::effective_pricing_at(&result.pricing, context.timestamp_ms)?
        } else {
            std::borrow::Cow::Borrowed(&result.pricing)
        };
        let pricing = service_tier::effective_service_tier(
            &pricing,
            context.service_tier,
            usage,
            context.is_aggregate,
            result.pricing_source == "Models.dev"
                && models_dev::requires_272k_tier(&result.matched_key),
        )?;
        if let Some(provider) = &result.billing_provider {
            for (used, rate, component) in [
                (usage.input > 0, pricing.input_cost_per_token, "input"),
                (
                    usage.output > 0 || usage.reasoning > 0,
                    pricing.output_cost_per_token,
                    "output",
                ),
                (
                    usage.cache_read > 0,
                    pricing.cache_read_input_token_cost,
                    "cache read",
                ),
                (
                    usage.cache_write > usage.cache_write_1h,
                    pricing.cache_creation_input_token_cost,
                    "cache write",
                ),
                (
                    usage.cache_write_1h > 0,
                    pricing.cache_creation_input_token_cost_above_1hr,
                    "one-hour cache write",
                ),
            ] {
                if used && rate.is_none() {
                    return Err(PricingComputationError::MissingBillingRate {
                        provider: provider.clone(),
                        component,
                    });
                }
            }
        }
        let pricing = service_tier::effective_200k_request_rates(
            &pricing,
            service_tier::RequestTier::for_row(&result, provider_id, context.billing_provider),
            usage,
            context.is_aggregate,
        )?;
        let haiku = request_rates::haiku_rates(
            &pricing,
            canonical_model_id,
            &result.pricing_source,
            usage,
            context.is_aggregate,
        );
        if let (Err(PricingComputationError::AmbiguousRequestTier { .. }), Some((key, usd))) =
            (&haiku, context.claude_snapshot_usd)
        {
            if result.pricing_source != "Custom" {
                return Ok(CostEstimate {
                    cost: usd,
                    complete: true,
                    origin: Some(PriceOrigin {
                        source: crate::records::intern::intern("ClaudeCostState"),
                        matched_key: crate::records::intern::intern(key),
                        billing_provider: None,
                        service_tier: None,
                    }),
                });
            }
        }
        let pricing = haiku?;
        Ok(CostEstimate {
            cost: compute_cost(&pricing, usage)?,
            complete: provenance::covers_usage(&pricing, usage),
            origin: Some(PriceOrigin {
                source: crate::records::intern::intern(&result.pricing_source),
                matched_key: crate::records::intern::intern(&result.matched_key),
                billing_provider: result
                    .billing_provider
                    .as_deref()
                    .map(crate::records::intern::intern),
                service_tier: context.service_tier.map(crate::records::intern::intern),
            }),
        })
    }

    fn lookup_custom(
        &self,
        model_id: &str,
        billing_provider: Option<&str>,
    ) -> Option<LookupResult> {
        self.custom
            .lookup_with_billing_provider(lookup::pricing_model_id(model_id), billing_provider)
            .map(|result| LookupResult {
                pricing: result.pricing.clone(),
                pricing_source: "Custom".into(),
                matched_key: result.matched_key.to_string(),
                billing_provider: result.billing_provider.map(str::to_owned),
            })
    }
}

/// One immutable pricing authority resolved by the application composition root.
///
/// The serializable [`crate::PricingContext`] is the generation/cache identity;
/// the service and diagnostics are the matching runtime state reused by every
/// build and refresh started from that command snapshot.
#[derive(Clone)]
pub struct ResolvedPricingSnapshot {
    context: crate::PricingContext,
    service: Option<Arc<PricingService>>,
    diagnostics: PricingDiagnostics,
    custom: ResolvedCustomPricing,
    reusable_files: Option<[CatalogLease; 3]>,
}

#[derive(Clone)]
struct ResolvedCustomPricing {
    fingerprint: String,
    pricing: CustomPricing,
    diagnostics: PricingDiagnostics,
}

impl std::fmt::Debug for ResolvedPricingSnapshot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResolvedPricingSnapshot")
            .field("context", &self.context)
            .field("available", &self.service.is_some())
            .field("diagnostics", &self.diagnostics)
            .finish()
    }
}

impl ResolvedPricingSnapshot {
    /// Bind explicit identity and runtime pricing state without environment I/O.
    pub fn explicit(
        context: crate::PricingContext,
        service: Option<Arc<PricingService>>,
        mut diagnostics: PricingDiagnostics,
    ) -> Self {
        let custom = ResolvedCustomPricing {
            fingerprint: context.custom_pricing_fingerprint().to_owned(),
            pricing: service
                .as_deref()
                .map(|service| service.custom.clone())
                .unwrap_or_default(),
            diagnostics: PricingDiagnostics::new(),
        };
        if service.is_none()
            && !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.kind() == PricingDiagnosticKind::Unavailable)
        {
            diagnostics.push(PricingDiagnostic::unavailable(
                "[tokenx] pricing unavailable: no explicit pricing service",
            ));
        }
        Self {
            context,
            service,
            diagnostics,
            custom,
            reusable_files: None,
        }
    }

    /// Resolve one coherent local pricing snapshot without network I/O.
    ///
    /// Each bounded file is captured once; identity and parsing derive from the
    /// same owned bytes. Missing, invalid, or oversized pricing inputs become
    /// diagnostics and never prevent local usage acquisition.
    pub fn resolve_from(custom_path: &Path, cache_dir: &Path) -> Self {
        let custom_file = CapturedPricingFile::read(custom_path, MAX_CUSTOM_SNAPSHOT_BYTES);
        let custom = Self::resolve_custom(custom_path, custom_file);
        let captured = CapturedPublicPricingCatalogs::read(cache_dir);
        let reusable_files = captured.reusable_files.clone();
        let (catalogs, diagnostics) = captured.into_local();
        let mut snapshot = Self::from_parts(custom, catalogs, diagnostics);
        snapshot.reusable_files = reusable_files;
        snapshot
    }

    /// Resolve public catalogs, then freeze one coherent pricing snapshot.
    ///
    /// Fresh caches are reused without network I/O. Missing or stale sources
    /// refresh independently; fetched data remains authoritative for this
    /// command even when persistence fails, while a failed source refresh may
    /// reuse its captured stale catalog.
    pub async fn resolve_with_refresh(custom_path: &Path, cache_dir: &Path) -> Self {
        let custom_file = CapturedPricingFile::read(custom_path, MAX_CUSTOM_SNAPSHOT_BYTES);
        let custom = Self::resolve_custom(custom_path, custom_file);
        let (catalogs, diagnostics) = CapturedPublicPricingCatalogs::read(cache_dir)
            .refresh(cache_dir)
            .await;
        Self::from_parts(custom, catalogs, diagnostics)
    }

    /// Refresh public catalogs while retaining the captured custom authority.
    pub async fn refresh_public_catalogs(&self, cache_dir: &Path) -> Self {
        if self.reusable_files.as_ref().is_some_and(|files| {
            files
                .iter()
                .all(|file| file.path.parent() == Some(cache_dir) && file.can_reuse())
        }) {
            return self.clone();
        }
        let (catalogs, diagnostics) = CapturedPublicPricingCatalogs::read(cache_dir)
            .refresh(cache_dir)
            .await;
        Self::from_parts(self.custom.clone(), catalogs, diagnostics)
            .with_source_order(self.context.source_order())
    }

    /// Rebind catalog priority without file or network I/O. Catalog storage is
    /// shared; lookup results are scoped to the new immutable pricing service.
    pub fn with_source_order(&self, order: SourceOrder) -> Self {
        Self {
            context: self.context.clone().with_source_order(order),
            service: self.service.as_ref().map(|service| {
                Arc::new(PricingService {
                    custom: service.custom.clone(),
                    lookup: service.lookup.with_order(order),
                })
            }),
            diagnostics: self.diagnostics.clone(),
            custom: self.custom.clone(),
            reusable_files: self.reusable_files.clone(),
        }
    }

    fn resolve_custom(
        custom_path: &Path,
        custom_file: CapturedPricingFile,
    ) -> ResolvedCustomPricing {
        let fingerprint = custom_file.fingerprint(b"tokenx-custom-pricing-v1\0");
        let mut diagnostics = PricingDiagnostics::new();
        let pricing = match custom_file.content(custom_path, "custom pricing", &mut diagnostics) {
            Some(bytes) => CustomPricing::load_from_bytes_with_diagnostics(
                bytes,
                custom_path,
                &mut diagnostics,
            ),
            None => CustomPricing::default(),
        };
        ResolvedCustomPricing {
            fingerprint,
            pricing,
            diagnostics,
        }
    }

    fn from_parts(
        custom: ResolvedCustomPricing,
        catalogs: ResolvedPublicPricingCatalogs,
        mut diagnostics: PricingDiagnostics,
    ) -> Self {
        let catalog_fingerprint = catalogs.fingerprint();
        diagnostics.extend(custom.diagnostics.iter().cloned());
        let service = PricingService::from_resolved_datasets(
            custom.pricing.clone(),
            catalogs.litellm,
            catalogs.openrouter,
            catalogs.models_dev,
        )
        .map(Arc::new);
        if service.is_none() {
            diagnostics.push(PricingDiagnostic::unavailable(
                "[tokenx] pricing unavailable: no local pricing snapshot",
            ));
        }
        Self {
            context: crate::PricingContext::explicit_with_catalog(
                custom.fingerprint.clone(),
                catalog_fingerprint,
            ),
            service,
            diagnostics,
            custom,
            reusable_files: None,
        }
    }

    pub fn context(&self) -> &crate::PricingContext {
        &self.context
    }

    pub fn service(&self) -> Option<&PricingService> {
        self.service.as_deref()
    }

    pub fn diagnostics(&self) -> &[PricingDiagnostic] {
        &self.diagnostics
    }

    pub(crate) fn cloned_runtime_parts(&self) -> (Option<Arc<PricingService>>, PricingDiagnostics) {
        (self.service.clone(), self.diagnostics.clone())
    }
}

enum CapturedPricingFile {
    Missing,
    Content {
        bytes: Vec<u8>,
        stamp: PricingFileStamp,
    },
    Rejected {
        identity: String,
        reason: String,
    },
}

impl CapturedPublicPricingCatalogs {
    fn read(cache_dir: &Path) -> Self {
        let litellm_path = cache_dir.join(CACHED_CATALOG_FILES[0]);
        let openrouter_path = cache_dir.join(CACHED_CATALOG_FILES[1]);
        let models_dev_path = cache_dir.join(CACHED_CATALOG_FILES[2]);
        // There are exactly three catalogs. Use the caller and two scoped
        // readers without starting a process-wide Rayon pool on cache hits.
        let (litellm, openrouter, models_dev) = std::thread::scope(|scope| {
            let capture = |path: &Path, label: &str| {
                capture_catalog_seed(
                    CapturedPricingFile::read(path, MAX_CATALOG_SNAPSHOT_BYTES),
                    path,
                    label,
                )
            };
            let openrouter = scope.spawn(move || capture(&openrouter_path, "OpenRouter"));
            let models_dev = scope.spawn(move || capture(&models_dev_path, "models.dev"));
            let (seed, reusable) = capture(&litellm_path, "LiteLLM");
            (
                (seed.map(PricingService::filter_litellm_data), reusable),
                openrouter
                    .join()
                    .expect("OpenRouter catalog reader panicked"),
                models_dev
                    .join()
                    .expect("models.dev catalog reader panicked"),
            )
        });
        let reusable_files = match (litellm.1, openrouter.1, models_dev.1) {
            (Some(a), Some(b), Some(c)) => Some([a, b, c]),
            _ => None,
        };
        Self {
            litellm: litellm.0,
            openrouter: openrouter.0,
            models_dev: models_dev.0,
            reusable_files,
        }
    }

    fn into_local(self) -> (ResolvedPublicPricingCatalogs, PricingDiagnostics) {
        ResolvedPublicPricingCatalogs::from_resolutions(
            self.litellm.into_local(),
            self.openrouter.into_local(),
            self.models_dev.into_local(),
        )
    }

    async fn refresh(
        self,
        cache_dir: &Path,
    ) -> (ResolvedPublicPricingCatalogs, PricingDiagnostics) {
        let (litellm, openrouter, models_dev) = tokio::join!(
            resolve_litellm_catalog(self.litellm, cache_dir),
            resolve_openrouter_catalog(self.openrouter, cache_dir),
            resolve_models_dev_catalog(self.models_dev, cache_dir),
        );
        ResolvedPublicPricingCatalogs::from_resolutions(litellm, openrouter, models_dev)
    }
}

impl CatalogSeed {
    fn require_refresh(self) -> Self {
        match self {
            Self::Fresh(data) => Self::Stale(data),
            seed => seed,
        }
    }

    fn map(self, transform: fn(PricingDataset) -> PricingDataset) -> Self {
        match self {
            Self::Fresh(data) => Self::Fresh(transform(data)),
            Self::Stale(data) => Self::Stale(transform(data)),
            Self::Unavailable(diagnostic) => Self::Unavailable(diagnostic),
        }
    }

    fn into_local(self) -> CatalogResolution {
        match self {
            Self::Fresh(data) | Self::Stale(data) => CatalogResolution {
                data: Some(data),
                diagnostics: PricingDiagnostics::new(),
            },
            Self::Unavailable(diagnostic) => CatalogResolution {
                data: None,
                diagnostics: vec![diagnostic],
            },
        }
    }
}

/// Explicitly refresh every public catalog, even when its current cache is fresh.
/// Each source retains its existing atomic publication and diagnostic behavior.
pub async fn refresh_catalog_cache(cache_dir: &Path) -> PricingDiagnostics {
    let captured = CapturedPublicPricingCatalogs::read(cache_dir);
    let (litellm, openrouter, models_dev) = tokio::join!(
        resolve_litellm_catalog(captured.litellm.require_refresh(), cache_dir),
        resolve_openrouter_catalog(captured.openrouter.require_refresh(), cache_dir),
        resolve_models_dev_catalog(captured.models_dev.require_refresh(), cache_dir),
    );
    ResolvedPublicPricingCatalogs::from_resolutions(litellm, openrouter, models_dev).1
}

impl CatalogResolution {
    fn available(data: PricingDataset) -> Self {
        Self {
            data: Some(data),
            diagnostics: PricingDiagnostics::new(),
        }
    }

    fn after_refresh(
        label: &str,
        seed: CatalogSeed,
        refreshed: Result<PricingDataset, String>,
        mut diagnostics: PricingDiagnostics,
    ) -> Self {
        match refreshed {
            Ok(data) => Self {
                data: Some(data),
                diagnostics,
            },
            Err(error) => match seed {
                CatalogSeed::Stale(data) => {
                    diagnostics.push(PricingDiagnostic::cached_fallback(format!(
                        "[tokenx] {label} pricing refresh failed; using cached pricing: {error}"
                    )));
                    Self {
                        data: Some(data),
                        diagnostics,
                    }
                }
                CatalogSeed::Unavailable(cache_diagnostic) => {
                    diagnostics.push(cache_diagnostic);
                    diagnostics.push(PricingDiagnostic::warning(format!(
                        "[tokenx] {label} pricing refresh failed; no cached catalog is available: {error}"
                    )));
                    Self {
                        data: None,
                        diagnostics,
                    }
                }
                CatalogSeed::Fresh(_) => {
                    unreachable!("fresh pricing catalogs are never refreshed")
                }
            },
        }
    }
}

impl ResolvedPublicPricingCatalogs {
    fn from_resolutions(
        litellm: CatalogResolution,
        openrouter: CatalogResolution,
        models_dev: CatalogResolution,
    ) -> (Self, PricingDiagnostics) {
        let mut diagnostics = litellm.diagnostics;
        diagnostics.extend(openrouter.diagnostics);
        diagnostics.extend(models_dev.diagnostics);
        (
            Self {
                litellm: litellm.data,
                openrouter: openrouter.data,
                models_dev: models_dev.data,
            },
            diagnostics,
        )
    }

    fn fingerprint(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(b"tokenx-pricing-catalog-data-v7\0");
        update_catalog_digest(&mut digest, CACHED_CATALOG_FILES[0], self.litellm.as_ref());
        update_catalog_digest(
            &mut digest,
            CACHED_CATALOG_FILES[1],
            self.openrouter.as_ref(),
        );
        update_catalog_digest(
            &mut digest,
            CACHED_CATALOG_FILES[2],
            self.models_dev.as_ref(),
        );
        finish_pricing_fingerprint(digest)
    }
}

async fn resolve_litellm_catalog(seed: CatalogSeed, cache_dir: &Path) -> CatalogResolution {
    match seed {
        CatalogSeed::Fresh(data) => CatalogResolution::available(data),
        seed => {
            let mut diagnostics = PricingDiagnostics::new();
            let refreshed = litellm::CATALOG
                .refresh(cache_dir, &mut diagnostics)
                .await
                .map(PricingService::filter_litellm_data);
            CatalogResolution::after_refresh("LiteLLM", seed, refreshed, diagnostics)
        }
    }
}

async fn resolve_openrouter_catalog(seed: CatalogSeed, cache_dir: &Path) -> CatalogResolution {
    match seed {
        CatalogSeed::Fresh(data) => CatalogResolution::available(data),
        seed => {
            let mut diagnostics = PricingDiagnostics::new();
            let refreshed = openrouter::refresh_with_diagnostics(cache_dir, &mut diagnostics).await;
            CatalogResolution::after_refresh("OpenRouter", seed, refreshed, diagnostics)
        }
    }
}

async fn resolve_models_dev_catalog(seed: CatalogSeed, cache_dir: &Path) -> CatalogResolution {
    match seed {
        CatalogSeed::Fresh(data) => CatalogResolution::available(data),
        seed => {
            let mut diagnostics = PricingDiagnostics::new();
            let refreshed = models_dev::CATALOG
                .refresh(cache_dir, &mut diagnostics)
                .await;
            CatalogResolution::after_refresh("models.dev", seed, refreshed, diagnostics)
        }
    }
}

fn capture_catalog_seed(
    file: CapturedPricingFile,
    path: &Path,
    label: &str,
) -> (CatalogSeed, Option<CatalogLease>) {
    let mut reusable = None;
    let seed = match file {
        CapturedPricingFile::Missing => {
            CatalogSeed::Unavailable(PricingDiagnostic::warning(format!(
                "[tokenx] {label} pricing cache missing at {}",
                path.display(),
            )))
        }
        CapturedPricingFile::Rejected { reason, .. } => {
            CatalogSeed::Unavailable(PricingDiagnostic::warning(format!(
                "[tokenx] {label} pricing cache ignored at {}: {reason}",
                path.display(),
            )))
        }
        CapturedPricingFile::Content { bytes, stamp } => {
            match cache::parse_cache(&bytes, stamp.modified) {
                Ok(cache::ParsedCache::Fresh(data)) => {
                    reusable = Some(CatalogLease {
                        path: path.to_path_buf(),
                        stamp,
                    });
                    CatalogSeed::Fresh(data)
                }
                Ok(cache::ParsedCache::Stale(data)) => CatalogSeed::Stale(data),
                Err(error) => CatalogSeed::Unavailable(PricingDiagnostic::warning(format!(
                    "[tokenx] {label} pricing cache ignored at {}: {error}",
                    path.display(),
                ))),
            }
        }
    };
    (seed, reusable)
}

fn update_catalog_digest(digest: &mut Sha256, filename: &str, catalog: Option<&PricingDataset>) {
    digest.update((filename.len() as u64).to_be_bytes());
    digest.update(filename.as_bytes());
    let Some(catalog) = catalog else {
        digest.update(b"missing\0");
        return;
    };
    digest.update(b"present\0");
    let mut entries: Vec<_> = catalog.iter().collect();
    entries.sort_unstable_by_key(|(model_id, _)| *model_id);
    digest.update((entries.len() as u64).to_be_bytes());
    for (model_id, pricing) in entries {
        digest.update((model_id.len() as u64).to_be_bytes());
        digest.update(model_id.as_bytes());
        let pricing = serde_json::to_vec(pricing)
            .expect("public pricing models must serialize to canonical JSON");
        digest.update((pricing.len() as u64).to_be_bytes());
        digest.update(pricing);
    }
}

impl CapturedPricingFile {
    fn read(path: &Path, max_bytes: u64) -> Self {
        let mut file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::Missing,
            Err(error) => {
                return Self::Rejected {
                    identity: format!("open-error:{:?}", error.kind()),
                    reason: format!("failed to open file: {error}"),
                };
            }
        };
        let metadata = match PricingFileStamp::capture(&file) {
            Ok(metadata) => metadata,
            Err(error) => {
                return Self::Rejected {
                    identity: format!("metadata-error:{:?}", error.kind()),
                    reason: format!("failed to inspect opened file: {error}"),
                };
            }
        };
        if metadata.size > max_bytes {
            return Self::Rejected {
                identity: "too-large".to_string(),
                reason: format!(
                    "file is too large ({} bytes; max {} bytes)",
                    metadata.size, max_bytes
                ),
            };
        }
        let mut bytes = Vec::with_capacity(
            usize::try_from(metadata.size)
                .unwrap_or(usize::MAX)
                .min(max_bytes as usize),
        );
        let mut bounded = (&mut file).take(max_bytes.saturating_add(1));
        if let Err(error) = bounded.read_to_end(&mut bytes) {
            return Self::Rejected {
                identity: format!("read-error:{:?}", error.kind()),
                reason: format!("failed to read opened file: {error}"),
            };
        }
        if bytes.len() as u64 > max_bytes {
            return Self::Rejected {
                identity: "grew-too-large".to_string(),
                reason: format!(
                    "file grew beyond the maximum while being read ({max_bytes} bytes)"
                ),
            };
        }
        Self::Content {
            bytes,
            stamp: metadata,
        }
    }

    fn fingerprint(&self, domain: &[u8]) -> String {
        let mut digest = Sha256::new();
        digest.update(domain);
        match self {
            Self::Missing => digest.update(b"missing\0"),
            Self::Content { bytes, .. } => {
                digest.update(b"content\0");
                digest.update(bytes);
            }
            Self::Rejected { identity, .. } => {
                digest.update(b"rejected\0");
                digest.update(identity.as_bytes());
            }
        }
        finish_pricing_fingerprint(digest)
    }

    fn content<'a>(
        &'a self,
        path: &Path,
        label: &str,
        diagnostics: &mut PricingDiagnostics,
    ) -> Option<&'a [u8]> {
        match self {
            Self::Content { bytes, .. } => Some(bytes),
            Self::Missing => None,
            Self::Rejected { reason, .. } => {
                diagnostics.push(PricingDiagnostic::warning(format!(
                    "[tokenx] {label} ignored at {}: {reason}",
                    path.display()
                )));
                None
            }
        }
    }
}

fn finish_pricing_fingerprint(digest: Sha256) -> String {
    digest
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut output, byte| {
            use std::fmt::Write;
            write!(output, "{byte:02x}").expect("writing to a String cannot fail");
            output
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_model_preserves_incomplete_estimates_and_required_rate_errors() {
        let service = PricingService::new(HashMap::new(), HashMap::new());
        let usage = TokenBreakdown {
            input: 10,
            ..Default::default()
        };
        for service_tier in [None, Some("default")] {
            let estimate = service
                .estimate_canonical_usage(
                    "unpriced-model",
                    None,
                    &usage,
                    UsagePricingContext {
                        service_tier,
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_eq!(estimate.cost, 0.0);
            assert!(estimate.origin.is_none());
            assert!(!estimate.complete);
        }
        for tier in ["priority", "flex", "unrecognized"] {
            assert!(matches!(
                service.estimate_canonical_usage(
                    "unpriced-model",
                    None,
                    &usage,
                    UsagePricingContext {
                        service_tier: Some(tier),
                        ..Default::default()
                    },
                ),
                Err(PricingComputationError::MissingServiceTierRate {
                    tier: actual,
                    component: "model",
                }) if actual == tier
            ));
        }
        assert!(matches!(
            service.estimate_canonical_usage(
                "unpriced-model",
                None,
                &TokenBreakdown {
                    cache_write: 1,
                    cache_write_1h: 1,
                    ..usage
                },
                UsagePricingContext {
                    service_tier: Some("priority"),
                    ..Default::default()
                },
            ),
            Err(PricingComputationError::MissingCacheWrite1hRate)
        ));
    }

    #[test]
    fn pricing_status_classifies_resolution_diagnostics() {
        assert_eq!(
            PricingStatus::from_diagnostics(&[]),
            PricingStatus::Available
        );
        assert_eq!(
            PricingStatus::from_diagnostics(&[PricingDiagnostic::warning(
                "wording says pricing unavailable and cached fallback"
            )]),
            PricingStatus::AvailableWithWarnings
        );
        assert_eq!(
            PricingStatus::from_diagnostics(&[
                PricingDiagnostic::cached_fallback("network error",)
            ]),
            PricingStatus::CachedFallback
        );
        assert_eq!(
            PricingStatus::from_diagnostics(&[
                PricingDiagnostic::cached_fallback("stale cache"),
                PricingDiagnostic::unavailable("no pricing source"),
            ]),
            PricingStatus::Unavailable
        );
    }

    #[test]
    fn custom_only_snapshot_reports_missing_public_catalogs() {
        let temp = tempfile::TempDir::new().unwrap();
        let custom_path = temp.path().join("custom-pricing.json");
        std::fs::write(
            &custom_path,
            r#"{"models":{"snapshot-model":{"input_cost_per_token":0.000001}}}"#,
        )
        .unwrap();
        let cache_dir = temp.path().join("cache");

        let snapshot = ResolvedPricingSnapshot::resolve_from(&custom_path, &cache_dir);

        assert!(snapshot.service().is_some());
        assert_eq!(
            PricingStatus::from_diagnostics(snapshot.diagnostics()),
            PricingStatus::AvailableWithWarnings
        );
        assert_eq!(
            snapshot
                .diagnostics()
                .iter()
                .filter(|diagnostic| diagnostic.message().contains("pricing cache missing"))
                .count(),
            CACHED_CATALOG_FILES.len()
        );
    }

    #[tokio::test]
    async fn refresh_binds_one_complete_snapshot_from_fresh_catalogs() {
        let temp = tempfile::TempDir::new().unwrap();
        let custom_path = temp.path().join("custom-pricing.json");
        let cache_dir = temp.path().join("cache");
        let litellm = HashMap::from([(
            "snapshot-model".to_string(),
            model_pricing(0.000001, 0.000002),
        )]);
        let empty = HashMap::<String, ModelPricing>::new();
        cache::save_cache(&cache_dir, CACHED_CATALOG_FILES[0], &litellm).unwrap();
        cache::save_cache(&cache_dir, CACHED_CATALOG_FILES[1], &empty).unwrap();
        cache::save_cache(&cache_dir, CACHED_CATALOG_FILES[2], &empty).unwrap();

        let snapshot =
            ResolvedPricingSnapshot::resolve_with_refresh(&custom_path, &cache_dir).await;
        let usage = TokenBreakdown {
            input: 1_000_000,
            ..TokenBreakdown::default()
        };

        assert_eq!(
            PricingStatus::from_diagnostics(snapshot.diagnostics()),
            PricingStatus::Available
        );
        assert_eq!(
            snapshot
                .service()
                .unwrap()
                .calculate_cost_with_provider("snapshot-model", None, &usage)
                .unwrap(),
            1.0
        );
    }

    #[test]
    fn fetched_catalog_remains_authoritative_when_persistence_warns() {
        let temp = tempfile::TempDir::new().unwrap();
        let custom_path = temp.path().join("custom-pricing.json");
        let fetched = HashMap::from([(
            "snapshot-model".to_string(),
            model_pricing(0.000001, 0.000002),
        )]);
        let resolution = CatalogResolution::after_refresh(
            "LiteLLM",
            CatalogSeed::Unavailable(PricingDiagnostic::warning("cache was missing")),
            Ok(fetched),
            vec![PricingDiagnostic::warning(
                "failed to persist refreshed catalog",
            )],
        );
        let snapshot = ResolvedPricingSnapshot::from_parts(
            ResolvedPricingSnapshot::resolve_custom(&custom_path, CapturedPricingFile::Missing),
            ResolvedPublicPricingCatalogs {
                litellm: resolution.data,
                openrouter: Some(HashMap::new()),
                models_dev: Some(HashMap::new()),
            },
            resolution.diagnostics,
        );
        let usage = TokenBreakdown {
            input: 1_000_000,
            ..TokenBreakdown::default()
        };

        assert_eq!(
            PricingStatus::from_diagnostics(snapshot.diagnostics()),
            PricingStatus::AvailableWithWarnings
        );
        assert!(!snapshot
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.message() == "cache was missing"));
        assert_eq!(
            snapshot
                .service()
                .unwrap()
                .calculate_cost_with_provider("snapshot-model", None, &usage)
                .unwrap(),
            1.0
        );
    }

    #[test]
    fn failed_source_refresh_uses_stale_catalog_with_typed_fallback() {
        let temp = tempfile::TempDir::new().unwrap();
        let custom_path = temp.path().join("custom-pricing.json");
        let stale = HashMap::from([(
            "snapshot-model".to_string(),
            model_pricing(0.000001, 0.000002),
        )]);
        let resolution = CatalogResolution::after_refresh(
            "OpenRouter",
            CatalogSeed::Stale(stale),
            Err("network unavailable".to_string()),
            PricingDiagnostics::new(),
        );
        let snapshot = ResolvedPricingSnapshot::from_parts(
            ResolvedPricingSnapshot::resolve_custom(&custom_path, CapturedPricingFile::Missing),
            ResolvedPublicPricingCatalogs {
                litellm: Some(HashMap::new()),
                openrouter: resolution.data,
                models_dev: Some(HashMap::new()),
            },
            resolution.diagnostics,
        );

        assert_eq!(
            PricingStatus::from_diagnostics(snapshot.diagnostics()),
            PricingStatus::CachedFallback
        );
        assert!(snapshot.diagnostics().iter().any(|diagnostic| {
            diagnostic.kind() == PricingDiagnosticKind::CachedFallback
                && diagnostic.message().contains("OpenRouter")
        }));
    }

    #[test]
    fn service_tier_pricing_respects_custom_authority_and_catalog_order() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("custom-pricing.json");
        let public: ModelPricing = serde_json::from_value(serde_json::json!({
            "input_cost_per_token": 1.0, "input_cost_per_token_priority": 3.0
        }))
        .unwrap();
        let usage = TokenBreakdown {
            input: 10,
            ..Default::default()
        };
        let cost = |service: &PricingService| {
            service.calculate_canonical_cost_with_provider_and_time(
                "gpt-5.6-sol",
                Some("openai"),
                &usage,
                UsagePricingContext {
                    service_tier: Some("priority"),
                    ..Default::default()
                },
            )
        };
        for tier_price in [Some(7.0), None] {
            let mut row = serde_json::json!({"input_cost_per_token": 2.0});
            if let Some(price) = tier_price {
                row["input_cost_per_token_priority"] = price.into();
            }
            std::fs::write(
                &path,
                serde_json::json!({"models":{"gpt-5.6-sol":row}}).to_string(),
            )
            .unwrap();
            let service = PricingService::new_with_custom(
                CustomPricing::load_from_path(&path),
                HashMap::from([("gpt-5.6-sol".into(), public.clone())]),
                HashMap::new(),
            );
            if tier_price.is_some() {
                assert_eq!(cost(&service).unwrap(), 70.0);
            } else {
                assert!(matches!(
                    cost(&service),
                    Err(PricingComputationError::MissingServiceTierRate { .. })
                ));
            }
        }
        // The selected source's base-only row cannot borrow another source's tier price.
        let mut order = SourceOrder::default();
        order.swap(0, 1);
        let service = PricingService::new_with_custom_and_order(
            CustomPricing::default(),
            HashMap::from([("openai/gpt-5.6-sol".into(), public)]),
            HashMap::from([("openai/gpt-5.6-sol".into(), model_pricing(2.0, 4.0))]),
            HashMap::new(),
            order,
        );
        assert!(matches!(
            cost(&service),
            Err(PricingComputationError::MissingServiceTierRate { .. })
        ));
    }

    #[test]
    fn one_hour_cache_pricing_respects_custom_authority() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("custom-pricing.json");
        let usage = TokenBreakdown {
            cache_write: 100_000,
            cache_write_1h: 100_000,
            ..Default::default()
        };
        for hourly in [None, Some(7e-5)] {
            let mut row = serde_json::json!({"input_cost_per_token": 1e-5});
            if let Some(hourly) = hourly {
                row["cache_creation_input_token_cost_above_1hr"] = hourly.into();
            }
            std::fs::write(
                &path,
                serde_json::json!({"models": {"claude-sonnet-4.6": row}}).to_string(),
            )
            .unwrap();
            let service = PricingService::new_with_custom(
                CustomPricing::load_from_path(&path),
                HashMap::from([(
                    "claude-sonnet-4.6".into(),
                    ModelPricing {
                        cache_creation_input_token_cost_above_1hr: Some(2e-5),
                        ..Default::default()
                    },
                )]),
                HashMap::new(),
            );
            let cost = service.calculate_cost_with_provider(
                "claude-sonnet-4.6",
                Some("anthropic"),
                &usage,
            );
            if let Some(hourly) = hourly {
                assert_eq!(cost.unwrap(), 100_000.0 * hourly);
            } else {
                assert_eq!(cost, Err(PricingComputationError::MissingCacheWrite1hRate));
            }
        }
    }

    #[test]
    fn catalog_identity_ignores_cache_timestamp_for_identical_data() {
        let temp = tempfile::TempDir::new().unwrap();
        let custom_path = temp.path().join("custom-pricing.json");
        let cache_dir = temp.path().join("cache");
        std::fs::create_dir_all(&cache_dir).unwrap();
        let data = HashMap::from([(
            "snapshot-model".to_string(),
            model_pricing(0.000001, 0.000002),
        )]);
        let cache_path = cache_dir.join(CACHED_CATALOG_FILES[0]);
        std::fs::write(
            &cache_path,
            serde_json::to_vec(&cache::CachedData {
                version: cache::CACHE_FORMAT_VERSION,
                data: &data,
            })
            .unwrap(),
        )
        .unwrap();
        let first = ResolvedPricingSnapshot::resolve_from(&custom_path, &cache_dir);
        std::fs::write(
            &cache_path,
            serde_json::to_vec(&cache::CachedData {
                version: cache::CACHE_FORMAT_VERSION,
                data: &data,
            })
            .unwrap(),
        )
        .unwrap();
        let second = ResolvedPricingSnapshot::resolve_from(&custom_path, &cache_dir);

        assert_eq!(first.context(), second.context());
    }

    #[test]
    fn catalog_identity_tracks_time_period_prices() {
        let base = model_pricing(0.000001, 0.000002);
        let mut timed = base.clone();
        timed.time_period_prices = Some(vec![TimePeriodPrice {
            utc_days: Some(vec!["monday".into()]),
            utc_start: Some(0),
            utc_end: Some(100),
            input_cost_per_token: Some(0.0000005),
            ..Default::default()
        }]);
        let catalogs = |pricing| ResolvedPublicPricingCatalogs {
            litellm: Some(HashMap::new()),
            openrouter: Some(HashMap::from([(
                "deepseek/deepseek-v4-flash".into(),
                pricing,
            )])),
            models_dev: Some(HashMap::new()),
        };

        assert_ne!(catalogs(base).fingerprint(), catalogs(timed).fingerprint());
    }

    #[test]
    fn captured_file_identity_tracks_content_and_normalizes_oversized_inputs() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("pricing.json");
        let domain = b"test-pricing-v1\0";
        let missing = CapturedPricingFile::read(&path, 16).fingerprint(domain);
        std::fs::write(&path, b"first").unwrap();
        let first = CapturedPricingFile::read(&path, 16).fingerprint(domain);
        std::fs::write(&path, b"second").unwrap();
        let second = CapturedPricingFile::read(&path, 16).fingerprint(domain);
        std::fs::File::create(&path).unwrap().set_len(17).unwrap();
        let oversized_a = CapturedPricingFile::read(&path, 16).fingerprint(domain);
        std::fs::File::create(&path).unwrap().set_len(32).unwrap();
        let oversized_b = CapturedPricingFile::read(&path, 16).fingerprint(domain);

        assert_ne!(missing, first);
        assert_ne!(first, second);
        assert_eq!(oversized_a, oversized_b);
        assert_eq!(second.len(), 64);
    }

    #[test]
    fn resolved_snapshot_remains_immutable_after_custom_pricing_changes() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("custom-pricing.json");
        let cache_dir = temp.path().join("cache");
        std::fs::write(
            &path,
            r#"{"models":{"snapshot-model":{"input_cost_per_token":0.000001}}}"#,
        )
        .unwrap();
        let first = ResolvedPricingSnapshot::resolve_from(&path, &cache_dir);
        let usage = TokenBreakdown {
            input: 1_000_000,
            ..TokenBreakdown::default()
        };
        assert_eq!(
            first
                .service()
                .unwrap()
                .calculate_cost_with_provider("snapshot-model", None, &usage)
                .unwrap(),
            1.0
        );

        std::fs::write(
            &path,
            r#"{"models":{"snapshot-model":{"input_cost_per_token":0.000002}}}"#,
        )
        .unwrap();
        assert_eq!(
            first
                .service()
                .unwrap()
                .calculate_cost_with_provider("snapshot-model", None, &usage)
                .unwrap(),
            1.0,
            "an installed generation keeps the exact pricing snapshot it started with"
        );

        let second = ResolvedPricingSnapshot::resolve_from(&path, &cache_dir);
        assert_ne!(first.context(), second.context());
        assert_eq!(
            second
                .service()
                .unwrap()
                .calculate_cost_with_provider("snapshot-model", None, &usage)
                .unwrap(),
            2.0
        );
    }

    #[tokio::test]
    async fn public_refresh_retains_the_captured_custom_authority() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("custom-pricing.json");
        let cache_dir = temp.path().join("cache");
        let empty = HashMap::<String, ModelPricing>::new();
        for filename in CACHED_CATALOG_FILES {
            cache::save_cache(&cache_dir, filename, &empty).unwrap();
        }
        std::fs::write(
            &path,
            r#"{"models":{"snapshot-model":{"input_cost_per_token":0.000001}}}"#,
        )
        .unwrap();
        let local = ResolvedPricingSnapshot::resolve_from(&path, &cache_dir);
        std::fs::write(
            &path,
            r#"{"models":{"snapshot-model":{"input_cost_per_token":0.000009}}}"#,
        )
        .unwrap();

        let refreshed = local.refresh_public_catalogs(&cache_dir).await;
        assert!(
            Arc::ptr_eq(
                local.service.as_ref().unwrap(),
                refreshed.service.as_ref().unwrap()
            ),
            "fresh unchanged catalogs must reuse the already-parsed pricing service"
        );
        let usage = TokenBreakdown {
            input: 1_000_000,
            ..TokenBreakdown::default()
        };

        assert_eq!(
            local.context().custom_pricing_fingerprint(),
            refreshed.context().custom_pricing_fingerprint()
        );
        assert_eq!(
            refreshed
                .service()
                .unwrap()
                .calculate_cost_with_provider("snapshot-model", None, &usage)
                .unwrap(),
            1.0
        );
    }

    #[tokio::test]
    async fn public_catalog_atomic_replacement_invalidates_a_same_stamp_reuse() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("custom-pricing.json");
        let cache_dir = temp.path().join("cache");
        let original = HashMap::from([("snapshot-model".to_owned(), model_pricing(1.0, 2.0))]);
        for name in CACHED_CATALOG_FILES {
            cache::save_cache(&cache_dir, name, &original).unwrap();
        }
        let local = ResolvedPricingSnapshot::resolve_from(&path, &cache_dir);
        assert!(local
            .reusable_files
            .as_ref()
            .unwrap()
            .iter()
            .all(CatalogLease::can_reuse));
        let changed_path = cache_dir.join(CACHED_CATALOG_FILES[0]);
        let modified = std::fs::metadata(&changed_path)
            .unwrap()
            .modified()
            .unwrap();
        let changed = HashMap::from([("snapshot-model".to_owned(), model_pricing(3.0, 2.0))]);
        cache::save_cache(&cache_dir, CACHED_CATALOG_FILES[0], &changed).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&changed_path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert!(!local.reusable_files.as_ref().unwrap()[0].can_reuse());
        let refreshed = local.refresh_public_catalogs(&cache_dir).await;
        assert_ne!(local.context(), refreshed.context());
        assert_eq!(
            refreshed
                .service()
                .unwrap()
                .calculate_cost_with_provider(
                    "snapshot-model",
                    None,
                    &TokenBreakdown {
                        input: 1,
                        ..Default::default()
                    }
                )
                .unwrap(),
            3.0
        );
        let mut expired = local.reusable_files.as_ref().unwrap()[1].clone();
        expired.stamp.modified = std::time::SystemTime::UNIX_EPOCH;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&expired.path)
            .unwrap()
            .set_modified(expired.stamp.modified)
            .unwrap();
        assert!(!expired.can_reuse());
    }

    #[test]
    fn malformed_and_oversized_inputs_degrade_pricing_without_failing_resolution() {
        let temp = tempfile::TempDir::new().unwrap();
        let custom_path = temp.path().join("custom-pricing.json");
        std::fs::write(&custom_path, b"{not-json").unwrap();
        let cache_dir = temp.path().join("cache");
        std::fs::create_dir_all(&cache_dir).unwrap();
        std::fs::File::create(cache_dir.join(CACHED_CATALOG_FILES[0]))
            .unwrap()
            .set_len(MAX_CATALOG_SNAPSHOT_BYTES + 1)
            .unwrap();

        let snapshot = ResolvedPricingSnapshot::resolve_from(&custom_path, &cache_dir);

        assert!(snapshot.service().is_none());
        assert_eq!(
            PricingStatus::from_diagnostics(snapshot.diagnostics()),
            PricingStatus::Unavailable
        );
        assert!(snapshot
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.message().contains("failed to parse JSON")));
        assert!(snapshot
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.message().contains("file is too large")));
    }

    #[test]
    fn invalid_catalog_keeps_valid_custom_pricing_as_a_partial_snapshot() {
        let temp = tempfile::TempDir::new().unwrap();
        let custom_path = temp.path().join("custom-pricing.json");
        std::fs::write(
            &custom_path,
            r#"{"models":{"snapshot-model":{"input_cost_per_token":0.000001}}}"#,
        )
        .unwrap();
        let cache_dir = temp.path().join("cache");
        std::fs::create_dir_all(&cache_dir).unwrap();
        std::fs::write(cache_dir.join(CACHED_CATALOG_FILES[1]), b"{not-json").unwrap();

        let snapshot = ResolvedPricingSnapshot::resolve_from(&custom_path, &cache_dir);

        assert!(snapshot.service().is_some());
        assert_eq!(
            PricingStatus::from_diagnostics(snapshot.diagnostics()),
            PricingStatus::AvailableWithWarnings
        );
        assert!(snapshot
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.message().contains("OpenRouter")));
    }

    fn model_pricing(input: f64, output: f64) -> ModelPricing {
        ModelPricing {
            input_cost_per_token: Some(input),
            output_cost_per_token: Some(output),
            ..Default::default()
        }
    }

    fn custom_service(
        custom: HashMap<String, ModelPricing>,
        litellm: HashMap<String, ModelPricing>,
        openrouter: HashMap<String, ModelPricing>,
    ) -> PricingService {
        PricingService::new_with_custom(CustomPricing::from_models(custom), litellm, openrouter)
    }

    fn fixture_models_dev() -> HashMap<String, ModelPricing> {
        models_dev::parse_dataset(include_str!("../../tests/fixtures/models_dev_pricing.json"))
            .unwrap()
    }

    fn custom_service_with_models_dev(
        custom: HashMap<String, ModelPricing>,
        litellm: HashMap<String, ModelPricing>,
        openrouter: HashMap<String, ModelPricing>,
        models_dev: HashMap<String, ModelPricing>,
    ) -> PricingService {
        PricingService::new_with_custom_and_models_dev(
            CustomPricing::from_models(custom),
            litellm,
            openrouter,
            models_dev,
        )
    }

    #[test]
    fn configured_public_source_order_controls_auto_lookup() {
        let mut litellm = HashMap::new();
        litellm.insert("shared-model".into(), model_pricing(1.0, 1.0));
        let mut openrouter = HashMap::new();
        openrouter.insert("shared-model".into(), model_pricing(2.0, 2.0));
        let mut models_dev = HashMap::new();
        models_dev.insert("shared-model".into(), model_pricing(3.0, 3.0));

        let order: SourceOrder =
            serde_json::from_value(serde_json::json!(["openrouter", "litellm", "models.dev"]))
                .unwrap();
        let service = PricingService::new_with_custom_and_order(
            CustomPricing::default(),
            litellm,
            openrouter,
            models_dev,
            order,
        );
        let result = service
            .lookup_with_pricing_source("shared-model", None)
            .unwrap();
        assert_eq!(result.pricing_source, "OpenRouter");
        assert_eq!(result.pricing.input_cost_per_token, Some(2.0));
    }

    #[test]
    fn models_dev_parses_fixture_prices_per_token() {
        let data = fixture_models_dev();
        let pricing = data.get("openai/gpt-fixture-model").unwrap();

        assert_eq!(pricing.input_cost_per_token, Some(0.00000125));
        assert_eq!(pricing.output_cost_per_token, Some(0.00001));
        assert_eq!(pricing.cache_read_input_token_cost, Some(0.000000125));
        assert_eq!(pricing.cache_creation_input_token_cost, Some(0.000001875));
        assert!(!data.contains_key("openai/missing-output-price"));
    }

    #[test]
    fn models_dev_resolves_provider_scoped_exact_price() {
        let service = custom_service_with_models_dev(
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            fixture_models_dev(),
        );

        let result = service
            .lookup_with_pricing_source_and_provider("gpt-fixture-model", None, Some("openai"))
            .unwrap();

        assert_eq!(result.pricing_source, "Models.dev");
        assert_eq!(result.matched_key, "openai/gpt-fixture-model");
        assert_eq!(result.pricing.input_cost_per_token, Some(0.00000125));
    }

    #[test]
    fn models_dev_exact_price_is_used_for_cost() {
        let service = custom_service_with_models_dev(
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            fixture_models_dev(),
        );
        let usage = TokenBreakdown {
            input: 1_000_000,
            output: 100_000,
            cache_read: 50_000,
            cache_write: 20_000,
            cache_write_1h: 0,
            reasoning: 0,
        };

        let cost = service
            .calculate_cost_with_provider("gpt-fixture-model", Some("openai"), &usage)
            .unwrap();

        let expected = 1.25 + 1.0 + 0.00625 + 0.0375;
        assert!((cost - expected).abs() < 1e-10);
    }

    #[test]
    fn provider_scoped_rows_precede_unscoped_rows_across_catalogs() {
        let mut litellm = HashMap::new();
        litellm.insert(
            "gpt-fixture-model".into(),
            model_pricing(0.000002, 0.000008),
        );
        let mut openrouter = HashMap::new();
        openrouter.insert(
            "anthropic/claude-fixture-sonnet".into(),
            model_pricing(0.000004, 0.000016),
        );

        let service = custom_service_with_models_dev(
            HashMap::new(),
            litellm,
            openrouter,
            fixture_models_dev(),
        );

        let litellm_result = service
            .lookup_with_pricing_source_and_provider("gpt-fixture-model", None, Some("openai"))
            .unwrap();
        assert_eq!(litellm_result.pricing_source, "Models.dev");
        assert_eq!(
            litellm_result.pricing.input_cost_per_token,
            Some(0.00000125)
        );

        let openrouter_result = service
            .lookup_with_pricing_source_and_provider(
                "claude-fixture-sonnet",
                None,
                Some("anthropic"),
            )
            .unwrap();
        assert_eq!(openrouter_result.pricing_source, "OpenRouter");
        assert_eq!(
            openrouter_result.pricing.input_cost_per_token,
            Some(0.000004)
        );
    }

    #[test]
    fn models_dev_respects_forced_pricing_source_boundaries() {
        let service = custom_service_with_models_dev(
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            fixture_models_dev(),
        );

        assert!(service
            .lookup_with_pricing_source_and_provider(
                "gpt-fixture-model",
                Some("litellm"),
                Some("openai")
            )
            .is_none());
        assert!(service
            .lookup_with_pricing_source_and_provider(
                "gpt-fixture-model",
                Some("openrouter"),
                Some("openai")
            )
            .is_none());

        let result = service
            .lookup_with_pricing_source_and_provider(
                "gpt-fixture-model",
                Some("models.dev"),
                Some("openai"),
            )
            .unwrap();
        assert_eq!(result.pricing_source, "Models.dev");
    }

    #[test]
    fn custom_exact_price_precedes_models_dev() {
        let mut custom = HashMap::new();
        custom.insert(
            "gpt-fixture-model".into(),
            model_pricing(0.000009, 0.000018),
        );

        let service = custom_service_with_models_dev(
            custom,
            HashMap::new(),
            HashMap::new(),
            fixture_models_dev(),
        );

        let result = service
            .lookup_with_pricing_source_and_provider("gpt-fixture-model", None, Some("openai"))
            .unwrap();

        assert_eq!(result.pricing_source, "Custom");
        assert_eq!(result.pricing.input_cost_per_token, Some(0.000009));
    }

    #[test]
    fn custom_exact_key_overrides_zero_priced_catalog_model() {
        let mut models_dev = HashMap::new();
        models_dev.insert(
            "opencode/big-pickle".into(),
            ModelPricing {
                input_cost_per_token: Some(0.0),
                output_cost_per_token: Some(0.0),
                cache_read_input_token_cost: Some(0.0),
                ..Default::default()
            },
        );

        let without_custom = custom_service_with_models_dev(
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            models_dev.clone(),
        );
        let zero_result = without_custom
            .lookup_with_pricing_source_and_provider("big-pickle", None, Some("opencode"))
            .unwrap();
        assert_eq!(zero_result.pricing_source, "Models.dev");
        assert_eq!(zero_result.matched_key, "opencode/big-pickle");
        assert_eq!(zero_result.pricing.input_cost_per_token, Some(0.0));
        assert_eq!(
            without_custom
                .calculate_cost("big-pickle", 1_000_000, 1_000_000, 0, 0, 0)
                .unwrap(),
            0.0
        );

        let mut custom = HashMap::new();
        custom.insert("big-pickle".into(), model_pricing(0.0000006, 0.0000022));
        let with_custom =
            custom_service_with_models_dev(custom, HashMap::new(), HashMap::new(), models_dev);

        let result = with_custom
            .lookup_with_pricing_source("big-pickle", None)
            .unwrap();
        assert_eq!(result.pricing_source, "Custom");
        assert_eq!(result.matched_key, "big-pickle");
        assert_eq!(result.pricing.input_cost_per_token, Some(0.0000006));
        let custom_cost = with_custom
            .calculate_cost("big-pickle", 1_000_000, 1_000_000, 0, 0, 0)
            .unwrap();
        assert!((custom_cost - 2.8).abs() < 1e-12);
    }

    #[test]
    fn test_filter_excludes_github_copilot() {
        let mut data = HashMap::new();
        data.insert(
            "github_copilot/gpt-5.3-codex".into(),
            ModelPricing::default(),
        );
        data.insert("github_copilot/gpt-4o".into(), ModelPricing::default());
        data.insert(
            "gpt-5.2".into(),
            ModelPricing {
                input_cost_per_token: Some(0.00000175),
                ..Default::default()
            },
        );
        data.insert("openai/gpt-5.2".into(), ModelPricing::default());

        let filtered = PricingService::filter_litellm_data(data);
        assert!(!filtered.contains_key("github_copilot/gpt-5.3-codex"));
        assert!(!filtered.contains_key("github_copilot/gpt-4o"));
        assert!(filtered.contains_key("gpt-5.2"));
        assert!(filtered.contains_key("openai/gpt-5.2"));
    }

    #[test]
    fn test_unmatched_models_cost_zero_without_builtin_prices() {
        let service = PricingService::new(HashMap::new(), HashMap::new());

        assert!(service.lookup_with_pricing_source("model1", None).is_none());
        assert!(service.lookup_with_pricing_source("model2", None).is_none());
        assert!(service
            .lookup_with_pricing_source("big-pickle", None)
            .is_none());
        assert!(service
            .lookup_with_pricing_source("composer-2", None)
            .is_none());
        assert_eq!(
            service
                .calculate_cost("model1", 1_000_000, 1_000_000, 1_000_000, 0, 0)
                .unwrap(),
            0.0
        );
    }

    #[test]
    fn test_litellm_exact_lookup_resolves_catalog_price() {
        let mut litellm = HashMap::new();
        litellm.insert(
            "gpt-5.3-codex".into(),
            ModelPricing {
                input_cost_per_token: Some(0.002),
                output_cost_per_token: Some(0.016),
                ..Default::default()
            },
        );
        let service = PricingService::new(litellm, HashMap::new());
        let result = service
            .lookup_with_pricing_source("gpt-5.3-codex", None)
            .unwrap();
        assert_eq!(result.pricing_source, "LiteLLM");
        assert_eq!(result.pricing.input_cost_per_token, Some(0.002));
    }

    #[test]
    fn test_openrouter_model_part_lookup_resolves_catalog_price() {
        let mut openrouter = HashMap::new();
        openrouter.insert(
            "openai/gpt-5.3-codex".into(),
            ModelPricing {
                input_cost_per_token: Some(0.003),
                output_cost_per_token: Some(0.012),
                ..Default::default()
            },
        );
        let service = PricingService::new(HashMap::new(), openrouter);
        let result = service
            .lookup_with_pricing_source("gpt-5.3-codex", None)
            .unwrap();
        assert_eq!(result.pricing_source, "OpenRouter");
        assert_eq!(result.pricing.input_cost_per_token, Some(0.003));
    }

    #[test]
    fn test_forced_pricing_source_without_catalog_match_returns_none() {
        let service = PricingService::new(HashMap::new(), HashMap::new());
        assert!(service
            .lookup_with_pricing_source("gpt-5.3-codex", Some("litellm"))
            .is_none());
        assert!(service
            .lookup_with_pricing_source("gpt-5.3-codex", Some("openrouter"))
            .is_none());
    }

    #[test]
    fn standalone_lookup_canonicalizes_provider_qualified_input() {
        let mut openrouter = HashMap::new();
        openrouter.insert(
            "openai/gpt-5.3-codex".into(),
            ModelPricing {
                input_cost_per_token: Some(0.003),
                output_cost_per_token: Some(0.012),
                ..Default::default()
            },
        );
        let service = PricingService::new(HashMap::new(), openrouter);
        let result = service
            .lookup_with_pricing_source("openai/gpt-5.3-codex", None)
            .unwrap();
        assert_eq!(result.pricing_source, "OpenRouter");
        assert_eq!(result.pricing.input_cost_per_token, Some(0.003));
    }

    #[test]
    fn standalone_lookup_uses_the_shared_canonical_model_id() {
        let mut litellm = HashMap::new();
        litellm.insert("gpt-5.3-codex".into(), model_pricing(0.000002, 0.000016));
        let service = PricingService::new(litellm, HashMap::new());

        let result = service
            .lookup_with_pricing_source("openai/GPT-5.3-Codex (high)", None)
            .unwrap();

        assert_eq!(result.matched_key, "gpt-5.3-codex");
    }

    #[test]
    fn test_from_resolved_datasets_returns_none_when_all_pricing_sources_missing() {
        assert!(
            PricingService::from_resolved_datasets(CustomPricing::default(), None, None, None)
                .is_none()
        );
    }

    #[test]
    fn test_from_resolved_datasets_uses_custom_when_remote_pricing_sources_missing() {
        let mut custom = HashMap::new();
        custom.insert(
            "custom-only-model".into(),
            model_pricing(0.000002, 0.000008),
        );

        let service = PricingService::from_resolved_datasets(
            CustomPricing::from_models(custom),
            None,
            None,
            None,
        )
        .unwrap();
        let result = service
            .lookup_with_pricing_source("custom-only-model", None)
            .unwrap();

        assert_eq!(result.pricing_source, "Custom");
        assert_eq!(result.matched_key, "custom-only-model");
    }

    #[test]
    fn test_from_resolved_datasets_filters_subscription_only_litellm_entries() {
        let mut litellm = HashMap::new();
        litellm.insert(
            "github_copilot/gpt-5.3-codex".into(),
            ModelPricing {
                input_cost_per_token: Some(0.0),
                ..Default::default()
            },
        );
        litellm.insert(
            "gpt-5.2".into(),
            ModelPricing {
                input_cost_per_token: Some(0.00000175),
                ..Default::default()
            },
        );

        let service = PricingService::from_resolved_datasets(
            CustomPricing::default(),
            Some(litellm),
            None,
            None,
        )
        .unwrap();

        assert!(service
            .lookup_with_pricing_source("github_copilot/gpt-5.3-codex", Some("litellm"))
            .is_none());
        assert!(service
            .lookup_with_pricing_source("gpt-5.2", Some("litellm"))
            .is_some());
    }

    #[test]
    fn test_from_resolved_datasets_uses_models_dev_when_other_pricing_sources_missing() {
        let service = PricingService::from_resolved_datasets(
            CustomPricing::default(),
            None,
            None,
            Some(fixture_models_dev()),
        )
        .unwrap();

        let result = service
            .lookup_with_pricing_source_and_provider("gpt-fixture-model", None, Some("openai"))
            .unwrap();

        assert_eq!(result.pricing_source, "Models.dev");
        assert_eq!(result.matched_key, "openai/gpt-fixture-model");
    }

    #[test]
    fn custom_override_wins_over_litellm() {
        let mut custom = HashMap::new();
        custom.insert("gpt-4o".into(), model_pricing(0.000002, 0.000008));
        let mut litellm = HashMap::new();
        litellm.insert("gpt-4o".into(), model_pricing(0.00001, 0.00003));

        let service = custom_service(custom, litellm, HashMap::new());
        let result = service.lookup_with_pricing_source("gpt-4o", None).unwrap();

        assert_eq!(result.pricing_source, "Custom");
        assert_eq!(result.matched_key, "gpt-4o");
        assert_eq!(result.pricing.input_cost_per_token, Some(0.000002));
    }

    #[test]
    fn custom_override_is_exact_and_case_insensitive_after_canonicalization() {
        let mut custom = HashMap::new();
        custom.insert("gpt-5.5".into(), model_pricing(0.000002, 0.000008));
        let mut litellm = HashMap::new();
        litellm.insert("gpt-5.5".into(), model_pricing(0.00001, 0.00003));

        let service = custom_service(custom, litellm, HashMap::new());
        let result = service
            .lookup_with_pricing_source("openai/GPT-5.5 (high)", None)
            .unwrap();

        assert_eq!(result.pricing_source, "Custom");
        assert_eq!(result.matched_key, "gpt-5.5");
        assert_eq!(result.pricing.input_cost_per_token, Some(0.000002));
    }

    #[test]
    fn custom_override_wins_over_openrouter() {
        let mut custom = HashMap::new();
        custom.insert("grok-code".into(), model_pricing(0.000002, 0.000008));
        let mut openrouter = HashMap::new();
        openrouter.insert("x-ai/grok-code".into(), model_pricing(0.00001, 0.00003));

        let service = custom_service(custom, HashMap::new(), openrouter);
        let result = service
            .lookup_with_pricing_source("grok-code", None)
            .unwrap();

        assert_eq!(result.pricing_source, "Custom");
        assert_eq!(result.matched_key, "grok-code");
        assert_eq!(result.pricing.output_cost_per_token, Some(0.000008));
    }

    #[test]
    fn custom_deepseek_v4_price_wins_over_openrouter_time_period() {
        let custom = HashMap::from([("deepseek-v4-flash".into(), model_pricing(7.0, 0.0))]);
        let openrouter = HashMap::from([(
            "deepseek/deepseek-v4-flash".into(),
            ModelPricing {
                input_cost_per_token: Some(2.0),
                time_period_prices: Some(vec![TimePeriodPrice {
                    utc_days: Some(vec!["monday".into()]),
                    input_cost_per_token: Some(0.5),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )]);
        let service = custom_service(custom, HashMap::new(), openrouter);
        let timestamp_ms = jiff::tz::Offset::UTC
            .to_timestamp(jiff::civil::DateTime::new(2026, 8, 31, 12, 0, 0, 0).unwrap())
            .unwrap()
            .as_millisecond();

        let cost = service
            .calculate_cost_with_provider_and_time(
                "deepseek-v4-flash",
                Some("deepseek"),
                &TokenBreakdown {
                    input: 1,
                    ..Default::default()
                },
                Some(timestamp_ms),
            )
            .unwrap();

        assert_eq!(cost, 7.0);
    }

    #[test]
    fn custom_override_respects_forced_pricing_source() {
        let mut custom = HashMap::new();
        custom.insert("gpt-4o".into(), model_pricing(0.000002, 0.000008));
        let mut litellm = HashMap::new();
        litellm.insert("gpt-4o".into(), model_pricing(0.00001, 0.00003));
        let mut openrouter = HashMap::new();
        openrouter.insert("openai/gpt-4o".into(), model_pricing(0.000003, 0.000012));

        let service = custom_service(custom, litellm, openrouter);

        let litellm_result = service
            .lookup_with_pricing_source("gpt-4o", Some("litellm"))
            .unwrap();
        assert_eq!(litellm_result.pricing_source, "LiteLLM");
        assert_eq!(litellm_result.pricing.input_cost_per_token, Some(0.00001));

        let openrouter_result = service
            .lookup_with_pricing_source("gpt-4o", Some("openrouter"))
            .unwrap();
        assert_eq!(openrouter_result.pricing_source, "OpenRouter");
        assert_eq!(
            openrouter_result.pricing.input_cost_per_token,
            Some(0.000003)
        );

        let custom_result = service
            .lookup_with_pricing_source("gpt-4o", Some("custom"))
            .unwrap();
        assert_eq!(custom_result.pricing_source, "Custom");
        assert_eq!(custom_result.pricing.input_cost_per_token, Some(0.000002));
    }

    #[test]
    fn custom_forced_pricing_source_does_not_fall_through_on_miss() {
        let mut litellm = HashMap::new();
        litellm.insert("gpt-4o".into(), model_pricing(0.0000025, 0.00001));

        let service = custom_service(HashMap::new(), litellm, HashMap::new());

        assert!(service
            .lookup_with_pricing_source("gpt-4o", Some("custom"))
            .is_none());
    }

    #[test]
    fn custom_override_matches_the_shared_canonical_model_id() {
        let mut custom = HashMap::new();
        custom.insert("kimi-k2p6-turbo".into(), model_pricing(0.000002, 0.000008));
        let mut litellm = HashMap::new();
        litellm.insert("kimi-k2.6".into(), model_pricing(0.00000095, 0.000004));

        let service = custom_service(custom, litellm, HashMap::new());
        let result = service
            .lookup_with_pricing_source("accounts/fireworks/routers/kimi-k2p6-turbo", None)
            .unwrap();

        assert_eq!(result.pricing_source, "Custom");
        assert_eq!(result.matched_key, "kimi-k2p6-turbo");
        assert_eq!(result.pricing.input_cost_per_token, Some(0.000002));
    }

    #[test]
    fn custom_override_key_must_be_the_final_canonical_model_id() {
        let mut custom = HashMap::new();
        custom.insert("kimi-k2p6".into(), model_pricing(0.00000095, 0.000004));
        custom.insert("kimi-k2.6".into(), model_pricing(0.000002, 0.000008));

        let service = custom_service(custom, HashMap::new(), HashMap::new());
        let result = service
            .lookup_with_pricing_source("accounts/fireworks/models/kimi-k2p6", None)
            .unwrap();

        assert_eq!(result.matched_key, "kimi-k2.6");
        assert_eq!(result.pricing.input_cost_per_token, Some(0.000002));
    }

    #[test]
    fn custom_override_selects_the_final_canonical_key() {
        let mut custom = HashMap::new();
        custom.insert("kimi-k2p6-turbo".into(), model_pricing(0.000001, 0.000004));
        custom.insert(
            "accounts/fireworks/models/kimi-k2p6-turbo".into(),
            model_pricing(0.000002, 0.000008),
        );

        let service = custom_service(custom, HashMap::new(), HashMap::new());
        let result = service
            .lookup_with_pricing_source("accounts/fireworks/models/kimi-k2p6-turbo", None)
            .unwrap();

        assert_eq!(result.matched_key, "kimi-k2p6-turbo");
        assert_eq!(result.pricing.input_cost_per_token, Some(0.000001));
    }

    #[test]
    fn custom_non_exact_model_id_is_an_ordinary_miss() {
        let mut custom = HashMap::new();
        custom.insert("kimi-k2p6-turbo".into(), model_pricing(0.000002, 0.000008));

        let service = custom_service(custom, HashMap::new(), HashMap::new());

        assert!(service
            .lookup_with_pricing_source("my-kimi-k2p6-turbo", None)
            .is_none());
    }

    #[test]
    fn no_custom_falls_through_to_litellm() {
        let mut litellm = HashMap::new();
        litellm.insert("gpt-4o".into(), model_pricing(0.0000025, 0.00001));

        let service = custom_service(HashMap::new(), litellm, HashMap::new());
        let result = service.lookup_with_pricing_source("gpt-4o", None).unwrap();

        assert_eq!(result.pricing_source, "LiteLLM");
        assert_eq!(result.pricing.input_cost_per_token, Some(0.0000025));
    }

    #[test]
    fn custom_calculate_cost_uses_override() {
        let mut custom = HashMap::new();
        custom.insert("kimi-k2p6-turbo".into(), model_pricing(0.000002, 0.000008));
        let mut litellm = HashMap::new();
        litellm.insert("kimi-k2p6-turbo".into(), model_pricing(0.00001, 0.00003));

        let service = custom_service(custom, litellm, HashMap::new());
        let cost = service
            .calculate_cost(
                "accounts/fireworks/routers/kimi-k2p6-turbo",
                1_000_000,
                100_000,
                0,
                0,
                0,
            )
            .unwrap();

        let expected = 1_000_000.0 * 0.000002 + 100_000.0 * 0.000008;
        assert!((cost - expected).abs() < 1e-10);
    }
}
