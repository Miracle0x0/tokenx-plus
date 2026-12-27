mod cost_state;
pub(crate) mod decode;
pub(crate) mod incremental;
mod merge;
pub(crate) mod ownership;
#[cfg(test)]
mod ownership_tests;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rayon::prelude::*;

#[cfg(test)]
use crate::clients::ClientId;
use crate::input_record_cache::DecoderId;
use crate::integrations::cache as pipeline_cache;
use crate::integrations::discover as source_discovery;
use crate::integrations::{
    BoundUsageSink, DecoderKind, DiscoveredInput, DiscoveryContext, FingerprintPolicy, FoldContext,
    InputDiscoveryError, IntegrationDriver, ParseContext, ParsedBatchInput, ParsedUnit, SourceSpec,
};

fn is_archive(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_encoded_bytes().ends_with(b".jsonl.zst"))
}

pub(crate) fn transcript_stem(path: &Path) -> Option<&str> {
    let stem = path.file_stem()?;
    if is_archive(path) {
        Path::new(stem).file_stem()?.to_str()
    } else {
        stem.to_str()
    }
}

fn transcript_reader(path: &Path, file: std::fs::File) -> std::io::Result<Box<dyn BufRead>> {
    if is_archive(path) {
        Ok(Box::new(BufReader::new(zstd::stream::read::Decoder::new(
            file,
        )?)))
    } else {
        Ok(Box::new(BufReader::new(file)))
    }
}

const SOURCE: SourceSpec = SourceSpec::home(
    ".claude/projects",
    crate::integrations::SourceMatcher::new(|path| {
        crate::integrations::source_matchers::jsonl(path) || is_archive(path)
    }),
);

pub(crate) struct Driver;

impl IntegrationDriver for Driver {
    fn discover_inputs(
        &self,
        ctx: &DiscoveryContext<'_>,
    ) -> Result<Vec<DiscoveredInput>, InputDiscoveryError> {
        let client = ctx.client;
        let project_resolver = Arc::new(decode::ClaudeProjectResolver::new(Some(ctx.home_dir)));
        let mut roots = vec![SOURCE.resolve(ctx.home_dir)];

        roots.extend(source_discovery::extra_roots_for_client(client, ctx)?);
        roots.push(ctx.home_dir.join(".claude/transcripts"));

        let mut paths = source_discovery::scan_roots(ctx, roots, SOURCE.matcher())?;
        // Compare siblings in the same inventory, including records without a message ID.
        let mut archived = paths
            .iter()
            .filter(|p| is_archive(p))
            .map(|path| path.with_extension(""))
            .collect::<std::collections::HashSet<_>>();
        if !archived.is_empty() {
            for path in &paths {
                archived.remove(path);
            }
            paths.retain(|path| !is_archive(path) || archived.contains(&path.with_extension("")));
        }
        let units = source_discovery::input_units_from_paths(
            client,
            paths,
            FingerprintPolicy::ClaudeCodeWithHome {
                home_dir: ctx.home_dir.to_path_buf(),
                parent_session_path: None,
            },
            DecoderKind::plain(DecoderId::Claude),
        )?
        .into_iter()
        .map(configure_claude_parent_dependency)
        .map(|unit| unit.with_claude_project_resolver(project_resolver.clone()))
        .collect();
        Ok(units)
    }

    fn parse_inputs(
        &self,
        units: Vec<crate::integrations::ExecutionInput>,
        ctx: &ParseContext,
    ) -> Vec<ParsedUnit> {
        let project_resolver = units
            .iter()
            .find_map(|unit| unit.claude_project_resolver().cloned())
            .unwrap_or_else(|| {
                let home_dir = units
                    .iter()
                    .find_map(|unit| match &unit.fingerprint_policy {
                        FingerprintPolicy::ClaudeCodeWithHome { home_dir, .. } => {
                            Some(home_dir.as_path())
                        }
                        _ => None,
                    });
                Arc::new(decode::ClaudeProjectResolver::new(home_dir))
            });
        units
            .into_par_iter()
            .map(|mut unit| {
                unit.set_claude_project_resolver(project_resolver.clone());
                incremental::parse_unit(unit, project_resolver.as_ref(), ctx)
            })
            .collect()
    }

    fn plan_cache_hit(
        &self,
        unit: crate::integrations::PreparedInput,
        input_cache: &crate::input_record_cache::InputRecordShardStore,
    ) -> Result<crate::integrations::CacheHitPlan, crate::integrations::InputPlanningError> {
        incremental::plan_cache_hit(unit, input_cache)
    }

    fn fold(
        &self,
        parsed: Vec<ParsedUnit>,
        ctx: &mut FoldContext<'_>,
        sink: &mut BoundUsageSink<'_>,
    ) -> Result<(), crate::integrations::InputPipelineError> {
        if parsed.is_empty() {
            return Ok(());
        }
        let mut fold = ClaudeFold::new()?;
        fold.consume(parsed, ctx)?;
        fold.finish(ctx, sink)
    }

    fn fold_batches(
        &self,
        batches: &mut ParsedBatchInput,
        ctx: &mut FoldContext<'_>,
        sink: &mut BoundUsageSink<'_>,
    ) -> Result<(), crate::integrations::InputPipelineError> {
        let Some(parsed) = batches.next(ctx)? else {
            return Ok(());
        };
        let mut fold = ClaudeFold::new()?;
        fold.consume(parsed, ctx)?;
        while let Some(parsed) = batches.next(ctx)? {
            fold.consume(parsed, ctx)?;
        }
        fold.finish(ctx, sink)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FlatParentResolution {
    NotSidechain,
    Parent(PathBuf),
    Unresolved,
}

fn configure_claude_parent_dependency(mut unit: DiscoveredInput) -> DiscoveredInput {
    let Some(stem) = transcript_stem(&unit.path) else {
        return unit;
    };
    if !stem.starts_with("agent-") {
        return unit;
    }

    let meta_path = unit.path.with_file_name(format!("{stem}.meta.json"));
    match std::fs::metadata(&meta_path) {
        Ok(_) => return unit,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
        // The normal fingerprint snapshot will surface an unreadable Tier 1
        // sidecar. Do not add an unrelated parent dependency in that case.
        Err(_) => return unit,
    }

    if let Some(parent_path) = decode::nested_parent_session_path(&unit.path) {
        return unit.with_claude_parent_session(parent_path);
    }

    match resolve_flat_parent_dependency(&unit.path) {
        FlatParentResolution::NotSidechain => unit,
        FlatParentResolution::Parent(parent_path) => unit.with_claude_parent_session(parent_path),
        FlatParentResolution::Unresolved => {
            unit.fingerprint_policy = FingerprintPolicy::NoRecordCache;
            unit
        }
    }
}

fn resolve_flat_parent_dependency(path: &std::path::Path) -> FlatParentResolution {
    let Ok(reader) = std::fs::File::open(path).and_then(|file| transcript_reader(path, file))
    else {
        return FlatParentResolution::Unresolved;
    };
    for line in reader.lines() {
        let Ok(line) = line else {
            return FlatParentResolution::Unresolved;
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<decode::ClaudeEntry>(&line) else {
            continue;
        };
        if entry.entry_type.trim().is_empty() {
            continue;
        }
        if !entry.is_sidechain {
            return FlatParentResolution::NotSidechain;
        }
        let Some(parent_session_id) = entry
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|session_id| !session_id.is_empty())
        else {
            return FlatParentResolution::Unresolved;
        };
        let parent_component = std::path::Path::new(parent_session_id);
        let mut components = parent_component.components();
        if !matches!(components.next(), Some(std::path::Component::Normal(_)))
            || components.next().is_some()
        {
            return FlatParentResolution::Unresolved;
        }
        let Some(project_dir) = path.parent() else {
            return FlatParentResolution::Unresolved;
        };
        return FlatParentResolution::Parent(
            project_dir.join(format!("{parent_session_id}.jsonl")),
        );
    }
    FlatParentResolution::Unresolved
}

struct ClaudeFold {
    merged: merge::ClaudeMerge,
    cost_states: cost_state::CostStateReconciliation,
    ownership_health: std::collections::HashSet<PathBuf>,
    health: Vec<(
        PathBuf,
        crate::input_health::InputStatus,
        crate::input_health::RejectionSummary,
    )>,
}

impl ClaudeFold {
    fn new() -> Result<Self, crate::integrations::InputPipelineError> {
        Ok(Self {
            merged: merge::ClaudeMerge::new()
                .map_err(crate::integrations::InputPipelineError::ClaudeReconciliation)?,
            cost_states: cost_state::CostStateReconciliation::default(),
            ownership_health: std::collections::HashSet::new(),
            health: Vec::new(),
        })
    }

    fn consume(
        &mut self,
        parsed: Vec<ParsedUnit>,
        ctx: &mut FoldContext<'_>,
    ) -> Result<(), crate::integrations::InputPipelineError> {
        for parsed_unit in parsed {
            let pipeline_cache::ResolvedUnit {
                unit,
                mut messages,
                cache_write,
                invalidate_cache,
                status,
                mut rejections,
            } = incremental::resolve_unit(parsed_unit, ctx)?;
            let path = unit.path.clone();
            ctx.label_records(&path, &mut messages);
            rejections.merge(&crate::finalization::retain_source_eligible_messages(
                &mut messages,
            ));
            let cache_write =
                cache_write.map(|plan| Box::new(plan.with_rejections(rejections.clone())));
            let cache_write_outcome = pipeline_cache::write_cache(cache_write, ctx, &messages);
            let claims = unit
                .claude_ownership
                .as_ref()
                .map(|ownership| ownership.claims(ctx.cancellation()));
            if let Some(claims) = claims {
                for (path, status, rejections) in &claims.health {
                    if self.ownership_health.insert(path.clone()) {
                        ctx.record_health(path.clone(), status.clone(), rejections.clone());
                    }
                }
            }
            let owned_transcript = claims.is_some_and(|claims| {
                ownership::transcript_session_id(&path)
                    .is_some_and(|session| claims.sessions.contains(session))
            });
            for message in messages {
                ctx.cancellation()
                    .check(crate::engine::AcquisitionPhase::Folding)?;
                if owned_transcript
                    || claims
                        .is_some_and(|claims| claims.sessions.contains(message.session_id.as_ref()))
                {
                    continue;
                }
                if message.claude_cost_snapshot.is_some() {
                    self.cost_states.push(self.health.len(), message);
                    continue;
                }
                self.merged
                    .push(self.health.len(), message)
                    .map_err(crate::integrations::InputPipelineError::ClaudeReconciliation)?;
            }
            self.health.push((unit.path.clone(), status, rejections));

            if cache_write_outcome == pipeline_cache::CacheWriteOutcome::NotPlanned
                && invalidate_cache
            {
                ctx.input_cache.remove(&path, unit.decoder.version());
            }
        }
        Ok(())
    }

    fn finish(
        mut self,
        ctx: &mut FoldContext<'_>,
        sink: &mut BoundUsageSink<'_>,
    ) -> Result<(), crate::integrations::InputPipelineError> {
        let mut messages = Vec::new();
        let mut input_index = 0;
        self.cost_states
            .validate(|owner, reason| self.health[owner].2.record(reason));
        for entry in self
            .merged
            .into_records()
            .map_err(crate::integrations::InputPipelineError::ClaudeReconciliation)?
        {
            ctx.cancellation()
                .check(crate::engine::AcquisitionPhase::Folding)?;
            let (next_input, message) =
                entry.map_err(crate::integrations::InputPipelineError::ClaudeReconciliation)?;
            if input_index != next_input {
                Self::emit(
                    &mut messages,
                    &mut self.health[input_index].2,
                    ctx,
                    sink,
                    Some(&mut self.cost_states),
                );
                input_index = next_input;
            }
            messages.push(message);
        }
        if !messages.is_empty() {
            Self::emit(
                &mut messages,
                &mut self.health[input_index].2,
                ctx,
                sink,
                Some(&mut self.cost_states),
            );
        }
        for (owner, message) in self.cost_states.into_records() {
            ctx.cancellation()
                .check(crate::engine::AcquisitionPhase::Folding)?;
            messages.push(message);
            Self::emit(&mut messages, &mut self.health[owner].2, ctx, sink, None);
        }
        for (path, status, rejections) in self.health {
            ctx.record_health(path, status, rejections);
        }
        Ok(())
    }

    fn emit(
        messages: &mut Vec<crate::records::UsageRecord>,
        rejections: &mut crate::input_health::RejectionSummary,
        ctx: &FoldContext<'_>,
        sink: &mut BoundUsageSink<'_>,
        mut snapshots: Option<&mut cost_state::CostStateReconciliation>,
    ) {
        // Maxima from valid records may together overflow; revalidate before
        // pricing. Shards retain each input's unmerged source observations.
        rejections.merge(&crate::finalization::retain_source_eligible_messages(
            messages,
        ));
        rejections.merge(&crate::finalization::price_source_eligible_messages_with(
            messages,
            &ctx.model_mappings,
            |message| {
                let Some(states) = &mut snapshots else {
                    return ctx.pricing.apply(message);
                };
                // Detail outside the report can reduce an in-range snapshot.
                let pricing = if message.model_id.as_ref()
                    == crate::model_aliases::CLAUDE_HAIKU_55_MODEL_ID
                {
                    ctx.pricing.across_dates()
                } else {
                    ctx.pricing
                };
                let result = pricing.apply(message);
                // Pricing failures still account for observed token overlap.
                states.subtract_transcript(message);
                result
            },
        ));
        rejections.merge(&pipeline_cache::emit_messages(messages.drain(..), sink));
    }
}

pub(crate) static DRIVER: Driver = Driver;

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::input_health::InputHealth;
    use crate::input_record_cache;
    use crate::integrations::{integration_for, IntegrationDriver};

    fn write_file(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn scan_context<'a>(
        home_dir: &'a Path,
        settings: &'a crate::scanner::ScannerSettings,
    ) -> DiscoveryContext<'a> {
        DiscoveryContext {
            client: ClientId::Claude,
            home_dir,
            client_roots: crate::ClientRootOverrides::default(),
            scanner_settings: settings,
            cancellation: crate::engine::AcquisitionCancellation::default(),
        }
    }

    fn discover_unit(home_dir: &Path, path: &Path) -> DiscoveredInput {
        let settings = crate::scanner::ScannerSettings::default();
        DRIVER
            .discover_inputs(&scan_context(home_dir, &settings))
            .unwrap()
            .into_iter()
            .find(|unit| unit.path == path)
            .unwrap_or_else(|| panic!("Claude input was not discovered: {}", path.display()))
    }

    fn binding() -> crate::integrations::IntegrationBinding {
        integration_for(ClientId::Claude)
    }

    fn decoder() -> DecoderKind {
        DecoderKind::plain(DecoderId::Claude)
    }

    fn input_unit(path: PathBuf, home_dir: PathBuf) -> DiscoveredInput {
        let resolver = Arc::new(decode::ClaudeProjectResolver::new(Some(&home_dir)));
        DiscoveredInput::claude_code(path, home_dir, decoder())
            .with_claude_project_resolver(resolver)
    }

    fn input_health(parsed: &ParsedUnit) -> InputHealth {
        InputHealth {
            client: ClientId::Claude,
            path: parsed.unit.path.clone(),
            status: parsed.health.status.clone(),
            rejections: parsed.health.rejections.clone(),
        }
    }

    fn fold_parsed(
        parsed: Vec<ParsedUnit>,
        cache: &mut input_record_cache::InputRecordShardStore,
    ) -> Vec<crate::AttributedUsageRecord> {
        let binding = binding();
        let mut messages = Vec::new();
        let mut sink = BoundUsageSink::new(binding, &mut messages);
        DRIVER
            .fold(
                parsed,
                &mut FoldContext::new(binding, cache, None),
                &mut sink,
            )
            .unwrap();
        assert!(messages
            .iter()
            .all(|message| message.client == ClientId::Claude));
        messages
    }

    fn scan_and_fold(
        unit: DiscoveredInput,
        cache: &mut input_record_cache::InputRecordShardStore,
    ) -> (Vec<crate::AttributedUsageRecord>, InputHealth) {
        scan_execution_and_fold(crate::integrations::test_execute(unit), cache)
    }

    fn fold_prepared(
        units: Vec<crate::integrations::PreparedInput>,
        cache: &mut input_record_cache::InputRecordShardStore,
        pricing: Option<&crate::pricing::PricingService>,
    ) -> (
        Vec<crate::AttributedUsageRecord>,
        crate::input_health::DataHealth,
    ) {
        let mut batches = ParsedBatchInput::new(binding(), units);
        let mut output = Vec::new();
        let mut ctx = FoldContext::new(binding(), cache, pricing);
        DRIVER
            .fold_batches(
                &mut batches,
                &mut ctx,
                &mut BoundUsageSink::new(binding(), &mut output),
            )
            .unwrap();
        (output, ctx.take_health())
    }

    fn scan_execution_and_fold(
        unit: crate::integrations::ExecutionInput,
        cache: &mut input_record_cache::InputRecordShardStore,
    ) -> (Vec<crate::AttributedUsageRecord>, InputHealth) {
        let parsed = DRIVER.parse_inputs(vec![unit], &ParseContext::uncancelled());
        let health = input_health(&parsed[0]);
        let messages = fold_parsed(parsed, cache);
        (messages, health)
    }

    fn fold_cache_hit(
        parsed: ParsedUnit,
        cache: &mut input_record_cache::InputRecordShardStore,
    ) -> (Vec<crate::AttributedUsageRecord>, InputHealth) {
        let health = input_health(&parsed);
        let messages = fold_parsed(vec![parsed], cache);
        (messages, health)
    }

    fn finalized(
        mut messages: Vec<crate::records::UsageRecord>,
    ) -> Vec<crate::AttributedUsageRecord> {
        crate::finalization::test_support::finalize_message_identities(&mut messages);
        messages
            .into_iter()
            .map(|message| message.attribute(ClientId::Claude))
            .collect()
    }

    fn explore_parent(agent_id: &str) -> String {
        format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"toolu_explore","name":"Agent","input":{{"subagent_type":"explore"}}}}]}}}}
{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"toolu_explore","content":[{{"type":"text","text":"agentId: {agent_id}"}}]}}]}}}}"#
        )
    }

    fn sidechain(parent_session_id: &str, agent_id: &str) -> String {
        format!(
            r#"{{"type":"assistant","isSidechain":true,"sessionId":"{parent_session_id}","agentId":"{agent_id}","cwd":"project-a","timestamp":"2026-07-14T00:00:00Z","message":{{"id":"msg-{agent_id}","model":"claude-sonnet-4.6","usage":{{"input_tokens":2,"output_tokens":3}}}}}}"#
        )
    }

    #[test]
    fn claude_driver_discovers_default_transcripts_and_extra_roots() {
        let home = tempfile::TempDir::new().unwrap();
        let default_file = home.path().join(".claude/projects/project-a/default.jsonl");
        let workflow_file = home
            .path()
            .join(".claude/projects/project-a/session/subagents/workflows/wf/agent-a.jsonl");
        let transcript_file = home.path().join(".claude/transcripts/transcript.jsonl");
        let extra_root = home.path().join("extra-claude");
        let extra_file = extra_root.join("extra.jsonl");

        for path in [&default_file, &workflow_file, &transcript_file, &extra_file] {
            write_file(path, "");
        }

        let mut extra_scan_paths = BTreeMap::new();
        extra_scan_paths.insert(ClientId::Claude, vec![extra_root]);
        let settings = crate::scanner::ScannerSettings {
            extra_scan_paths,
            ..Default::default()
        };

        let units = DRIVER
            .discover_inputs(&scan_context(home.path(), &settings))
            .unwrap();
        let paths: Vec<_> = units.iter().map(|unit| unit.path.clone()).collect();
        let mut expected = vec![default_file, workflow_file, transcript_file, extra_file];
        expected.sort_unstable();

        assert_eq!(paths, expected);
        assert!(units.iter().all(|unit| matches!(
            &unit.fingerprint_policy,
            FingerprintPolicy::ClaudeCodeWithHome { .. }
        )));
    }

    #[test]
    fn claude_resolver_is_owned_by_one_discovery_and_never_crosses_homes() {
        let home_a = tempfile::TempDir::new().unwrap();
        let home_b = tempfile::TempDir::new().unwrap();
        for home in [home_a.path(), home_b.path()] {
            write_file(&home.join(".claude/projects/project/session-a.jsonl"), "");
            write_file(&home.join(".claude/projects/project/session-b.jsonl"), "");
        }

        let (units_a, units_b) = std::thread::scope(|scope| {
            let discovery_a = scope.spawn(|| {
                let settings = crate::scanner::ScannerSettings::default();
                DRIVER
                    .discover_inputs(&scan_context(home_a.path(), &settings))
                    .unwrap()
            });
            let discovery_b = scope.spawn(|| {
                let settings = crate::scanner::ScannerSettings::default();
                DRIVER
                    .discover_inputs(&scan_context(home_b.path(), &settings))
                    .unwrap()
            });
            (discovery_a.join().unwrap(), discovery_b.join().unwrap())
        });

        let resolver_a = units_a[0].claude_project_resolver().unwrap().clone();
        let resolver_b = units_b[0].claude_project_resolver().unwrap().clone();
        assert!(units_a
            .iter()
            .all(|unit| Arc::ptr_eq(unit.claude_project_resolver().unwrap(), &resolver_a)));
        assert!(units_b
            .iter()
            .all(|unit| Arc::ptr_eq(unit.claude_project_resolver().unwrap(), &resolver_b)));
        assert!(!Arc::ptr_eq(&resolver_a, &resolver_b));

        let next_a = {
            let settings = crate::scanner::ScannerSettings::default();
            DRIVER
                .discover_inputs(&scan_context(home_a.path(), &settings))
                .unwrap()
        };
        assert!(!Arc::ptr_eq(
            &resolver_a,
            next_a[0].claude_project_resolver().unwrap()
        ));

        let weak_a = Arc::downgrade(&resolver_a);
        drop(units_a);
        drop(resolver_a);
        assert!(weak_a.upgrade().is_none());
    }

    #[test]
    fn parallel_sidechains_read_shared_parent_metadata_once() {
        let home = tempfile::TempDir::new().unwrap();
        let project = home.path().join(".claude/projects/-workspace-project-a");
        let parent_path = project.join("shared-parent.jsonl");
        let child_a = project.join("shared-parent/subagents/agent-a1.jsonl");
        let child_b = project.join("shared-parent/subagents/agent-b2.jsonl");
        write_file(
            &parent_path,
            r#"{"type":"assistant","projectPath":"/workspace/project-a","message":{"content":[{"type":"tool_use","id":"toolu_a","name":"Agent","input":{"subagent_type":"explore"}},{"type":"tool_use","id":"toolu_b","name":"Agent","input":{"subagent_type":"plan"}}]}}
{"type":"user","message":{"content":[{"tool_use_id":"toolu_a","type":"tool_result","content":[{"type":"text","text":"agentId: a1"}]},{"tool_use_id":"toolu_b","type":"tool_result","content":[{"type":"text","text":"agentId: b2"}]}]}}"#,
        );
        write_file(&child_a, &sidechain("shared-parent", "a1"));
        write_file(&child_b, &sidechain("shared-parent", "b2"));

        let settings = crate::scanner::ScannerSettings::default();
        let units = DRIVER
            .discover_inputs(&scan_context(home.path(), &settings))
            .unwrap();
        let resolver = units[0].claude_project_resolver().unwrap().clone();
        let sidechains = units
            .into_iter()
            .filter(|unit| unit.path == child_a || unit.path == child_b)
            .collect::<Vec<_>>();
        assert_eq!(sidechains.len(), 2);

        let parsed = DRIVER.parse_inputs(
            crate::integrations::test_execute_all(sidechains),
            &ParseContext::uncancelled(),
        );
        let mut cache = input_record_cache::InputRecordShardStore::default();
        let messages = fold_parsed(parsed, &mut cache);
        let agents = messages
            .iter()
            .filter_map(|message| message.agent.as_deref())
            .collect::<HashSet<_>>();

        assert_eq!(agents, HashSet::from(["Claude Explore", "Claude Plan"]));
        assert!(messages
            .iter()
            .all(|message| { message.workspace_key.as_deref() == Some("/workspace/project-a") }));
        assert_eq!(resolver.parent_metadata_load_count(), 1);
    }

    #[test]
    fn parallel_sidechains_share_parent_metadata_failure_without_deadlock() {
        let home = tempfile::TempDir::new().unwrap();
        let project = home.path().join(".claude/projects/project-a");
        let parent_path = project.join("broken-parent.jsonl");
        let child_a = project.join("broken-parent/subagents/agent-a1.jsonl");
        let child_b = project.join("broken-parent/subagents/agent-b2.jsonl");
        write_file(&parent_path, "{not-json");
        write_file(&child_a, &sidechain("broken-parent", "a1"));
        write_file(&child_b, &sidechain("broken-parent", "b2"));

        let settings = crate::scanner::ScannerSettings::default();
        let units = DRIVER
            .discover_inputs(&scan_context(home.path(), &settings))
            .unwrap();
        let resolver = units[0].claude_project_resolver().unwrap().clone();
        let sidechains = units
            .into_iter()
            .filter(|unit| unit.path == child_a || unit.path == child_b)
            .collect::<Vec<_>>();

        let parsed = DRIVER.parse_inputs(
            crate::integrations::test_execute_all(sidechains),
            &ParseContext::uncancelled(),
        );

        assert_eq!(parsed.len(), 2);
        assert!(parsed
            .iter()
            .all(|unit| unit.health.rejections.total() == 1));
        assert_eq!(resolver.parent_metadata_load_count(), 1);
    }

    #[test]
    fn archived_sessions_preserve_identity_and_only_cache_complete_scans() {
        let home = tempfile::tempdir().unwrap();
        let plain = home.path().join(".claude/transcripts/conversation.jsonl");
        let archive = plain.with_extension("jsonl.zst");
        let text = r#"{"type":"assistant","timestamp":"2026-12-01T12:00:00Z","message":{"model":"claude-sonnet-4","usage":{"input_tokens":12,"output_tokens":3}}}"#;
        write_file(&plain, text);
        let mut data = zstd::encode_all(format!("{text}\n").as_bytes(), 1).unwrap();
        std::fs::write(&archive, &data).unwrap();
        let discover = || {
            DRIVER
                .discover_inputs(&scan_context(home.path(), &Default::default()))
                .unwrap()
        };
        let units = discover();
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].path, plain);
        std::fs::remove_file(plain).unwrap();
        let unit = discover_unit(home.path(), &archive);
        let mut cache = input_record_cache::InputRecordShardStore::default();
        let (records, health) = scan_and_fold(unit.clone(), &mut cache);
        assert_eq!(health.rejections.total(), 0);
        assert_eq!(records[0].tokens.total(), 15);
        assert_eq!(records[0].session_id.as_ref(), "conversation");
        let crate::integrations::CacheHitPlan::Hit(hit) = DRIVER
            .plan_cache_hit(crate::integrations::test_prepare(unit.clone()), &cache)
            .unwrap()
        else {
            panic!("archive should be cached")
        };
        assert_eq!(fold_cache_hit(hit, &mut cache).0.len(), 1);
        data.extend_from_slice(b"broken frame");
        std::fs::write(&archive, data).unwrap();
        let (records, health) = scan_and_fold(unit.clone(), &mut cache);
        assert_eq!(records.len(), 1);
        assert!(matches!(
            health.status,
            crate::input_health::InputStatus::Partial { .. }
        ));
        assert!(cache
            .get_meta(&archive, unit.decoder.version())
            .unwrap()
            .is_none());
    }

    #[test]
    fn compressed_parent_supplies_agent_identity_to_archived_child() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join(".claude/projects/project-a");
        let path = project.join("agent-abc1.jsonl.zst");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            &path,
            zstd::encode_all(sidechain("main", "abc1").as_bytes(), 1).unwrap(),
        )
        .unwrap();
        let parent = project.join("main.jsonl.zst");
        std::fs::write(
            &parent,
            zstd::encode_all(explore_parent("abc1").as_bytes(), 1).unwrap(),
        )
        .unwrap();
        let unit = discover_unit(home.path(), &path);
        assert!(unit.digest_paths().contains(&parent));
        assert!(unit
            .digest_paths()
            .contains(&project.join("agent-abc1.meta.json")));
        let (records, _) = scan_and_fold(unit, &mut Default::default());
        assert_eq!(records[0].agent.as_deref(), Some("Claude Explore"));
        assert_eq!(ownership::transcript_session_id(&parent), Some("main"));
    }

    #[test]
    fn claude_unit_digest_paths_include_meta_sidecar() {
        let home = tempfile::TempDir::new().unwrap();
        let session_path = home
            .path()
            .join(".claude/projects/project-a/session-1.jsonl");
        write_file(&session_path, "");
        let unit = input_unit(session_path.clone(), home.path().to_path_buf());

        let mut digest_paths = unit.digest_paths();
        digest_paths.sort_unstable();
        let mut expected = vec![
            session_path.clone(),
            session_path.with_file_name("session-1.meta.json"),
        ];
        expected.sort_unstable();

        assert_eq!(digest_paths, expected);
    }

    #[test]
    fn claude_tier2_digest_paths_keep_meta_and_parent_session() {
        let home = tempfile::TempDir::new().unwrap();
        let project = home.path().join(".claude/projects/project-a");
        let session_path = project.join("parent-mirror/subagents/agent-mirror1.jsonl");
        let parent_path = project.join("parent-mirror.jsonl");
        write_file(&session_path, &sidechain("parent-mirror", "mirror1"));

        let unit = discover_unit(home.path(), &session_path);
        let mut digest_paths = unit.digest_paths();
        digest_paths.sort_unstable();
        let mut expected = vec![
            session_path.clone(),
            session_path.with_file_name("agent-mirror1.meta.json"),
            parent_path.with_extension("jsonl.zst"),
            parent_path,
        ];
        expected.sort_unstable();

        assert_eq!(digest_paths, expected);
    }

    #[test]
    fn claude_cross_file_split_survives_batches_cache_hits_and_repricing() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        pool.install(|| {
            for reverse in [false, true] {
                for input in [0, 265] {
                    let home = tempfile::tempdir().unwrap();
                    let cache_dir = tempfile::tempdir().unwrap();
                    let make = |usage| serde_json::json!({
                        "type": "assistant", "cwd": "/project", "sessionId": "session",
                        "timestamp": "2026-09-21T10:00:00Z", "requestId": "request",
                        "message": {"id": "message", "model": "claude-sonnet-4.6", "usage": usage}
                    }).to_string();
                    let snapshot = make(serde_json::json!({"input_tokens": 42494, "output_tokens": 150}));
                    let split = make(serde_json::json!({"input_tokens": input, "cache_read_input_tokens": 42000, "output_tokens": 120}));
                    let paths = [home.path().join("a.jsonl"), home.path().join("b.jsonl")];
                    let contents = if reverse { [&split, &snapshot] } else { [&snapshot, &split] };
                    for (path, content) in paths.iter().zip(contents) { write_file(path, content); }
                    let units = paths.iter().map(|path| {
                        crate::integrations::test_prepare(input_unit(path.clone(), home.path().to_path_buf()))
                    }).collect::<Vec<_>>();
                    let run = |cache: &mut input_record_cache::InputRecordShardStore, rate| {
                        let pricing = crate::pricing::PricingService::new(
                            std::collections::HashMap::from([("claude-sonnet-4.6".to_string(), crate::pricing::ModelPricing {
                                input_cost_per_token: Some(rate),
                                output_cost_per_token: Some(2.0 * rate),
                                cache_read_input_token_cost: Some(rate / 10.0),
                                ..Default::default()
                            })]), std::collections::HashMap::new(),
                        );
                        let (output, health) = fold_prepared(units.clone(), cache, Some(&pricing));
                        assert_eq!(health.clean_inputs(), 2);
                        output
                    };
                    let mut cache = input_record_cache::InputRecordShardStore::with_cache_dir(cache_dir.path());
                    let cold = run(&mut cache, 0.001);
                    assert_eq!(cold.len(), 1);
                    assert_eq!(cold[0].tokens.input, input);
                    assert_eq!(cold[0].tokens.cache_read, 42000);
                    assert_eq!(cold[0].tokens.output, 150);
                    assert!(cold[0].claude_input_is_split);
                    let expected_cost = input as f64 * 0.001 + 150.0 * 0.002 + 42000.0 * 0.0001;
                    assert!((cold[0].cost - expected_cost).abs() < 1e-9);
                    cache.save_if_dirty().unwrap();

                    let mut cache = input_record_cache::InputRecordShardStore::with_cache_dir(cache_dir.path());
                    for unit in &units {
                        assert!(matches!(DRIVER.plan_cache_hit(unit.clone(), &cache).unwrap(), crate::integrations::CacheHitPlan::Hit(_)));
                    }
                    assert_eq!(run(&mut cache, 0.001), cold);
                    assert!((run(&mut cache, 0.002)[0].cost - expected_cost * 2.0).abs() < 1e-9);

                    // A changed second input combines a current parse with a warm shard.
                    write_file(&paths[1], &format!("{}\n", contents[1]));
                    let changed = crate::integrations::test_prepare(input_unit(paths[1].clone(), home.path().to_path_buf()));
                    let first = match DRIVER.plan_cache_hit(units[0].clone(), &cache).unwrap() {
                        crate::integrations::CacheHitPlan::Hit(parsed) => parsed,
                        _ => panic!("first input must remain a cache hit"),
                    };
                    let mut second = DRIVER.parse_inputs(vec![changed.into_lookup_miss()], &ParseContext::uncancelled());
                    let mixed = fold_parsed(vec![first, second.remove(0)], &mut cache);
                    assert_eq!(mixed.len(), 1);
                    assert_eq!(mixed[0].tokens, cold[0].tokens);
                    assert!(mixed[0].claude_input_is_split);
                }
            }
        });
    }

    #[test]
    fn claude_cost_state_counts_background_haiku_without_recounting_transcripts() {
        let home = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let path = home.path().join("session.jsonl");
        let assistant = |model, id, input, output| {
            serde_json::json!({
                "type": "assistant", "cwd": "/project", "sessionId": "session",
                "timestamp": "2026-10-09T10:00:00Z",
                "message": {"id": id, "model": model, "usage": {
                    "input_tokens": input, "output_tokens": output
                }}
            })
            .to_string()
        };
        let snapshot = |input| {
            serde_json::json!({
            "type": "cost-state", "sessionId": "session", "startTime": 1791532800000_i64,
            "modelUsage": {
                "claude-haiku-5-5": {"inputTokens": input, "outputTokens": 17,
                    "thinkingTokens": 10, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0},
                "claude-opus-5-5[1m]": {"inputTokens": 100, "outputTokens": 20,
                    "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0}
            }
        }).to_string()
        };
        write_file(
            &path,
            &[
                assistant("claude-haiku-4-5-20251001", "old-haiku", 10, 5),
                assistant("claude-opus-5-5", "opus", 100, 20),
                assistant("claude-opus-5-5", "opus", 100, 20),
                snapshot(2000),
                snapshot(1211),
                snapshot(1211),
            ]
            .join("\n"),
        );
        let unit = crate::integrations::test_prepare(input_unit(path, home.path().to_owned()));
        let mut cold = None;
        for _ in 0..2 {
            let mut cache =
                input_record_cache::InputRecordShardStore::with_cache_dir(cache_dir.path());
            let (records, health) = fold_prepared(vec![unit.clone()], &mut cache, None);
            assert_eq!(health.rejected_records(), 0);
            assert_eq!(records.len(), 3);
            let haiku = records
                .iter()
                .find(|r| r.model_id.as_ref() == "claude-haiku-5.5")
                .unwrap();
            assert_eq!(haiku.raw_model_id.as_ref(), "claude-haiku-5-5");
            assert_eq!(haiku.tokens.input, 1211);
            assert_eq!(haiku.tokens.output, 17);
            assert_eq!(haiku.tokens.reasoning, 0);
            assert_eq!(haiku.message_count, 0);
            assert!(!haiku.is_turn_start);
            assert_eq!(haiku.timestamp, 1791532800000);
            assert!(records
                .iter()
                .any(|r| r.model_id.as_ref() == "claude-haiku-4.5"));
            assert_eq!(records.iter().map(|r| r.tokens.total()).sum::<i64>(), 1363);
            if let Some(expected) = &cold {
                assert_eq!(&records, expected);
            }
            cold = Some(records);
            cache.save_if_dirty().unwrap();
        }
    }

    #[test]
    fn claude_merged_overflow_rejects_only_its_owner_on_cold_and_warm_scans() {
        let home = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let line = |id, input, output| {
            serde_json::json!({
                "type": "assistant", "cwd": "/project", "timestamp": "2026-09-21T10:00:00Z",
                "message": {"id": id, "model": "claude-sonnet-4.6", "usage": {
                    "input_tokens": input, "output_tokens": output
                }}
            })
            .to_string()
        };
        let paths = [
            home.path().join("first.jsonl"),
            home.path().join("second.jsonl"),
        ];
        write_file(&paths[0], &line("overflow", i64::MAX - 20, 1));
        write_file(
            &paths[1],
            &[line("overflow", 1, 30), line("independent", 10, 5)].join("\n"),
        );
        let units: Vec<_> = paths
            .iter()
            .map(|path| {
                crate::integrations::test_prepare(input_unit(
                    path.clone(),
                    home.path().to_path_buf(),
                ))
            })
            .collect();

        for warm in [false, true] {
            let mut cache =
                input_record_cache::InputRecordShardStore::with_cache_dir(cache_dir.path());
            if warm {
                for unit in &units {
                    assert!(matches!(
                        DRIVER.plan_cache_hit(unit.clone(), &cache).unwrap(),
                        crate::integrations::CacheHitPlan::Hit(_)
                    ));
                }
            }
            let (records, health) = fold_prepared(units.clone(), &mut cache, None);
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].tokens.total(), 15);
            assert_eq!(health.clean_inputs(), 1);
            assert_eq!(health.degraded_inputs(), 1);
            assert_eq!(health.inputs().len(), 1);
            assert_eq!(health.inputs()[0].path, paths[0]);
            assert_eq!(health.inputs()[0].rejections.total(), 1);
            assert_eq!(
                health.inputs()[0].rejections.entries().next().unwrap().key,
                "invalid-usage-record"
            );
            cache.save_if_dirty().unwrap();
        }
    }

    #[test]
    fn claude_driver_output_matches_parser_and_dedupes_keys() {
        let home = tempfile::TempDir::new().unwrap();
        let session_path = home.path().join(".claude/projects/project-a/session.jsonl");
        write_file(
            &session_path,
            r#"{"type":"assistant","timestamp":"2024-12-01T10:00:00.000Z","requestId":"req_001","message":{"id":"msg_001","model":"claude-sonnet-4.6","usage":{"input_tokens":100,"output_tokens":50}}}
{"type":"assistant","timestamp":"2024-12-01T10:00:01.000Z","requestId":"req_001","message":{"id":"msg_001","model":"claude-sonnet-4.6","usage":{"input_tokens":100,"output_tokens":50}}}"#,
        );

        let mut cache = input_record_cache::InputRecordShardStore::default();
        let unit = input_unit(session_path.clone(), home.path().to_path_buf());
        let parsed = DRIVER.parse_inputs(
            crate::integrations::test_execute_all(vec![unit]),
            &ParseContext::uncancelled(),
        );
        let actual = fold_parsed(parsed, &mut cache);

        let expected = finalized(
            decode::parse_claude_file_with_home(&session_path, Some(home.path()))
                .unwrap()
                .messages,
        );
        assert!(actual
            .iter()
            .all(|message| message.client == ClientId::Claude));
        assert_eq!(actual, expected);
        assert_eq!(actual.len(), 1);
    }

    #[test]
    fn claude_driver_marks_unknown_malformed_event_partial() {
        let home = tempfile::TempDir::new().unwrap();
        let session_path = home.path().join(".claude/projects/project-a/broken.jsonl");
        write_file(
            &session_path,
            r#"{"type":"assistant","timestamp":"2026-07-14T00:00:00Z","message":{"model":"claude-sonnet-4.6","usage":{"input_tokens":10,"output_tokens":1}}}
{not-json
"#,
        );
        let unit = input_unit(session_path.clone(), home.path().to_path_buf());
        let decoder_version = unit.decoder.version();

        let parsed = DRIVER.parse_inputs(
            crate::integrations::test_execute_all(vec![unit]),
            &ParseContext::uncancelled(),
        );

        assert_eq!(parsed.len(), 1);
        let health = input_health(&parsed[0]);
        assert_eq!(health.client, ClientId::Claude);
        assert_eq!(health.path, session_path);
        assert!(matches!(
            health.status,
            crate::input_health::InputStatus::Partial { .. }
        ));
        assert_eq!(health.rejections.total(), 1);
        assert_eq!(
            health.rejections.entries().next().unwrap().key,
            "malformed-record"
        );
        let failure = health.status.failure().expect("input must be partial");
        assert_eq!(failure.operation, "decode Claude session line");
        assert!(failure.message.contains("line 2"));

        let mut cache = input_record_cache::InputRecordShardStore::default();
        let messages = fold_parsed(parsed, &mut cache);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].client, ClientId::Claude);
        assert_eq!(messages[0].tokens.input, 10);
        assert!(cache
            .get_meta(&session_path, decoder_version)
            .unwrap()
            .is_none());
    }

    #[test]
    fn claude_warm_cache_keeps_negative_usage_rejected() {
        let home = tempfile::TempDir::new().unwrap();
        let cache_dir = tempfile::TempDir::new().unwrap();
        let session_path = home.path().join(".claude/projects/project-a/health.jsonl");
        write_file(
            &session_path,
            r#"{"type":"assistant","cwd":"project-a","timestamp":"2026-07-14T00:00:00Z","message":{"model":"claude-sonnet-4.6","usage":{"input_tokens":10,"output_tokens":1}}}
{"type":"assistant","timestamp":"2026-07-14T00:00:01Z","message":{"model":"claude-sonnet-4.6","usage":{"input_tokens":99,"output_tokens":-9}}}
{"type":"assistant","timestamp":"2026-07-14T00:00:02Z","message":{"model":"claude-sonnet-4.6","usage":{"input_tokens":20,"output_tokens":2}}}"#,
        );
        let unit = input_unit(session_path.clone(), home.path().to_path_buf())
            .prepare_snapshot()
            .unwrap();
        let mut cache = input_record_cache::InputRecordShardStore::with_cache_dir(cache_dir.path());

        let cold = DRIVER.parse_inputs(
            vec![unit.clone().into_lookup_miss()],
            &ParseContext::uncancelled(),
        );
        assert_eq!(cold[0].health.rejections.total(), 1);
        let messages = fold_parsed(cold, &mut cache);
        assert_eq!(messages.len(), 2);
        cache.save_if_dirty().unwrap();

        let mut warm_cache =
            input_record_cache::InputRecordShardStore::with_cache_dir(cache_dir.path());
        let planned = DRIVER.plan_cache_hit(unit, &warm_cache).unwrap();
        let crate::integrations::CacheHitPlan::Hit(warm) = planned else {
            panic!("unchanged Claude input must use its complete cached scan");
        };
        let health = input_health(&warm);
        assert!(matches!(
            health.status,
            crate::input_health::InputStatus::Complete
        ));
        assert_eq!(health.rejections.total(), 1);
        assert_eq!(
            health.rejections.entries().next().unwrap().key,
            "malformed-record"
        );
        let warm_messages = fold_parsed(vec![warm], &mut warm_cache);
        assert_eq!(warm_messages, messages);
        assert!(warm_messages
            .iter()
            .all(|message| message.tokens.output >= 0));
    }

    #[test]
    fn external_project_resolution_is_not_cached() {
        let home = tempfile::TempDir::new().unwrap();
        let session_path = home
            .path()
            .join(".claude/projects/-home-tester-external-project/session.jsonl");
        write_file(
            &session_path,
            r#"{"type":"assistant","timestamp":"2026-07-14T00:00:00Z","message":{"model":"claude-sonnet-4.6","usage":{"input_tokens":10,"output_tokens":1}}}"#,
        );

        let unit = discover_unit(home.path(), &session_path);
        let decoder_version = unit.decoder.version();
        let mut cache = input_record_cache::InputRecordShardStore::default();
        let (unresolved, _) = scan_and_fold(unit, &mut cache);
        assert_eq!(
            unresolved[0].workspace_key.as_deref(),
            Some("-home-tester-external-project")
        );
        assert!(cache
            .get_meta(&session_path, decoder_version)
            .unwrap()
            .is_none());

        write_file(
            &home.path().join(".claude/history.jsonl"),
            r#"{"project":"/home/tester/external-project"}"#,
        );
        let unit = discover_unit(home.path(), &session_path);
        let crate::integrations::CacheHitPlan::Miss(miss) = DRIVER
            .plan_cache_hit(crate::integrations::test_prepare(unit), &cache)
            .unwrap()
        else {
            panic!("external project metadata must be re-evaluated");
        };
        let (resolved, _) = scan_execution_and_fold(miss, &mut cache);
        assert_eq!(
            resolved[0].workspace_key.as_deref(),
            Some("/home/tester/external-project")
        );
        assert!(cache
            .get_meta(&session_path, decoder_version)
            .unwrap()
            .is_none());
    }

    #[test]
    fn nested_tier2_parent_change_invalidates_child_then_hits_warm() {
        let home = tempfile::TempDir::new().unwrap();
        let project = home.path().join(".claude/projects/-workspace-project-a");
        let parent_path = project.join("parent-nested.jsonl");
        let child_path = project.join("parent-nested/subagents/agent-nested1.jsonl");
        write_file(&parent_path, "{not-json");
        write_file(
            &child_path,
            &format!(
                "{}\n",
                sidechain("parent-nested", "nested1").replace(",\"cwd\":\"project-a\"", "")
            ),
        );

        let unit = discover_unit(home.path(), &child_path);
        assert!(unit.digest_paths().contains(&parent_path));
        let mut cache = input_record_cache::InputRecordShardStore::default();

        let (cold_messages, cold_health) = scan_and_fold(unit.clone(), &mut cache);
        assert_eq!(cold_messages[0].agent.as_deref(), Some("Claude Subagent"));
        assert_eq!(cold_health.rejections.total(), 1);

        write_file(
            &parent_path,
            &format!(
                "{{\"type\":\"system\",\"cwd\":\"/workspace/project-a\"}}\n{}",
                explore_parent("nested1")
            ),
        );
        let fresh_unit = discover_unit(home.path(), &child_path);
        let crate::integrations::CacheHitPlan::Miss(miss) = DRIVER
            .plan_cache_hit(
                crate::integrations::test_prepare(fresh_unit.clone()),
                &cache,
            )
            .unwrap()
        else {
            panic!("changing a Tier 2 parent must invalidate the child cache shard");
        };
        let (fresh_messages, fresh_health) = scan_execution_and_fold(miss, &mut cache);
        assert_eq!(fresh_messages[0].agent.as_deref(), Some("Claude Explore"));
        assert_eq!(fresh_health.rejections.total(), 0);

        assert!(cache
            .get_meta(&child_path, fresh_unit.decoder.version())
            .unwrap()
            .unwrap()
            .claude_checkpoint
            .is_some());
        let warm_unit = discover_unit(home.path(), &child_path);
        let resolver = warm_unit.claude_project_resolver().unwrap().clone();
        let crate::integrations::CacheHitPlan::Hit(warm) = DRIVER
            .plan_cache_hit(crate::integrations::test_prepare(warm_unit), &cache)
            .unwrap()
        else {
            panic!("unchanged child and Tier 2 parent must hit the cache");
        };
        let (warm_messages, warm_health) = fold_cache_hit(warm, &mut cache);
        assert_eq!(warm_messages[0].agent.as_deref(), Some("Claude Explore"));
        assert_eq!(warm_health.rejections.total(), 0);
        assert_eq!(resolver.parent_metadata_load_count(), 0);
    }

    #[test]
    fn flat_tier2_parent_change_invalidates_child_then_hits_warm() {
        let home = tempfile::TempDir::new().unwrap();
        let project = home.path().join(".claude/projects/project-a");
        let parent_path = project.join("parent-flat.jsonl");
        let child_path = project.join("agent-flat1.jsonl");
        write_file(&parent_path, "{not-json");
        write_file(&child_path, &sidechain("parent-flat", "flat1"));

        let unit = discover_unit(home.path(), &child_path);
        assert!(unit.digest_paths().contains(&parent_path));
        let mut cache = input_record_cache::InputRecordShardStore::default();
        let (cold_messages, cold_health) = scan_and_fold(unit.clone(), &mut cache);
        assert_eq!(cold_messages[0].agent.as_deref(), Some("Claude Subagent"));
        assert_eq!(cold_health.rejections.total(), 1);

        write_file(&parent_path, &explore_parent("flat1"));
        let fresh_unit = discover_unit(home.path(), &child_path);
        let crate::integrations::CacheHitPlan::Miss(miss) = DRIVER
            .plan_cache_hit(
                crate::integrations::test_prepare(fresh_unit.clone()),
                &cache,
            )
            .unwrap()
        else {
            panic!("changing a flat Tier 2 parent must invalidate the child cache shard");
        };
        let (fresh_messages, fresh_health) = scan_execution_and_fold(miss, &mut cache);
        assert_eq!(fresh_messages[0].agent.as_deref(), Some("Claude Explore"));
        assert_eq!(fresh_health.rejections.total(), 0);

        assert!(matches!(
            DRIVER
                .plan_cache_hit(crate::integrations::test_prepare(fresh_unit), &cache)
                .unwrap(),
            crate::integrations::CacheHitPlan::Hit(_)
        ));
    }

    #[test]
    fn missing_tier2_parent_addition_invalidates_child() {
        let home = tempfile::TempDir::new().unwrap();
        let project = home.path().join(".claude/projects/project-a");
        let parent_path = project.join("parent-later.jsonl");
        let child_path = project.join("parent-later/subagents/agent-later1.jsonl");
        write_file(&child_path, &sidechain("parent-later", "later1"));

        let unit = discover_unit(home.path(), &child_path);
        let inventory_unit = crate::integrations::test_prepare(unit.clone());
        let parent_absent_inventory = inventory_unit.inventory_signature_digest();
        let mut cache = input_record_cache::InputRecordShardStore::default();
        let (cold_messages, cold_health) = scan_and_fold(unit.clone(), &mut cache);
        assert_eq!(cold_messages[0].agent.as_deref(), Some("Claude Subagent"));
        assert_eq!(cold_health.rejections.total(), 0);

        write_file(&parent_path, &explore_parent("later1"));
        let inventory_unit = crate::integrations::test_prepare(unit.clone());
        assert_ne!(
            parent_absent_inventory,
            inventory_unit.inventory_signature_digest()
        );
        assert!(matches!(
            DRIVER
                .plan_cache_hit(crate::integrations::test_prepare(unit), &cache)
                .unwrap(),
            crate::integrations::CacheHitPlan::Miss(_)
        ));
    }

    #[test]
    fn tier1_meta_excludes_parent_from_fingerprint() {
        let home = tempfile::TempDir::new().unwrap();
        let project = home.path().join(".claude/projects/project-a");
        let parent_path = project.join("parent-meta.jsonl");
        let child_path = project.join("parent-meta/subagents/agent-meta1.jsonl");
        let meta_path = child_path.with_file_name("agent-meta1.meta.json");
        write_file(&parent_path, &explore_parent("meta1"));
        write_file(&child_path, &sidechain("parent-meta", "meta1"));
        write_file(&meta_path, r#"{"agentType":"plan"}"#);

        let unit = discover_unit(home.path(), &child_path);
        assert!(!unit.digest_paths().contains(&parent_path));
        let mut cache = input_record_cache::InputRecordShardStore::default();
        let (cold_messages, _) = scan_and_fold(unit.clone(), &mut cache);
        assert_eq!(cold_messages[0].agent.as_deref(), Some("Claude Plan"));

        write_file(&parent_path, "{malformed-after-tier1");
        assert!(matches!(
            DRIVER
                .plan_cache_hit(crate::integrations::test_prepare(unit), &cache)
                .unwrap(),
            crate::integrations::CacheHitPlan::Hit(_)
        ));
    }

    #[test]
    fn tier1_parent_project_resolution_is_not_cached() {
        let home = tempfile::TempDir::new().unwrap();
        let project = home
            .path()
            .join(".claude/projects/-home-tester-parent-project");
        let parent_path = project.join("parent-meta.jsonl");
        let child_path = project.join("parent-meta/subagents/agent-meta1.jsonl");
        let meta_path = child_path.with_file_name("agent-meta1.meta.json");
        write_file(&parent_path, r#"{"type":"user"}"#);
        write_file(
            &child_path,
            r#"{"type":"assistant","isSidechain":true,"sessionId":"parent-meta","agentId":"meta1","timestamp":"2026-07-14T00:00:00Z","message":{"id":"msg-meta1","model":"claude-sonnet-4.6","usage":{"input_tokens":2,"output_tokens":3}}}"#,
        );
        write_file(&meta_path, r#"{"agentType":"plan"}"#);

        let unit = discover_unit(home.path(), &child_path);
        assert!(!unit.digest_paths().contains(&parent_path));
        let decoder_version = unit.decoder.version();
        let mut cache = input_record_cache::InputRecordShardStore::default();
        let (unresolved, _) = scan_and_fold(unit, &mut cache);
        assert_eq!(
            unresolved[0].workspace_key.as_deref(),
            Some("-home-tester-parent-project")
        );
        assert!(cache
            .get_meta(&child_path, decoder_version)
            .unwrap()
            .is_none());

        write_file(
            &parent_path,
            r#"{"type":"user","cwd":"/home/tester/parent-project"}"#,
        );
        let unit = discover_unit(home.path(), &child_path);
        let crate::integrations::CacheHitPlan::Miss(miss) = DRIVER
            .plan_cache_hit(crate::integrations::test_prepare(unit), &cache)
            .unwrap()
        else {
            panic!("an unfingerprinted parent project path must be re-evaluated");
        };
        let (resolved, _) = scan_execution_and_fold(miss, &mut cache);
        assert_eq!(
            resolved[0].workspace_key.as_deref(),
            Some("/home/tester/parent-project")
        );
        assert!(cache
            .get_meta(&child_path, decoder_version)
            .unwrap()
            .is_none());
    }

    #[test]
    fn tier2_warm_hit_reads_no_parent_bytes() {
        let home = tempfile::TempDir::new().unwrap();
        let project = home.path().join(".claude/projects/project-a");
        let parent_path = project.join("parent-warm.jsonl");
        let child_path = project.join("parent-warm/subagents/agent-warm1.jsonl");
        write_file(&parent_path, &explore_parent("warm1"));
        write_file(&child_path, &sidechain("parent-warm", "warm1"));

        let unit = discover_unit(home.path(), &child_path);
        let mut cache = input_record_cache::InputRecordShardStore::default();
        let _ = scan_and_fold(unit.clone(), &mut cache);
        input_record_cache::reset_input_read_stats(&parent_path);

        assert!(matches!(
            DRIVER
                .plan_cache_hit(crate::integrations::test_prepare(unit), &cache)
                .unwrap(),
            crate::integrations::CacheHitPlan::Hit(_)
        ));
        assert_eq!(
            input_record_cache::get_input_read_stats(&parent_path),
            input_record_cache::InputReadStats::default()
        );
    }

    #[test]
    fn unresolved_flat_sidechain_disables_only_its_record_cache() {
        let home = tempfile::TempDir::new().unwrap();
        let project = home.path().join(".claude/projects/project-a");
        let unresolved = project.join("agent-unresolved.jsonl");
        let regular = project.join("regular.jsonl");
        write_file(&unresolved, "{not-json");
        write_file(&regular, "{not-json");

        let settings = crate::scanner::ScannerSettings::default();
        let units = DRIVER
            .discover_inputs(&scan_context(home.path(), &settings))
            .expect("one unresolved flat sidechain must not fail Claude discovery");
        let unresolved_unit = units.iter().find(|unit| unit.path == unresolved).unwrap();
        let regular_unit = units.iter().find(|unit| unit.path == regular).unwrap();

        assert_eq!(
            unresolved_unit.fingerprint_policy,
            FingerprintPolicy::NoRecordCache
        );
        assert!(matches!(
            regular_unit.fingerprint_policy,
            FingerprintPolicy::ClaudeCodeWithHome { .. }
        ));
    }
}
