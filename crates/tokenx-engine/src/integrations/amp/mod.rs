pub(crate) mod decode;

use std::collections::HashSet;
use std::sync::Arc;

use crate::input_record_cache::{DecoderId, InputRecordShardStore};
use crate::integrations::{
    cache, file::CachedFileDriver, BoundUsageSink, CacheHitPlan, DiscoveredInput, DiscoveryContext,
    ExecutionInput, FoldContext, InputDiscoveryError, InputPipelineError, InputPlanningError,
    IntegrationDriver, ParseContext, ParsedBatchInput, ParsedUnit, PreparedInput, SourceSpec,
};

const SOURCE: SourceSpec = SourceSpec::local_share(
    "amp/threads",
    crate::integrations::SourceMatcher::new(crate::integrations::source_matchers::amp_thread),
);
pub(super) static FILES: CachedFileDriver =
    CachedFileDriver::new(SOURCE, DecoderId::Amp, decode::parse_amp_file);

pub(crate) struct Driver;
pub(crate) static DRIVER: Driver = Driver;

impl IntegrationDriver for Driver {
    fn discover_inputs(
        &self,
        ctx: &DiscoveryContext<'_>,
    ) -> Result<Vec<DiscoveredInput>, InputDiscoveryError> {
        FILES.discover_inputs(ctx)
    }

    fn parse_inputs(&self, units: Vec<ExecutionInput>, ctx: &ParseContext) -> Vec<ParsedUnit> {
        FILES.parse_inputs(units, ctx)
    }

    fn plan_cache_hit(
        &self,
        unit: PreparedInput,
        store: &InputRecordShardStore,
    ) -> Result<CacheHitPlan, InputPlanningError> {
        cache::plan_cache_hit(unit, store)
    }

    fn fold(
        &self,
        parsed: Vec<ParsedUnit>,
        ctx: &mut FoldContext<'_>,
        sink: &mut BoundUsageSink<'_>,
    ) -> Result<(), InputPipelineError> {
        fold_snapshots(parsed, ctx, sink, &mut HashSet::new())
    }

    fn fold_batches(
        &self,
        batches: &mut ParsedBatchInput,
        ctx: &mut FoldContext<'_>,
        sink: &mut BoundUsageSink<'_>,
    ) -> Result<(), InputPipelineError> {
        // Rank the captured snapshots before planning so hits and misses share
        // one order, without reopening inputs or buffering thread payloads.
        let units = batches.units.as_mut().ok_or_else(|| {
            InputPipelineError::contract("Amp snapshots must be ordered before cache planning")
        })?;
        units.sort_unstable_by(|a, b| {
            b.snapshot()
                .primary_modified_ns()
                .cmp(&a.snapshot().primary_modified_ns())
                .then_with(|| a.path.cmp(&b.path))
        });
        let mut seen = HashSet::new();
        while let Some(parsed) = batches.next(ctx)? {
            fold_snapshots(parsed, ctx, sink, &mut seen)?;
        }
        Ok(())
    }
}

fn fold_snapshots(
    parsed: Vec<ParsedUnit>,
    ctx: &mut FoldContext<'_>,
    sink: &mut BoundUsageSink<'_>,
    seen: &mut HashSet<Arc<str>>,
) -> Result<(), InputPipelineError> {
    // Each file contains a single thread. Preserve every event in its newest
    // usage-bearing snapshot, including repeated calls with identical counts.
    cache::fold_selected_units(
        parsed,
        ctx,
        sink,
        |messages| {
            messages
                .first()
                .is_some_and(|first| seen.insert(Arc::clone(&first.session_id)))
        },
        |_, messages| messages,
    )
}
