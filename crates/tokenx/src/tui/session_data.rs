use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub(crate) use tokenx_engine::SessionUsage as SessionEntry;
use tokenx_engine::{ClientId, InputFootprint};

use super::data::CacheRate;
use crate::terminal_text::{width, width_u16};

static NEXT_SNAPSHOT_REVISION: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub(crate) struct ClientSummary {
    pub client: ClientId,
    pub main_session_count: usize,
    pub session_count: usize,
    pub workspace_count: usize,
    pub duration_seconds: i64,
    pub cache_rate: Option<CacheRate>,
    pub last_seen: i64,
    pub space_bytes: u64,
}

#[derive(Default)]
struct ClientTotals {
    session_count: usize,
    main_session_count: usize,
    workspaces: BTreeSet<Arc<str>>,
    duration_seconds: i64,
    last_seen: i64,
    cache_read: u64,
    total_input: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SessionDisplayWidths {
    pub session: u16,
    pub workspace: u16,
    pub models: u16,
}

/// Immutable Sessions-page data owned by an `TuiModel` snapshot.
///
/// Parsing and aggregation happen in the core streaming pipeline. This type only
/// prepares the indexes and summaries required by the TUI, so constructing it
/// never performs filesystem I/O or starts another runtime.
#[derive(Debug, Clone)]
pub(crate) struct SessionSnapshot {
    revision: u64,
    sessions: Arc<[SessionEntry]>,
    client_summaries: Vec<ClientSummary>,
    session_indices_by_client: BTreeMap<ClientId, Vec<usize>>,
    display_widths_by_client: BTreeMap<ClientId, SessionDisplayWidths>,
}

impl Default for SessionSnapshot {
    fn default() -> Self {
        Self::new(Vec::<SessionEntry>::new(), &InputFootprint::default())
    }
}

impl SessionSnapshot {
    pub(crate) fn new(
        sessions: impl Into<Arc<[SessionEntry]>>,
        input_footprint: &InputFootprint,
    ) -> Self {
        let sessions = sessions.into();
        let mut summaries = BTreeMap::<ClientId, ClientTotals>::new();
        let mut session_indices_by_client = BTreeMap::<ClientId, Vec<usize>>::new();
        let mut display_widths_by_client = BTreeMap::<ClientId, SessionDisplayWidths>::new();

        for (index, session) in sessions.iter().enumerate() {
            session_indices_by_client
                .entry(session.client)
                .or_default()
                .push(index);
            let widths = display_widths_by_client.entry(session.client).or_default();
            widths.session = widths.session.max(display_width(&session.session_id));
            widths.workspace = widths.workspace.max(display_width(
                session
                    .workspace_label
                    .as_deref()
                    .or(session.workspace_key.as_deref())
                    .unwrap_or("—"),
            ));
            widths.models = widths
                .models
                .max(models_display_width(session.models.iter()));
            let entry = summaries.entry(session.client).or_default();
            entry.session_count += 1;
            if session.is_main_session {
                entry.main_session_count += 1;
            }
            if let Some(workspace) = session
                .workspace_key
                .as_ref()
                .filter(|workspace| !workspace.is_empty())
                .or_else(|| {
                    session
                        .workspace_label
                        .as_ref()
                        .filter(|workspace| !workspace.is_empty())
                })
            {
                entry.workspaces.insert(Arc::clone(workspace));
            }
            entry.last_seen = entry.last_seen.max(session.last_seen);
            entry.duration_seconds += session.last_seen - session.first_seen;
            let tokens = &session.tokens;
            entry.total_input = entry
                .total_input
                .checked_add(tokens.input)
                .and_then(|total| total.checked_add(tokens.cache_read))
                .and_then(|total| total.checked_add(tokens.cache_write))
                .expect("client session input tokens exceed u64::MAX");
            entry.cache_read += tokens.cache_read;
        }

        for (client, _) in input_footprint.iter() {
            summaries.entry(client).or_default();
        }

        let client_summaries = summaries
            .into_iter()
            .map(|(client, totals)| ClientSummary {
                client,
                main_session_count: totals.main_session_count,
                session_count: totals.session_count,
                workspace_count: totals.workspaces.len(),
                duration_seconds: totals.duration_seconds,
                cache_rate: (totals.total_input > 0)
                    .then(|| CacheRate::from_tokens(totals.cache_read, totals.total_input)),
                last_seen: totals.last_seen,
                space_bytes: input_footprint.bytes_for(client),
            })
            .collect();

        Self {
            revision: NEXT_SNAPSHOT_REVISION.fetch_add(1, Ordering::Relaxed),
            sessions,
            client_summaries,
            session_indices_by_client,
            display_widths_by_client,
        }
    }

    #[cfg(test)]
    pub(crate) fn sessions(&self) -> &[SessionEntry] {
        &self.sessions
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn session(&self, index: usize) -> Option<&SessionEntry> {
        self.sessions.get(index)
    }

    pub(crate) fn client_summaries(&self) -> &[ClientSummary] {
        &self.client_summaries
    }

    pub(crate) fn session_indices_for_client(&self, client: ClientId) -> &[usize] {
        self.session_indices_by_client
            .get(&client)
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn display_widths_for_client(&self, client: ClientId) -> SessionDisplayWidths {
        self.display_widths_by_client
            .get(&client)
            .copied()
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn client_count(&self) -> usize {
        self.client_summaries.len()
    }

    #[cfg(test)]
    pub(crate) fn session_count(&self) -> usize {
        self.sessions.len()
    }

    pub(crate) fn session_count_for_client(&self, client: ClientId) -> usize {
        self.session_indices_by_client
            .get(&client)
            .map_or(0, Vec::len)
    }
}

fn display_width(value: &str) -> u16 {
    width_u16(value)
}

fn models_display_width<'a>(models: impl ExactSizeIterator<Item = &'a Arc<str>>) -> u16 {
    let separators = models.len().saturating_sub(1).saturating_mul(2);
    let width = models.fold(separators, |total, model| {
        total.saturating_add(width(model))
    });
    width.min(usize::from(u16::MAX)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(
        client: ClientId,
        session_id: &str,
        is_main_session: bool,
        workspace_key: Option<&str>,
        workspace_label: Option<&str>,
        last_seen: i64,
    ) -> SessionEntry {
        let mut session = SessionEntry::new(client, session_id);
        session.is_main_session = is_main_session;
        session.workspace_key = workspace_key.map(Arc::from);
        session.workspace_label = workspace_label.map(Arc::from);
        session.first_seen = last_seen;
        session.last_seen = last_seen;
        session
    }

    #[test]
    fn snapshot_precomputes_client_indices_for_canonical_sessions() {
        let snapshot = SessionSnapshot::new(
            vec![
                session(ClientId::Codex, "c-new", false, Some("repo-a"), None, 30),
                session(ClientId::OpenCode, "o-new", true, Some("repo-b"), None, 30),
                session(ClientId::Codex, "c-old", true, Some("repo-a"), None, 10),
            ],
            &InputFootprint::default(),
        );

        assert_eq!(
            snapshot
                .sessions()
                .iter()
                .map(|entry| entry.session_id.as_ref())
                .collect::<Vec<_>>(),
            ["c-new", "o-new", "c-old"]
        );
        assert_eq!(snapshot.client_count(), 2);
        assert_eq!(snapshot.session_count(), 3);
        assert_eq!(snapshot.session_count_for_client(ClientId::Codex), 2);
        assert_eq!(snapshot.session_count_for_client(ClientId::Claude), 0);
        assert_eq!(
            snapshot
                .session_indices_for_client(ClientId::Codex)
                .iter()
                .map(|index| snapshot.session(*index).unwrap().session_id.as_ref())
                .collect::<Vec<_>>(),
            ["c-new", "c-old"]
        );
    }

    #[test]
    fn snapshot_builds_client_summaries_and_keeps_empty_clients() {
        let input_footprint = InputFootprint::from_client_bytes([
            (ClientId::Claude, 7),
            (ClientId::Codex, 42),
            (ClientId::OpenCode, 99),
        ])
        .unwrap();
        let mut first = session(ClientId::Codex, "c-1", true, Some("repo-a"), None, 10);
        first.first_seen = 1;
        let mut second = session(ClientId::Codex, "c-2", false, Some("repo-a"), None, 30);
        second.first_seen = 20;
        let snapshot = SessionSnapshot::new(
            vec![
                first,
                second,
                session(
                    ClientId::OpenCode,
                    "o-1",
                    true,
                    Some(""),
                    Some("repo-b"),
                    20,
                ),
            ],
            &input_footprint,
        );

        let codex = snapshot
            .client_summaries()
            .iter()
            .find(|summary| summary.client == ClientId::Codex)
            .expect("codex summary should be present");
        assert_eq!(codex.session_count, 2);
        assert_eq!(codex.main_session_count, 1);
        assert_eq!(codex.workspace_count, 1);
        assert_eq!(codex.duration_seconds, 19);
        assert_eq!(codex.last_seen, 30);
        assert_eq!(codex.space_bytes, 42);

        let opencode = snapshot
            .client_summaries()
            .iter()
            .find(|summary| summary.client == ClientId::OpenCode)
            .expect("opencode summary should be present");
        assert_eq!(opencode.workspace_count, 1);
        assert_eq!(opencode.duration_seconds, 0);
        assert_eq!(opencode.cache_rate, None);

        let claude = snapshot
            .client_summaries()
            .iter()
            .find(|summary| summary.client == ClientId::Claude)
            .expect("space-only client should be present");
        assert_eq!(claude.session_count, 0);
        assert_eq!(claude.main_session_count, 0);
        assert_eq!(claude.workspace_count, 0);
        assert_eq!(claude.duration_seconds, 0);
        assert_eq!(claude.cache_rate, None);
        assert_eq!(claude.last_seen, 0);
        assert_eq!(claude.space_bytes, 7);

        let client_total = snapshot
            .client_summaries()
            .iter()
            .map(|summary| summary.space_bytes)
            .sum::<u64>();
        assert_eq!(input_footprint.total_bytes().unwrap(), client_total);
        assert_eq!(client_total, 148);
    }

    #[test]
    fn cache_rate_weights_main_and_child_sessions_by_input_tokens_per_client() {
        let mut main = session(ClientId::Codex, "main", true, None, None, 10);
        main.tokens.input = 1;
        main.tokens.cache_read = 9;
        main.tokens.output = 50;
        let mut child = session(ClientId::Codex, "child", false, None, None, 20);
        child.tokens.input = 80;
        child.tokens.cache_write = 10;
        child.tokens.reasoning = 30;
        let mut uncached = session(ClientId::Claude, "uncached", true, None, None, 30);
        uncached.tokens.input = 100;

        let snapshot =
            SessionSnapshot::new(vec![main, child, uncached], &InputFootprint::default());
        let rates = snapshot
            .client_summaries()
            .iter()
            .map(|row| (row.client, row.cache_rate.unwrap().to_string()))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(rates[&ClientId::Codex], "9.0%");
        assert_eq!(rates[&ClientId::Claude], "0.0%");
    }

    #[test]
    fn snapshot_precomputes_display_widths_without_materializing_model_labels() {
        let mut session = session(
            ClientId::Codex,
            "会话-alpha",
            true,
            None,
            Some("工作区"),
            10,
        );
        session.models = BTreeSet::from([Arc::from("gpt-5"), Arc::from("模型")]);

        let snapshot = SessionSnapshot::new(vec![session], &InputFootprint::default());

        assert_eq!(
            snapshot.display_widths_for_client(ClientId::Codex),
            SessionDisplayWidths {
                session: 10,
                workspace: 6,
                models: 11,
            }
        );
    }
}
