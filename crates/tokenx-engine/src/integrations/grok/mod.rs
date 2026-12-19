mod completion;
pub(crate) mod decode;
mod host;

use crate::input_record_cache::{DecoderId, InputRecordShardStore};
use crate::integrations::{
    cache, file::CachedFileDriver, BoundUsageSink, CacheHitPlan, DiscoveredInput, DiscoveryContext,
    ExecutionInput, FoldContext, InputDiscoveryError, InputPipelineError, InputPlanningError,
    IntegrationDriver, ParseContext, ParsedBatchInput, ParsedUnit, PreparedInput, SourceMatcher,
    SourceSpec,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

const SOURCE: SourceSpec = SourceSpec::home(
    ".grok/sessions",
    SourceMatcher::new(crate::integrations::source_matchers::updates_jsonl),
);
pub(crate) const RELATED_METADATA_SIBLINGS: &[&str] = &["summary.json", "events.jsonl"];
pub(super) static UPDATES: CachedFileDriver = CachedFileDriver::new_with_optional_siblings(
    SOURCE,
    DecoderId::Grok,
    RELATED_METADATA_SIBLINGS,
    decode::parse_grok_updates_file,
);
const HOST_SOURCE: SourceSpec =
    SourceSpec::home(".grok/agent-host/sessions", SourceMatcher::new(is_snapshot));
pub(super) static HOST: CachedFileDriver = CachedFileDriver::new_with_optional_siblings(
    HOST_SOURCE,
    DecoderId::Grok,
    &["meta.json", "grok-session-model", "updates.jsonl"],
    host::parse,
);

fn is_snapshot(path: &Path) -> bool {
    path.ends_with("usage.json") && !path.ancestors().any(|p| p.ends_with(".grok/sessions"))
}

pub(crate) struct Driver;
pub(crate) static DRIVER: Driver = Driver;

impl IntegrationDriver for Driver {
    fn discover_inputs(
        &self,
        ctx: &DiscoveryContext<'_>,
    ) -> Result<Vec<DiscoveredInput>, InputDiscoveryError> {
        let mut units = HOST.discover_inputs(ctx)?;
        units.extend(UPDATES.discover_inputs(ctx)?);
        // Process one session directory name at a time, including mirrors under extra roots.
        units.sort_unstable_by(|a, b| {
            session_folder(&a.path)
                .cmp(&session_folder(&b.path))
                .then_with(|| is_snapshot(&b.path).cmp(&is_snapshot(&a.path)))
                .then_with(|| a.path.cmp(&b.path))
        });
        Ok(units)
    }

    fn parse_inputs(&self, units: Vec<ExecutionInput>, ctx: &ParseContext) -> Vec<ParsedUnit> {
        use rayon::prelude::*;
        units
            .into_par_iter()
            .map(|unit| {
                let parse = if is_snapshot(&unit.path) {
                    host::parse
                } else {
                    decode::parse_grok_updates_file
                };
                cache::load_or_scan_unit_with(unit, ctx, parse)
            })
            .collect()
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
        let mut group = SessionGroup::default();
        group.consume(parsed, ctx, sink)?;
        group.finish(ctx, sink)
    }

    fn fold_batches(
        &self,
        batches: &mut ParsedBatchInput,
        ctx: &mut FoldContext<'_>,
        sink: &mut BoundUsageSink<'_>,
    ) -> Result<(), InputPipelineError> {
        let mut group = SessionGroup::default();
        while let Some(parsed) = batches.next(ctx)? {
            group.consume(parsed, ctx, sink)?;
        }
        group.finish(ctx, sink)
    }
}

fn session_folder(path: &Path) -> Option<&std::ffi::OsStr> {
    path.parent()?.file_name()
}

#[derive(Default)]
struct SessionGroup {
    units: Vec<ParsedUnit>,
}

impl SessionGroup {
    fn consume(
        &mut self,
        parsed: Vec<ParsedUnit>,
        ctx: &mut FoldContext<'_>,
        sink: &mut BoundUsageSink<'_>,
    ) -> Result<(), InputPipelineError> {
        for unit in parsed {
            if self.units.first().is_some_and(|first| {
                session_folder(&first.unit.path) != session_folder(&unit.unit.path)
            }) {
                self.finish(ctx, sink)?;
            }
            self.units.push(unit);
        }
        Ok(())
    }

    fn finish(
        &mut self,
        ctx: &mut FoldContext<'_>,
        sink: &mut BoundUsageSink<'_>,
    ) -> Result<(), InputPipelineError> {
        if self.units.len() <= 1 {
            return cache::fold_units(std::mem::take(&mut self.units), ctx, sink);
        }
        let hosts = self
            .units
            .iter()
            .filter(|u| is_snapshot(&u.unit.path))
            .count();
        // Only duplicate snapshots need the observation clock. Nothing is added
        // to every cached record to carry this snapshot-level fact.
        let mut newest: HashMap<String, (i64, PathBuf)> = HashMap::new();
        if hosts > 1 {
            for unit in &mut self.units {
                let path = &unit.unit.path;
                if !is_snapshot(path) {
                    continue;
                }
                match host::clock(path) {
                    Ok(None) => continue,
                    Ok(Some((session, time))) => {
                        let selected = newest
                            .entry(session)
                            .or_insert_with(|| (time, path.clone()));
                        if time > selected.0 {
                            *selected = (time, path.clone());
                        }
                    }
                    Err(error) => {
                        unit.health.status = crate::input_health::InputStatus::Unavailable {
                            failure: crate::input_health::InputFailure::from(&error),
                        };
                        unit.cache_write = None;
                    }
                }
            }
        }
        let mut claimed = HashMap::<_, usize>::new();
        let mut seen = HashSet::new();
        cache::fold_units_with_filter(
            std::mem::take(&mut self.units),
            ctx,
            sink,
            |unit, mut rows| {
                let snapshot = is_snapshot(&unit.path);
                rows.retain(|msg| {
                    if snapshot
                        && hosts > 1
                        && !newest
                            .get(msg.session_id.as_ref())
                            .is_some_and(|(_, path)| path == &unit.path)
                    {
                        return false;
                    }
                    if !crate::finalization::should_keep_deduped_message(&mut seen, msg) {
                        return false;
                    }
                    let t = &msg.tokens;
                    let key = (
                        msg.session_id.clone(),
                        msg.model_id.clone(),
                        t.input,
                        t.output,
                        t.cache_read,
                        t.cache_write,
                        t.reasoning,
                    );
                    if snapshot {
                        *claimed.entry(key).or_default() += 1;
                    } else if let Some(count) = claimed.get_mut(&key) {
                        if *count > 0 {
                            *count -= 1;
                            return false;
                        }
                    }
                    true
                });
                rows
            },
        )
    }
}
