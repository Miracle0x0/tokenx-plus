pub(crate) mod decode;
mod v3;

use crate::input_record_cache::DecoderId;
use crate::integrations::file::CachedFileDriver;
use crate::integrations::SourceSpec;

use crate::integrations::{
    cache, BoundUsageSink, CacheHitPlan, DiscoveredInput, DiscoveryContext, ExecutionInput,
    FoldContext, InputDiscoveryError, InputPipelineError, InputPlanningError, IntegrationDriver,
    ParseContext, ParsedBatchInput, ParsedUnit, PreparedInput,
};

const SOURCE: SourceSpec = SourceSpec::home(
    ".commandcode/projects",
    crate::integrations::SourceMatcher::new(decode::is_usage_transcript_file),
);
pub(super) static FILES: CachedFileDriver = CachedFileDriver::new_with_optional_dependency(
    SOURCE,
    DecoderId::CommandCode,
    decode::commandcode_metadata_dependency_path,
    decode::parse_commandcode_file,
);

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
        store: &crate::input_record_cache::InputRecordShardStore,
    ) -> Result<CacheHitPlan, InputPlanningError> {
        FILES.plan_cache_hit(unit, store)
    }

    fn fold(
        &self,
        parsed: Vec<ParsedUnit>,
        ctx: &mut FoldContext<'_>,
        sink: &mut BoundUsageSink<'_>,
    ) -> Result<(), InputPipelineError> {
        cache::fold_units_deduped(parsed, ctx, sink, &mut Default::default())
    }

    fn fold_batches(
        &self,
        batches: &mut ParsedBatchInput,
        ctx: &mut FoldContext<'_>,
        sink: &mut BoundUsageSink<'_>,
    ) -> Result<(), InputPipelineError> {
        let mut seen = std::collections::HashSet::new();
        while let Some(parsed) = batches.next(ctx)? {
            cache::fold_units_deduped(parsed, ctx, sink, &mut seen)?;
        }
        Ok(())
    }
}
