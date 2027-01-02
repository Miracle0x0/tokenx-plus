use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::clients::ClientId;
use crate::integrations::{
    DecoderKind, DiscoveredInput, DiscoveryContext, FingerprintPolicy, InputDiscoveryError,
    SourceMatcher, SourceSpec,
};
use crate::scanner;

pub(crate) fn discover_default_scanned_units(
    client: ClientId,
    source: SourceSpec,
    ctx: &DiscoveryContext<'_>,
    fingerprint_policy: FingerprintPolicy,
    decoder: DecoderKind,
) -> Result<Vec<DiscoveredInput>, InputDiscoveryError> {
    let home = ctx.client_roots.for_client(client).unwrap_or(ctx.home_dir);
    let default_root = source.resolve(home);

    let mut paths = scan_roots(ctx, [default_root], source.matcher())?;
    paths.extend(scan_roots(
        ctx,
        extra_roots_for_client(client, ctx)?,
        source.matcher(),
    )?);
    input_units_from_paths(client, paths, fingerprint_policy, decoder)
}

pub(crate) fn extra_roots_for_client(
    client: ClientId,
    ctx: &DiscoveryContext<'_>,
) -> Result<Vec<PathBuf>, InputDiscoveryError> {
    let mut roots = Vec::new();

    if let Some(paths) = ctx.scanner_settings.extra_scan_paths.get(&client) {
        roots.extend(
            paths
                .iter()
                .filter(|path| !path.as_os_str().is_empty())
                .cloned(),
        );
    }

    Ok(roots)
}

pub(crate) fn scan_roots<I>(
    ctx: &DiscoveryContext<'_>,
    roots: I,
    matcher: SourceMatcher,
) -> Result<Vec<PathBuf>, InputDiscoveryError>
where
    I: IntoIterator<Item = PathBuf>,
{
    let mut paths = Vec::new();
    for root in roots {
        ctx.cancellation
            .check(crate::engine::AcquisitionPhase::Discovery)
            .map_err(|source| InputDiscoveryError::cancelled(&root, "walk directory", source))?;
        paths.extend(
            scanner::scan_directory(
                &root,
                |path| matcher.matches_file(path),
                |path, depth| matcher.should_descend(path, depth),
                &ctx.cancellation,
            )
            .map_err(|source| discovery_walk_error(&root, source))?,
        );
    }
    Ok(paths)
}

pub(crate) fn discovery_walk_error(
    root: &Path,
    source: scanner::ScanDirectoryError,
) -> InputDiscoveryError {
    if source.is_cancelled() {
        InputDiscoveryError::cancelled(root, "walk directory", source)
    } else {
        InputDiscoveryError::new(root, "walk directory", source)
    }
}

pub(crate) fn input_units_from_paths(
    client: ClientId,
    paths: Vec<PathBuf>,
    fingerprint_policy: FingerprintPolicy,
    decoder: DecoderKind,
) -> Result<Vec<DiscoveredInput>, InputDiscoveryError> {
    let mut units =
        input_units_from_paths_preserving_order(client, paths, fingerprint_policy, decoder)?;
    units.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(units)
}

pub(crate) fn input_units_from_paths_preserving_order(
    _client: ClientId,
    paths: Vec<PathBuf>,
    fingerprint_policy: FingerprintPolicy,
    decoder: DecoderKind,
) -> Result<Vec<DiscoveredInput>, InputDiscoveryError> {
    let mut seen = HashSet::new();
    let mut units = Vec::new();

    let mut parent = CanonicalParent::default();
    for path in paths {
        let key = parent.key(&path).map_err(|source| {
            InputDiscoveryError::new(&path, "canonicalize discovered input", source)
        })?;
        if seen.insert(key) {
            units.push(input_unit_for_policy(path, &fingerprint_policy, decoder));
        }
    }

    Ok(units)
}

pub(crate) fn push_existing_file(
    _client: ClientId,
    path: PathBuf,
    paths: &mut Vec<PathBuf>,
) -> Result<(), InputDiscoveryError> {
    match std::fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() => paths.push(path),
        Ok(_) => {
            return Err(InputDiscoveryError::new(
                &path,
                "validate file candidate",
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "candidate exists but is not a regular file",
                ),
            ));
        }
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(InputDiscoveryError::new(
                &path,
                "read file candidate metadata",
                source,
            ));
        }
    }
    Ok(())
}

/// Sorted discovery normally visits siblings consecutively. Retain just the
/// last directory pair, even for trees with a directory per conversation.
#[derive(Default)]
struct CanonicalParent {
    #[cfg(unix)]
    previous: Option<(PathBuf, PathBuf)>,
}

impl CanonicalParent {
    fn key(&mut self, path: &Path) -> std::io::Result<PathBuf> {
        // A file symlink must resolve through its target. Windows also needs
        // the final component resolved by the filesystem for native aliases.
        #[cfg(unix)]
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            if let Some((raw, canonical)) = &self.previous {
                if parent == raw && std::fs::symlink_metadata(path)?.is_file() {
                    return Ok(canonical.join(name));
                }
            }
            let key = std::fs::canonicalize(path)?;
            if key.file_name() == Some(name)
                && !std::fs::symlink_metadata(path)?.file_type().is_symlink()
            {
                self.previous = key.parent().map(|dir| (parent.to_owned(), dir.to_owned()));
            }
            return Ok(key);
        }
        std::fs::canonicalize(path)
    }
}

fn input_unit_for_policy(
    path: PathBuf,
    fingerprint_policy: &FingerprintPolicy,
    decoder: DecoderKind,
) -> DiscoveredInput {
    match fingerprint_policy {
        FingerprintPolicy::PlainFile => DiscoveredInput::plain_file(path, decoder),
        FingerprintPolicy::SqliteWithWal => DiscoveredInput::sqlite_with_wal(path, decoder),
        FingerprintPolicy::HermesWithLogs { .. } | FingerprintPolicy::UnresolvedDependency(_) => {
            let mut unit = DiscoveredInput::plain_file(path, decoder);
            unit.fingerprint_policy = fingerprint_policy.clone();
            unit
        }
        FingerprintPolicy::ClaudeCodeWithHome { home_dir, .. } => {
            DiscoveredInput::claude_code(path, home_dir.clone(), decoder)
        }
        FingerprintPolicy::PrimaryWithSiblings {
            sibling_names,
            related_failure_policy,
        } => {
            let mut unit = DiscoveredInput::plain_file(path, decoder);
            unit.fingerprint_policy = FingerprintPolicy::PrimaryWithSiblings {
                sibling_names,
                related_failure_policy: *related_failure_policy,
            };
            unit
        }
        FingerprintPolicy::PrimaryWithDependency {
            dependency_path,
            related_failure_policy,
        } => match related_failure_policy {
            crate::input_record_cache::RelatedInputFailurePolicy::FailInput => {
                DiscoveredInput::plain_file(path, decoder).with_dependency(dependency_path.clone())
            }
            crate::input_record_cache::RelatedInputFailurePolicy::PreservePrimary => {
                DiscoveredInput::plain_file(path, decoder)
                    .with_optional_dependency(dependency_path.clone())
            }
        },
        FingerprintPolicy::NoRecordCache => DiscoveredInput::no_record_cache(path, decoder),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    #[cfg(unix)]
    fn canonical_parent_resolves_leaf_links_and_never_hides_removed_siblings() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let files = root.join("files");
        std::fs::create_dir(&files).unwrap();
        std::os::unix::fs::symlink(&files, root.join("alias")).unwrap();
        for name in ["one", "two"] {
            std::fs::write(files.join(name), "").unwrap()
        }
        std::os::unix::fs::symlink(files.join("two"), files.join("leaf")).unwrap();
        let mut parent = CanonicalParent::default();
        for name in ["one", "two", "leaf"] {
            let path = root.join("alias").join(name);
            assert_eq!(
                parent.key(&path).unwrap(),
                std::fs::canonicalize(path).unwrap()
            );
        }
        assert_eq!(
            parent.key(&root.join("alias/gone")).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }

    #[test]
    fn cancellation_inside_walk_stays_a_typed_discovery_cancellation() {
        let root = tempfile::TempDir::new().unwrap();
        for index in 0..64 {
            std::fs::write(root.path().join(format!("{index:03}.jsonl")), "").unwrap();
        }
        let cancellation = crate::engine::AcquisitionCancellation::default();
        let worker_cancellation = cancellation.clone();
        let visited = AtomicUsize::new(0);

        let scan_error = scanner::scan_directory(
            root.path(),
            |_| {
                let count = visited.fetch_add(1, Ordering::Relaxed) + 1;
                if count == 6 {
                    worker_cancellation.cancel();
                }
                true
            },
            |_, _| true,
            &cancellation,
        )
        .unwrap_err();
        let discovery_error = discovery_walk_error(root.path(), scan_error);

        assert!(discovery_error.is_cancelled());
        assert_eq!(visited.load(Ordering::Relaxed), 6);
        let acquisition_error = crate::AcquisitionError::cancelled(discovery_error);
        assert!(acquisition_error.is_cancelled());
    }
}
