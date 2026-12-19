use std::borrow::Cow;

use ratatui::prelude::*;

use super::footer::{self, FooterContent, SortControl};
use super::widgets::{format_cost, format_tokens};
use crate::tui::actions::{Action, ActionSet};
use crate::tui::model::{SortField, Tab, TuiModel};
use crate::tui::page_state::PageStates;
use crate::tui::presentation::{Presentation, SubscriptionPresentation};
use crate::tui::render_artifacts::RenderArtifacts;

pub(crate) fn render(
    frame: &mut Frame,
    app: &TuiModel,
    state: &PageStates,
    artifacts: &mut RenderArtifacts,
    area: Rect,
    presentation: Presentation,
    actions: &ActionSet,
) {
    match presentation {
        Presentation::Subscription(SubscriptionPresentation::ColdFetching) => {
            footer::render_timed_activity(
                frame,
                app,
                area,
                rust_i18n::t!("tui.ui.loading.fetching_subscription_data"),
                rust_i18n::t!("tui.ui.footer.activity.fetching"),
                app.subscription_fetch_elapsed()
                    .unwrap_or_default()
                    .as_secs(),
            );
            return;
        }
        Presentation::Subscription(subscription) => {
            let content = footer::subscription_content(app, subscription, actions);
            footer::render(frame, app, artifacts, area, content);
            return;
        }
        Presentation::Loading => {
            footer::render_cold_loading(frame, app, area);
            return;
        }
        Presentation::Failed => {
            footer::render_cold_failed(frame, app, area, actions);
            return;
        }
        Presentation::Empty(_) | Presentation::Ready => {}
    }

    let content = match app.current_tab {
        Tab::Sessions => sessions_content(app, state, actions),
        Tab::Daily if !app.is_daily_detail_active() => daily_content(app, state, actions),
        Tab::Stats => stats_content(app, state, actions),
        _ => footer::standard_content(app, state, actions),
    };
    footer::render(frame, app, artifacts, area, content);
}

fn stats_content(app: &TuiModel, state: &PageStates, actions: &ActionSet) -> FooterContent {
    let toggle_target = match state.stats_view_mode() {
        crate::tui::model::StatsViewMode::Graph => rust_i18n::t!("tui.ui.footer.toggle.pie"),
        crate::tui::model::StatsViewMode::Pie => rust_i18n::t!("tui.ui.footer.toggle.graph"),
    };
    FooterContent::new(
        Vec::new(),
        footer::summary_row_line(app, actions),
        footer::action_help_row_line(app, state, actions, Some(toggle_target)),
    )
}

fn sessions_content(app: &TuiModel, state: &PageStates, actions: &ActionSet) -> FooterContent {
    let sort_controls = [SortField::Date, SortField::Tokens, SortField::Cost]
        .into_iter()
        .filter(|field| actions.contains(Action::Sort(*field)))
        .map(|field| SortControl::new(field, session_sort_label(state, field)))
        .collect();
    let content = FooterContent::new(
        sort_controls,
        sessions_summary_line(app, state, actions),
        footer::help_row_line(app, state, actions),
    );
    footer::with_empty_scope(content, app, actions)
}

fn sessions_summary_line(
    app: &TuiModel,
    state: &PageStates,
    actions: &ActionSet,
) -> footer::ResponsiveLine {
    let tokens_suffix = rust_i18n::t!("tui.ui.footer.tokens_suffix");
    let count = if actions.is_empty_view() {
        String::new()
    } else if state.session_detail_active() {
        rust_i18n::t!(
            "tui.ui.footer.count.sessions",
            count = state.session_count(app)
        )
        .into_owned()
    } else {
        rust_i18n::t!(
            "tui.ui.footer.count.clients_sessions",
            clients = state.client_count(app),
            sessions = state.session_count(app)
        )
        .into_owned()
    };
    footer::ResponsiveLine::new(
        Line::from(vec![
            Span::styled(
                format_tokens(app.usage().total_tokens),
                Style::default().fg(app.theme.metrics.tokens),
            ),
            Span::styled(
                tokens_suffix.clone(),
                Style::default().fg(app.theme.text.secondary),
            ),
            Span::styled(" | ", Style::default().fg(app.theme.text.secondary)),
            Span::styled(
                format_cost(app.usage().total_cost),
                Style::default()
                    .fg(app.theme.metrics.cost)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(count, Style::default().fg(app.theme.text.secondary)),
        ]),
        Line::from(vec![
            Span::styled(
                format_tokens(app.usage().total_tokens),
                Style::default().fg(app.theme.metrics.tokens),
            ),
            Span::styled(" | ", Style::default().fg(app.theme.text.secondary)),
            Span::styled(
                format_cost(app.usage().total_cost),
                Style::default()
                    .fg(app.theme.metrics.cost)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
    )
}

fn daily_content(app: &TuiModel, state: &PageStates, actions: &ActionSet) -> FooterContent {
    let toggle_target: Cow<'static, str> = if state.daily_profile_active() {
        rust_i18n::t!("tui.ui.footer.toggle.table")
    } else {
        rust_i18n::t!("tui.ui.footer.toggle.profile")
    };
    let content = FooterContent::new(
        footer::standard_sort_controls(actions),
        footer::summary_row_line(app, actions),
        footer::action_help_row_line(app, state, actions, Some(toggle_target)),
    );
    footer::with_empty_scope(content, app, actions)
}

fn session_sort_label(state: &PageStates, field: SortField) -> Cow<'static, str> {
    if state.session_detail_active() {
        match field {
            SortField::Date => rust_i18n::t!("tui.ui.footer.sort.active"),
            SortField::Tokens => rust_i18n::t!("tui.ui.footer.sort.tokens"),
            SortField::Cost => rust_i18n::t!("tui.ui.footer.sort.cost"),
        }
    } else {
        match field {
            SortField::Date => rust_i18n::t!("tui.ui.footer.sort.active"),
            SortField::Tokens => rust_i18n::t!("tui.ui.footer.sort.sessions"),
            SortField::Cost => rust_i18n::t!("tui.ui.footer.sort.space"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::terminal_text::width_u16;
    use crate::tui::data::{DailyUsage, UsageProjection, UsageTokenBreakdown};
    use crate::tui::intent::Intent;
    use crate::tui::model::TuiConfig;
    use jiff::civil::Date;
    use ratatui::{backend::TestBackend, Terminal};
    use tokenx_engine::{FrozenUsageIndex, InputFootprint, SessionUsage};

    fn make_app(width: u16) -> TuiModel {
        let config = TuiConfig {
            theme: Some(crate::theme::ThemeName::Blue),
            refresh: 0,
            no_refresh: false,
            no_spinner: false,
            client_universe: tokenx_engine::ClientUniverse::new([tokenx_engine::ClientId::Codex])
                .unwrap(),
            initial_tab: None,
            effective_date: jiff::civil::Date::new(2026, 7, 26).unwrap(),
        };
        let mut app = TuiModel::new_for_test(config).unwrap();
        app.install_generation_fixture(
            FrozenUsageIndex::default(),
            vec![SessionUsage::new(
                tokenx_engine::ClientId::Codex,
                "session-1",
            )],
            InputFootprint::default(),
        );
        app.update_data(UsageProjection {
            daily: vec![DailyUsage {
                cost_provenance: Default::default(),
                date: Date::new(2026, 7, 22).unwrap(),
                tokens: UsageTokenBreakdown::default(),
                cost: 0.0,
                client_breakdown: BTreeMap::new(),
                message_count: 0,
                turn_count: 0,
            }],
            ..UsageProjection::default()
        });
        app.current_tab = Tab::Sessions;
        app.terminal_width = width;
        app
    }

    fn screen_text(terminal: &Terminal<TestBackend>) -> String {
        let width = terminal.backend().buffer().area.width as usize;
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(width)
            .map(|row| {
                row.iter()
                    .map(|cell| cell.symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn draw_footer(
        terminal: &mut Terminal<TestBackend>,
        app: &mut TuiModel,
        state: &mut PageStates,
    ) -> RenderArtifacts {
        let mut artifacts = RenderArtifacts::default();
        let presentation = Presentation::for_view(app, state);
        let actions = ActionSet::for_view(app, state, presentation);
        terminal
            .draw(|frame| {
                render(
                    frame,
                    app,
                    state,
                    &mut artifacts,
                    frame.area(),
                    presentation,
                    &actions,
                )
            })
            .unwrap();
        artifacts
    }

    fn sort_clicks(artifacts: &RenderArtifacts) -> Vec<(SortField, Rect)> {
        artifacts
            .hit_targets()
            .iter()
            .filter_map(|target| match target.intent {
                Intent::Sort(field) => Some((field, target.rect)),
                _ => None,
            })
            .collect()
    }

    fn assert_sort_clicks(
        terminal: &Terminal<TestBackend>,
        artifacts: &RenderArtifacts,
        expected: &[(SortField, &str)],
    ) {
        let buffer = terminal.backend().buffer();
        let clicks = sort_clicks(artifacts);
        assert_eq!(clicks.len(), expected.len());
        for ((field, rect), (expected_field, label)) in clicks.iter().zip(expected) {
            assert_eq!(field, expected_field);
            assert_eq!(rect.width, width_u16(label));
            let rendered_label = (rect.x..rect.right())
                .map(|x| buffer[(x, rect.y)].symbol())
                .collect::<Vec<_>>()
                .join("");
            assert_eq!(&rendered_label, label);
        }
        for adjacent in clicks.windows(2) {
            assert_eq!(adjacent[1].1.x, adjacent[0].1.right().saturating_add(1));
        }
    }

    #[test]
    fn sessions_footer_renders_only_the_current_copy() {
        let width = 180;
        let height = footer::HEIGHT;
        let mut app = make_app(width);
        let mut state = PageStates::default();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

        let artifacts = draw_footer(&mut terminal, &mut app, &mut state);

        let screen = screen_text(&terminal);

        assert!(screen.contains("Sort: Active Sessions Space"));
        assert!(screen.contains("enter:sessions"));
        assert!(!screen.contains("sort coverage"));
        assert!(!screen.contains("model-session links"));
        assert_sort_clicks(
            &terminal,
            &artifacts,
            &[
                (SortField::Date, "Active"),
                (SortField::Tokens, "Sessions"),
                (SortField::Cost, "Space"),
            ],
        );
    }

    #[test]
    fn sessions_detail_footer_uses_detail_labels_and_hit_targets() {
        let width = 140;
        let height = footer::HEIGHT;
        let mut app = make_app(width);
        let mut state = PageStates::default();
        state.select_session_client_for_test(tokenx_engine::ClientId::Codex);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

        let artifacts = draw_footer(&mut terminal, &mut app, &mut state);

        let screen = screen_text(&terminal);
        assert!(screen.contains("Sort: Active Token Cost"));
        assert!(screen.contains("esc:back"));
        assert_sort_clicks(
            &terminal,
            &artifacts,
            &[
                (SortField::Date, "Active"),
                (SortField::Tokens, "Token"),
                (SortField::Cost, "Cost"),
            ],
        );
    }

    #[test]
    fn daily_profile_omits_table_sort_controls_and_hit_targets() {
        let width = 140;
        let height = footer::HEIGHT;
        let mut app = make_app(width);
        app.current_tab = Tab::Daily;
        let mut state = PageStates::default();
        assert!(state.handle_intent(&mut app, Intent::ToggleView));
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

        let artifacts = draw_footer(&mut terminal, &mut app, &mut state);

        let screen = screen_text(&terminal);
        assert!(screen.contains("↑/k ↓/j scroll"));
        assert!(screen.contains("[v:table]"));
        assert!(!screen.contains("Sort:"));
        assert!(sort_clicks(&artifacts).is_empty());
    }

    #[test]
    fn daily_table_keeps_its_sort_controls_and_hit_targets() {
        let width = 180;
        let height = footer::HEIGHT;
        let mut app = make_app(width);
        app.current_tab = Tab::Daily;
        let mut state = PageStates::default();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

        let artifacts = draw_footer(&mut terminal, &mut app, &mut state);

        let screen = screen_text(&terminal);
        assert!(screen.contains("Sort: Date Cost Token"));
        assert!(screen.contains("[v:profile]"));
        assert_eq!(
            sort_clicks(&artifacts)
                .iter()
                .map(|(field, _)| *field)
                .collect::<Vec<_>>(),
            [SortField::Date, SortField::Cost, SortField::Tokens]
        );
    }

    #[test]
    fn constrained_footer_help_uses_available_width_without_clipping() {
        for width in [40, 100] {
            let height = footer::HEIGHT;
            let mut app = make_app(width);
            app.current_tab = Tab::Weekly;
            let mut state = PageStates::default();
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

            let _artifacts = draw_footer(&mut terminal, &mut app, &mut state);

            let screen = screen_text(&terminal);
            let help_row = screen
                .lines()
                .find(|row| row.contains("d/t/c"))
                .expect("compact help row");
            let help = help_row.trim().trim_matches('│').trim();

            assert!(help.contains("[R]"), "width {width}:\n{screen}");
            assert!(help.ends_with('q'), "width {width}:\n{screen}");
            assert!(help_row.starts_with("│ ") && help_row.ends_with(" │"));
            if width == 40 {
                assert!(help.contains("↑↓"), "width {width}:\n{screen}");
                assert!(!help.contains("[d/t/c:sort]"), "width {width}:\n{screen}");
                assert!(help.ends_with("…·q"), "width {width}:\n{screen}");
            } else {
                assert!(help.contains("↑/k ↓/j scroll"), "width {width}:\n{screen}");
                assert!(help.contains("←→/tab view"), "width {width}:\n{screen}");
                assert!(help.contains("[d/t/c:sort]"), "width {width}:\n{screen}");
                assert!(help.contains("[enter:details]"), "width {width}:\n{screen}");
                assert!(help.contains("[r]"), "width {width}:\n{screen}");
                assert!(!help.contains('…'), "width {width}:\n{screen}");
            }
        }
    }

    #[test]
    fn hidden_narrow_sort_controls_do_not_leave_hit_targets() {
        let width = 36;
        let height = footer::HEIGHT;
        let mut app = make_app(width);
        let mut state = PageStates::default();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

        let artifacts = draw_footer(&mut terminal, &mut app, &mut state);

        let screen = screen_text(&terminal);
        let help_row = screen
            .lines()
            .find(|row| row.contains("d/t/c"))
            .expect("fitted help row");
        let help = help_row.trim().trim_matches('│').trim();

        assert!(!screen.contains("Sort:"));
        assert!(sort_clicks(&artifacts).is_empty());
        assert!(help.ends_with('q'), "{screen}");
        assert!(help_row.ends_with(" │"), "{screen}");
    }

    #[test]
    fn empty_report_footer_shows_scope_without_noop_controls_or_clicks() {
        let width = 140;
        let height = footer::HEIGHT;
        let mut app = make_app(width);
        app.current_tab = Tab::Models;
        assert!(app.usage().models.is_empty());
        let mut state = PageStates::default();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

        let artifacts = draw_footer(&mut terminal, &mut app, &mut state);

        let screen = screen_text(&terminal);
        assert!(screen.contains("Scope: Codex"), "{screen}");
        assert!(screen.contains("[s:clients]"), "{screen}");
        assert!(screen.contains("[r:rescan]"), "{screen}");
        assert!(!screen.contains("Sort:"), "{screen}");
        assert!(!screen.contains("enter:details"), "{screen}");
        assert!(!screen.contains("[g:"), "{screen}");
        assert!(sort_clicks(&artifacts).is_empty());
    }
}
