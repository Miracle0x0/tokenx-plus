pub(crate) mod decode;
mod transcript;

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rayon::prelude::*;

use crate::input_health::InputFailure;
use crate::input_record_cache::{DecoderId, RelatedInputFailurePolicy};
use crate::integrations::cache as pipeline_cache;
use crate::integrations::discover as source_discovery;
use crate::integrations::source_matchers::database;
use crate::integrations::{
    BoundUsageSink, DecoderKind, DiscoveredInput, DiscoveryContext, FingerprintPolicy, FoldContext,
    InputDiscoveryError, IntegrationDriver, ParseContext, ParsedBatchInput, ParsedUnit,
    SourceMatcher,
};

fn is_transcript(path: &Path) -> bool {
    path.ends_with(".system_generated/logs/transcript.jsonl")
        || path.ends_with(".system_generated/logs/transcript_full.jsonl")
}

fn is_subagent_descriptor(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "json")
        && path
            .parent()
            .is_some_and(|dir| dir.ends_with(".system_generated/subagents"))
}

#[derive(Default)]
struct ChildSession {
    agent: Option<Arc<str>>,
}

impl ChildSession {
    fn new(type_name: Option<&str>) -> Self {
        Self {
            agent: type_name
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(crate::records::intern::intern),
        }
    }

    fn attribute(&self, record: &mut crate::records::UsageRecord) {
        record.is_main_session = false;
        record.agent.clone_from(&self.agent);
        record.agent_instance = Some(Arc::clone(&record.session_id));
    }
}

fn descend_brain(path: &Path, depth: usize) -> bool {
    match depth {
        0 | 1 => true,
        2 => path.ends_with(".system_generated"),
        3 => path.ends_with("logs"),
        _ => false,
    }
}

pub(crate) struct Driver;

impl IntegrationDriver for Driver {
    fn discover_inputs(
        &self,
        ctx: &DiscoveryContext<'_>,
    ) -> Result<Vec<DiscoveredInput>, InputDiscoveryError> {
        let client = ctx.client;
        let roots = [
            ".gemini/antigravity-cli",
            ".gemini/antigravity",
            ".gemini/antigravity-ide",
            ".gemini/antigravity-insiders",
            ".gemini/antigravity-acp",
        ]
        .map(|root| ctx.home_dir.join(root));
        let mut databases = source_discovery::scan_roots(
            ctx,
            roots.iter().map(|root| root.join("conversations")),
            SourceMatcher::new(database),
        )?;
        let mut transcripts = Vec::new();
        let mut descriptor_dirs = Vec::new();
        for root in roots.iter().map(|root| root.join("brain")) {
            transcripts.extend(
                crate::scanner::scan_directory(
                    &root,
                    is_transcript,
                    |dir, depth| {
                        if depth == 3 && dir.ends_with("subagents") {
                            descriptor_dirs.push(dir.to_owned());
                        }
                        descend_brain(dir, depth)
                    },
                    &ctx.cancellation,
                )
                .map_err(|error| source_discovery::discovery_walk_error(&root, error))?,
            );
        }
        let mut descriptors = Vec::new();
        for path in source_discovery::scan_roots(
            ctx,
            source_discovery::extra_roots_for_client(client, ctx)?,
            SourceMatcher::new(|path| {
                database(path) || is_transcript(path) || is_subagent_descriptor(path)
            }),
        )? {
            if database(&path) {
                databases.push(path);
            } else if is_subagent_descriptor(&path) {
                descriptors.push(path);
            } else {
                transcripts.push(path);
            }
        }

        let mut units = source_discovery::input_units_from_paths(
            client,
            databases,
            FingerprintPolicy::SqliteWithWal,
            DecoderKind::antigravity_cli_sqlite(),
        )?;
        // The transcript mirrors a database's generations without their response IDs.
        // Select the authoritative source by session before either input is cached.
        let db_sessions: HashSet<_> = units
            .iter()
            .filter_map(|unit| unit.path.file_stem())
            .collect();
        let full_logs: HashSet<_> = transcripts
            .iter()
            .filter(|path| path.ends_with("transcript_full.jsonl"))
            .filter_map(|path| path.parent().map(Path::to_owned))
            .collect();
        transcripts.retain(|path| {
            !transcript::session_name(path).is_some_and(|id| db_sessions.contains(id))
                && (path.ends_with("transcript_full.jsonl")
                    || !path.parent().is_some_and(|dir| full_logs.contains(dir)))
        });
        let mut log_units = source_discovery::input_units_from_paths(
            client,
            transcripts,
            FingerprintPolicy::PlainFile,
            DecoderKind::plain(DecoderId::AntigravityTranscript),
        )?;
        if !log_units.is_empty() {
            attach_descriptors(&mut log_units, descriptors, descriptor_dirs, ctx)?;
        }
        units.extend(log_units);
        Ok(units)
    }

    fn parse_inputs(
        &self,
        units: Vec<crate::integrations::ExecutionInput>,
        ctx: &ParseContext,
    ) -> Vec<ParsedUnit> {
        units
            .into_par_iter()
            .map(|unit| match unit.decoder {
                DecoderKind::AntigravityCliSqlite => {
                    pipeline_cache::load_or_scan_unit_with(unit, ctx, decode::parse_database)
                }
                DecoderKind::Plain {
                    decoder_id: DecoderId::AntigravityTranscript,
                } => {
                    let descriptor = match &unit.fingerprint_policy {
                        FingerprintPolicy::PrimaryWithDependency {
                            dependency_path, ..
                        } => Some(dependency_path.clone()),
                        _ => None,
                    };
                    pipeline_cache::load_or_scan_unit_with(unit, ctx, |path| {
                        transcript::parse(path, descriptor.as_deref())
                    })
                }
                _ => unreachable!("unexpected Antigravity decoder"),
            })
            .collect()
    }

    fn plan_cache_hit(
        &self,
        unit: crate::integrations::PreparedInput,
        input_cache: &crate::input_record_cache::InputRecordShardStore,
    ) -> Result<crate::integrations::CacheHitPlan, crate::integrations::InputPlanningError> {
        pipeline_cache::plan_cache_hit(unit, input_cache)
    }

    fn fold(
        &self,
        parsed: Vec<ParsedUnit>,
        ctx: &mut FoldContext<'_>,
        sink: &mut BoundUsageSink<'_>,
    ) -> Result<(), crate::integrations::InputPipelineError> {
        let mut seen = HashSet::new();
        fold_antigravity_units(parsed, ctx, sink, &mut seen)
    }

    fn fold_batches(
        &self,
        batches: &mut ParsedBatchInput,
        ctx: &mut FoldContext<'_>,
        sink: &mut BoundUsageSink<'_>,
    ) -> Result<(), crate::integrations::InputPipelineError> {
        let mut seen = HashSet::new();
        while let Some(parsed) = batches.next(ctx)? {
            fold_antigravity_units(parsed, ctx, sink, &mut seen)?;
        }
        Ok(())
    }
}

// Match within one native or imported history root. Only transcript-only
// sessions need the parent descriptor; database-backed sessions never open it.
fn attach_descriptors(
    logs: &mut [DiscoveredInput],
    files: Vec<PathBuf>,
    mut dirs: Vec<PathBuf>,
    ctx: &DiscoveryContext<'_>,
) -> Result<(), InputDiscoveryError> {
    let mut roots: HashMap<&Path, HashMap<&OsStr, &mut FingerprintPolicy>> = HashMap::new();
    for log in logs {
        if let (Some(root), Some(id)) = (
            log.path.ancestors().nth(4),
            transcript::session_name(&log.path),
        ) {
            roots
                .entry(root)
                .or_default()
                .insert(id, &mut log.fingerprint_policy);
        }
    }
    for path in files {
        if let Some(children) = path.ancestors().nth(4).and_then(|root| roots.get_mut(root)) {
            attach_descriptor(children, path);
        }
    }
    dirs.sort_unstable();
    dirs.dedup();
    for dir in dirs {
        let Some(children) = dir.ancestors().nth(3).and_then(|root| roots.get_mut(root)) else {
            continue;
        };
        let listing = source_discovery::scan_roots(
            ctx,
            [dir],
            SourceMatcher::with_directory_filter(is_subagent_descriptor, |_, depth| depth == 0),
        );
        match listing {
            Ok(paths) => {
                for path in paths {
                    attach_descriptor(children, path);
                }
            }
            Err(error) if error.is_cancelled() => return Err(error),
            Err(error) => {
                let failure = Arc::new(InputFailure::new(
                    "discover Antigravity subagent descriptors",
                    error.to_string(),
                ));
                for policy in children.values_mut() {
                    **policy = FingerprintPolicy::UnresolvedDependency(Arc::clone(&failure));
                }
            }
        }
    }
    Ok(())
}

fn attach_descriptor(children: &mut HashMap<&OsStr, &mut FingerprintPolicy>, path: PathBuf) {
    let Some(policy) = path.file_stem().and_then(|id| children.get_mut(id)) else {
        return;
    };
    match policy {
        FingerprintPolicy::PlainFile => {
            **policy = FingerprintPolicy::PrimaryWithDependency {
                dependency_path: path,
                related_failure_policy: RelatedInputFailurePolicy::PreservePrimary,
            }
        }
        FingerprintPolicy::PrimaryWithDependency {
            dependency_path, ..
        } if dependency_path != &path => {
            **policy = FingerprintPolicy::UnresolvedDependency(Arc::new(InputFailure::new(
                "identify Antigravity subagent",
                "multiple parents name the same child conversation",
            )));
        }
        _ => {}
    }
}

fn fold_antigravity_units(
    parsed: Vec<ParsedUnit>,
    ctx: &mut FoldContext<'_>,
    sink: &mut BoundUsageSink<'_>,
    seen: &mut HashSet<u64>,
) -> Result<(), crate::integrations::InputPipelineError> {
    for parsed_unit in parsed {
        let pipeline_cache::ResolvedUnit {
            unit,
            mut messages,
            cache_write,
            invalidate_cache,
            status,
            mut rejections,
        } = pipeline_cache::resolve_unit(parsed_unit, ctx)?;
        let path = unit.path.clone();
        rejections.merge(&crate::finalization::retain_source_eligible_messages(
            &mut messages,
        ));
        let cache_write =
            cache_write.map(|plan| Box::new(plan.with_rejections(rejections.clone())));
        let cache_write_outcome = pipeline_cache::write_cache(cache_write, ctx, &messages);
        rejections.merge(&crate::finalization::price_source_eligible_messages(
            &mut messages,
            ctx.pricing,
            &ctx.model_mappings,
        ));
        rejections.merge(&pipeline_cache::emit_messages(
            messages
                .into_iter()
                .filter(|message| crate::finalization::should_keep_deduped_message(seen, message)),
            sink,
        ));
        ctx.record_health(unit.path.clone(), status, rejections);

        if cache_write_outcome == pipeline_cache::CacheWriteOutcome::NotPlanned && invalidate_cache
        {
            ctx.input_cache.remove(&path, unit.decoder.version());
        }
    }
    Ok(())
}

pub(crate) static DRIVER: Driver = Driver;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clients::ClientId;
    use crate::input_record_cache::{DecoderId, DecoderVersion};
    use crate::integrations::UnitRecordPayload;
    use crate::records::UsageRecord;
    use crate::scanner::ScannerSettings;
    use crate::{input_record_cache, TokenBreakdown};
    use std::collections::BTreeMap;
    use std::path::Path;

    fn scan_context<'a>(home_dir: &'a Path, settings: &'a ScannerSettings) -> DiscoveryContext<'a> {
        DiscoveryContext {
            client: ClientId::Antigravity,
            home_dir,
            client_roots: crate::ClientRootOverrides::default(),
            scanner_settings: settings,
            cancellation: crate::engine::AcquisitionCancellation::default(),
        }
    }

    #[test]
    fn discovers_provider_owned_cli_databases() {
        let home = tempfile::TempDir::new().unwrap();
        let cli_path = home
            .path()
            .join(".gemini/antigravity-cli/conversations/session.db");
        std::fs::create_dir_all(cli_path.parent().unwrap()).unwrap();
        std::fs::write(&cli_path, "").unwrap();

        let settings = ScannerSettings::default();
        let units = DRIVER
            .discover_inputs(&scan_context(home.path(), &settings))
            .unwrap();

        assert_eq!(units.len(), 1);
        let unit = &units[0];
        assert_eq!(unit.path, cli_path);
        assert_eq!(unit.fingerprint_policy, FingerprintPolicy::SqliteWithWal);
        assert_eq!(
            unit.decoder.version(),
            DecoderVersion::current(DecoderId::AntigravityCliSqlite)
        );
        assert!(matches!(unit.decoder, DecoderKind::AntigravityCliSqlite));
    }

    #[test]
    fn extra_roots_accept_cli_databases_but_ignore_shadow_jsonl() {
        let home = tempfile::TempDir::new().unwrap();
        let extra = tempfile::TempDir::new().unwrap();
        let jsonl_path = extra.path().join("extra-session.jsonl");
        let db_path = extra.path().join("extra-session.db");
        std::fs::write(&jsonl_path, "").unwrap();
        std::fs::write(&db_path, "").unwrap();

        let mut extra_scan_paths = BTreeMap::new();
        extra_scan_paths.insert(ClientId::Antigravity, vec![extra.path().to_path_buf()]);
        let settings = ScannerSettings {
            extra_scan_paths,
            ..ScannerSettings::default()
        };
        let units = DRIVER
            .discover_inputs(&scan_context(home.path(), &settings))
            .unwrap();

        assert_eq!(units.len(), 1);
        assert_eq!(units[0].path, db_path);
        assert_eq!(
            units[0].fingerprint_policy,
            FingerprintPolicy::SqliteWithWal
        );
        assert!(matches!(
            units[0].decoder,
            DecoderKind::AntigravityCliSqlite
        ));
        assert!(!units.iter().any(|unit| unit.path == jsonl_path));
    }

    #[test]
    fn missing_extra_root_is_an_absent_input() {
        let home = tempfile::TempDir::new().unwrap();
        let missing_root = home.path().join("not-created");
        let mut extra_scan_paths = BTreeMap::new();
        extra_scan_paths.insert(ClientId::Antigravity, vec![missing_root]);
        let settings = ScannerSettings {
            extra_scan_paths,
            ..ScannerSettings::default()
        };

        let units = DRIVER
            .discover_inputs(&scan_context(home.path(), &settings))
            .unwrap();

        assert!(units.is_empty());
    }

    fn parsed_unit(path: &Path, message: UsageRecord) -> ParsedUnit {
        ParsedUnit::healthy(
            DiscoveredInput::plain_file(path.to_path_buf(), DecoderKind::antigravity_cli_sqlite()),
            UnitRecordPayload::Fresh(vec![message]),
            None,
            false,
        )
    }

    fn antigravity_message(session_id: &str, dedup_key: Option<u64>) -> UsageRecord {
        UsageRecord::new_with_dedup(
            "gemini-3.1-pro",
            "google",
            session_id,
            1_781_000_000_000,
            TokenBreakdown {
                input: 10,
                output: 2,
                cache_read: 3,
                cache_write: 0,
                cache_write_1h: 0,
                reasoning: 1,
            },
            0.0,
            dedup_key,
        )
    }

    #[test]
    fn fold_dedupes_response_ids_across_cli_databases() {
        let dir = tempfile::TempDir::new().unwrap();
        let dedup_key = decode::response_dedup_key("resp-shared");
        let first = parsed_unit(
            &dir.path().join("first.db"),
            antigravity_message("first-session", Some(dedup_key)),
        );
        let second = parsed_unit(
            &dir.path().join("second.db"),
            antigravity_message("second-session", Some(dedup_key)),
        );
        let mut cache = input_record_cache::InputRecordShardStore::default();
        let mut messages = Vec::new();
        let binding = crate::integrations::integration_for(ClientId::Antigravity);
        let mut fold_ctx = FoldContext::new(binding, &mut cache, None);
        let mut sink = BoundUsageSink::new(binding, &mut messages);

        DRIVER
            .fold(vec![first, second], &mut fold_ctx, &mut sink)
            .unwrap();

        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].client, ClientId::Antigravity);
        assert_eq!(messages[0].session_id.as_ref(), "first-session");
    }
}
