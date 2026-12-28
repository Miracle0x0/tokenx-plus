use std::collections::BTreeMap;

use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use super::bar_chart::{render_stacked_bar_chart, BarSegment, StackedBarData};
use super::empty_state;
use crate::date_display::format_numeric_month_day;
use crate::terminal_text::{truncate_with_ellipsis, width};
use crate::tui::actions::ActionSet;
use crate::tui::model::{ChartGranularity, TuiModel};
use crate::tui::model_family::ModelFamily;
use crate::tui::page_state::PageStates;
use crate::tui::presentation::EmptySubject;
use crate::tui::render_artifacts::RenderArtifacts;

#[derive(Debug, Clone, Default)]
struct ModelAggregate {
    tokens: u64,
    cost: f64,
}

#[derive(Debug, Clone, Default)]
struct OverviewData {
    models: BTreeMap<String, ModelAggregate>,
}

struct OverviewChart {
    bars: Vec<StackedBarData>,
    bar_width: usize,
    daily_average: Option<u64>,
}

pub(crate) fn render(
    frame: &mut Frame,
    app: &TuiModel,
    state: &PageStates,
    artifacts: &mut RenderArtifacts,
    area: Rect,
    empty: Option<EmptySubject>,
    actions: &ActionSet,
) -> Rect {
    frame.render_widget(Clear, area);
    frame.render_widget(Block::default().style(app.theme.panel_style()), area);

    if area.is_empty() {
        return area;
    }

    artifacts.measure_main_list(app.list_interaction_for_render(), 1, app.current_list_len());
    let chart_height = if area.height >= 24 {
        (area.height * 2 / 5).max(8)
    } else {
        (area.height / 2).max(6)
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            // The box border absorbs the old standalone legend row.
            Constraint::Length((chart_height + 1).min(area.height)),
            Constraint::Min(0),
        ])
        .split(area);

    let title = if app.is_very_narrow() {
        rust_i18n::t!("tui.ui.overview.chart_title_narrow")
    } else if state.overview_granularity() == ChartGranularity::Hourly {
        rust_i18n::t!("tui.ui.overview.chart_title_hourly")
    } else {
        rust_i18n::t!("tui.ui.overview.chart_title")
    };
    let title = if app.settings.overview_log_scale {
        rust_i18n::t!("tui.ui.overview.chart_title_log", title = title.trim())
    } else {
        title
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.theme.chrome.border))
        .title(Span::styled(
            title,
            Style::default()
                .fg(app.theme.chrome.heading)
                .add_modifier(Modifier::BOLD),
        ))
        .style(app.theme.panel_style());
    let inner = block.inner(chunks[0]);
    frame.render_widget(block, chunks[0]);

    if empty_state::render_if(
        frame,
        app,
        inner.inner(Margin {
            horizontal: 1,
            vertical: 0,
        }),
        empty,
        actions,
    ) {
        return chunks[1];
    }

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(0), Constraint::Length(1)])
        .split(inner);
    let inset = Margin {
        horizontal: 1,
        vertical: 0,
    };
    render_chart(
        frame,
        app,
        state.overview_granularity(),
        sections[0].inner(inset),
    );
    render_legend(frame, app, sections[1].inner(inset));
    chunks[1]
}

fn collect_overview_data(app: &TuiModel) -> OverviewData {
    let mut overview = OverviewData::default();

    for day in &app.usage().daily {
        for client in day.client_breakdown.values() {
            for model in &client.models {
                let entry = overview
                    .models
                    .entry(model.model_id.to_string())
                    .or_default();
                entry.tokens = entry
                    .tokens
                    .checked_add(model.tokens.total())
                    .expect("overview model token total exceeds u64::MAX");
                entry.cost += model.cost;
            }
        }
    }

    overview
}

/// A family has one color. Keep it at the position of its first model in
/// lexicographic order, even when other families sort between its models.
fn family_segments<'a>(
    app: &TuiModel,
    models: impl Iterator<Item = (&'a str, u64)>,
) -> Vec<BarSegment> {
    let mut families = BTreeMap::new();
    for (id, tokens) in models {
        if tokens == 0 {
            continue;
        }
        let family = ModelFamily::from_model_id(id);
        let (first_id, total) = families.entry(family).or_insert((id, 0_u64));
        *first_id = (*first_id).min(id);
        *total = total
            .checked_add(tokens)
            .expect("overview family token total exceeds u64::MAX");
    }
    let mut ordered: Vec<_> = families.into_iter().collect();
    ordered.sort_unstable_by_key(|&(_, (first_id, _))| first_id);
    ordered
        .into_iter()
        .map(|(family, (_, tokens))| BarSegment {
            tokens,
            color: app.family_color(family),
        })
        .collect()
}

fn render_chart(frame: &mut Frame, app: &TuiModel, granularity: ChartGranularity, area: Rect) {
    if area.is_empty() {
        return;
    }

    let chart = match granularity {
        ChartGranularity::Daily => daily_chart_data(app, area.width),
        ChartGranularity::Hourly => {
            let bars: Vec<_> = app
                .usage()
                .hourly
                .iter()
                .take(60)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|hour| StackedBarData {
                    date: format!(
                        "{} {}",
                        format_numeric_month_day(hour.datetime.date()),
                        hour.datetime.strftime("%H:%M")
                    ),
                    empty_days_before: 0,
                    segments: family_segments(
                        app,
                        hour.models
                            .iter()
                            .map(|model| (model.model_id.as_ref(), model.tokens.total())),
                    ),
                    total: hour.tokens.total(),
                })
                .collect();
            let bar_width = (area.width as usize / bars.len().max(1)).max(1);
            OverviewChart {
                bars,
                bar_width,
                daily_average: None,
            }
        }
    };

    render_stacked_bar_chart(
        frame,
        app,
        area,
        &chart.bars,
        chart.bar_width,
        chart.daily_average,
    );
}

/// Size bars from the latest 60 recorded dates and their intervening calendar
/// days, then spend whole remaining bar slots on earlier history. At one column
/// per day, retain those recorded dates even when their gaps need compression.
fn daily_chart_data(app: &TuiModel, available_width: u16) -> OverviewChart {
    let daily = &app.usage().daily;
    let Some(latest) = daily.first() else {
        return OverviewChart {
            bars: Vec::new(),
            bar_width: 1,
            daily_average: None,
        };
    };
    let initial_oldest = &daily[daily.len().min(60) - 1];
    let initial_days = usize::try_from((latest.date - initial_oldest.date).get_days() + 1)
        .expect("overview daily dates must be ordered newest first");
    let bar_width = (available_width as usize / initial_days).max(1);
    let history_days = usize::try_from((latest.date - daily[daily.len() - 1].date).get_days() + 1)
        .expect("overview daily dates must be ordered newest first");
    let visible_days = (available_width as usize / bar_width)
        .max(initial_days)
        .min(history_days);
    let first_date = latest.date - jiff::Span::new().days((visible_days - 1) as i64);
    let selected_count = daily.partition_point(|day| day.date >= first_date);
    let selected = &daily[..selected_count];
    let mut bars = Vec::new();
    let mut previous_date = None;

    // Expansion may end inside a gap before the next older recorded date fits.
    if selected[selected.len() - 1].date > first_date {
        bars.push(StackedBarData {
            date: format_numeric_month_day(first_date),
            empty_days_before: 0,
            segments: Vec::new(),
            total: 0,
        });
        previous_date = Some(first_date);
    }

    for day in selected.iter().rev() {
        let empty_days_before = previous_date.map_or(0, |previous| {
            usize::try_from((day.date - previous).get_days() - 1)
                .expect("overview daily dates must be strictly increasing")
        });
        previous_date = Some(day.date);
        let models = day
            .client_breakdown
            .values()
            .flat_map(|client| &client.models)
            .map(|model| (model.model_id.as_ref(), model.tokens.total()));

        bars.push(StackedBarData {
            date: format_numeric_month_day(day.date),
            empty_days_before,
            segments: family_segments(app, models),
            total: day.tokens.total(),
        });
    }

    // Include every calendar day in the selected interval, even when a gap is
    // compressed or the first visible date has no recorded usage.
    let total_tokens: u128 = selected
        .iter()
        .map(|day| u128::from(day.tokens.total()))
        .sum();
    OverviewChart {
        bars,
        bar_width,
        daily_average: Some((total_tokens / visible_days as u128) as u64),
    }
}

fn render_legend(frame: &mut Frame, app: &TuiModel, area: Rect) {
    if area.is_empty() {
        return;
    }

    let overview = collect_overview_data(app);
    let mut models: Vec<_> = overview.models.iter().collect();
    models.sort_by(|(left_name, left), (right_name, right)| {
        right
            .tokens
            .cmp(&left.tokens)
            .then_with(|| right.cost.total_cmp(&left.cost))
            .then_with(|| left_name.cmp(right_name))
    });

    let name_width = if app.is_narrow() { 12 } else { 18 };
    let total_models = models.len();
    let visible_count = visible_legend_count(
        models.iter().map(|(model, _)| model.as_str()),
        name_width,
        area.width as usize,
    );
    let mut spans = Vec::new();
    for (index, (model, _)) in models.into_iter().take(visible_count).enumerate() {
        if index > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(
            "■",
            Style::default().fg(app.model_color(model)),
        ));
        spans.push(Span::raw(format!(
            " {}",
            truncate_string(model, name_width)
        )));
    }

    // Models that did not fit collapse into a secondary `+N` suffix. It follows
    // the last visible model — or renders alone when no model fits at all, so
    // the legend never goes blank while models exist.
    let hidden_count = total_models - visible_count;
    if hidden_count > 0 {
        if visible_count > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(
            format!("+{hidden_count}"),
            Style::default().fg(app.theme.text.secondary),
        ));
    }

    if !spans.is_empty() {
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
    }
}

fn visible_legend_count<'a>(
    models: impl IntoIterator<Item = &'a str>,
    name_width: usize,
    available_width: usize,
) -> usize {
    let models: Vec<&str> = models.into_iter().collect();
    let mut used_width = 0usize;
    let mut visible_count = 0;

    for model in models.iter().copied() {
        let display_name = truncate_string(model, name_width);
        let item_width = width("■") + 1 + width(&display_name);
        let gap_width = if visible_count == 0 { 0 } else { width("  ") };
        // While accepting this item would still leave hidden models, reserve
        // room for the `+N` suffix so it too renders completely.
        let suffix_width = if visible_count + 1 < models.len() {
            width("  ") + width(&format!("+{}", models.len() - visible_count - 1))
        } else {
            0
        };
        let required_width = gap_width + item_width + suffix_width;
        if used_width.saturating_add(required_width) > available_width {
            break;
        }

        used_width += gap_width + item_width;
        visible_count += 1;
    }

    visible_count
}

fn truncate_string(value: &str, max_width: usize) -> String {
    truncate_with_ellipsis(value, max_width)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::data::{DailyClientInfo, DailyModelInfo, DailyUsage, UsageTokenBreakdown};
    use crate::tui::model::TuiConfig;
    use jiff::civil::Date;
    use ratatui::{backend::TestBackend, Terminal};

    fn make_app(width: u16) -> TuiModel {
        let config = TuiConfig {
            theme: Some(crate::theme::ThemeName::Blue),
            refresh: 0,
            no_refresh: false,
            no_spinner: false,
            client_universe: tokenx_engine::ClientUniverse::all(),
            initial_tab: None,
            effective_date: jiff::civil::Date::new(2026, 7, 26).unwrap(),
        };
        let mut app = TuiModel::new_for_test(config).unwrap();
        app.install_generation_fixture(
            tokenx_engine::FrozenUsageIndex::new(),
            Vec::new(),
            tokenx_engine::InputFootprint::default(),
        );
        app.terminal_width = width;
        app
    }

    fn app_with_models(width: u16, model_names: &[&str]) -> TuiModel {
        let mut app = make_app(width);
        let mut models = Vec::new();
        for name in model_names {
            models.push(DailyModelInfo {
                machine: None,
                provider: "provider".into(),
                model_id: (*name).into(),
                display_name: (*name).into(),
                workspace_key: None,
                workspace_label: None,
                tokens: UsageTokenBreakdown {
                    input: 100,
                    output: 10,
                    cache_read: 0,
                    cache_write: 0,
                    reasoning: 0,
                },
                cost: 1.0,
                messages: 1,
            });
        }
        let mut client_breakdown = BTreeMap::new();
        client_breakdown.insert(
            tokenx_engine::ClientId::Claude,
            DailyClientInfo {
                tokens: UsageTokenBreakdown::default(),
                cost: 1.0,
                models,
            },
        );
        app.usage_mut_for_test().daily = vec![DailyUsage {
            cost_provenance: Default::default(),
            date: Date::new(2026, 7, 1).unwrap(),
            tokens: UsageTokenBreakdown::default(),
            cost: 1.0,
            client_breakdown,
            message_count: 1,
            turn_count: 1,
        }];
        app
    }

    fn buffer_lines(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let buffer = terminal.backend().buffer();
        let width = buffer.area.width as usize;
        buffer
            .content()
            .chunks(width)
            .map(|row| {
                row.iter()
                    .map(|cell| cell.symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    fn app_with_days(dates: &[Date]) -> TuiModel {
        let mut app = app_with_models(120, &["test-model"]);
        let mut day = app.usage().daily[0].clone();
        let client = day.client_breakdown.values_mut().next().unwrap();
        client.tokens = client.models[0].tokens.clone();
        day.tokens = client.tokens.clone();
        app.usage_mut_for_test().daily = dates
            .iter()
            .rev()
            .map(|date| DailyUsage {
                cost_provenance: Default::default(),
                date: *date,
                ..day.clone()
            })
            .collect();
        app
    }

    #[test]
    fn daily_chart_combines_models_of_one_family_before_splitting_a_cell() {
        let mut app = app_with_models(120, &["gpt-5.5", "claude-sonnet-4-6", "claude-opus-4-7"]);
        let mut today = app.usage().daily[0].clone();
        let client = today.client_breakdown.values_mut().next().unwrap();
        for (model, tokens) in client.models.iter_mut().zip([380_000, 310_000, 310_000]) {
            model.tokens = UsageTokenBreakdown {
                input: tokens,
                ..Default::default()
            };
            client.tokens = client.tokens.checked_add(&model.tokens).unwrap();
        }
        today.tokens = client.tokens.clone();
        app.usage_mut_for_test().daily = vec![today];

        let mut terminal = Terminal::new(TestBackend::new(1, 3)).unwrap();
        terminal
            .draw(|frame| render_chart(frame, &app, ChartGranularity::Daily, frame.area()))
            .unwrap();
        let cell = &terminal.backend().buffer()[(0, 0)];
        assert_eq!(cell.symbol(), "▅");
        assert_eq!(cell.fg, app.model_color("claude-opus-4-7"));
        assert_eq!(cell.bg, app.model_color("gpt-5.5"));
    }

    #[test]
    fn daily_chart_fills_calendar_gaps_including_year_boundaries_and_leap_days() {
        for (first, last, expected, average) in [
            ("2026-09-01", "2026-09-02", "██████", 110),
            ("2026-09-01", "2026-09-03", "██  ██", 73),
            ("2026-12-31", "2027-01-02", "██  ██", 73),
            ("2024-02-28", "2024-03-01", "██  ██", 73),
            ("2026-02-28", "2026-03-01", "██████", 110),
        ] {
            let dates = [first, last].map(|date| date.parse::<Date>().unwrap());
            let app = app_with_days(&dates);
            assert_eq!(daily_chart_data(&app, 6).daily_average, Some(average));
            let mut terminal = Terminal::new(TestBackend::new(6, 6)).unwrap();
            terminal
                .draw(|frame| render_chart(frame, &app, ChartGranularity::Daily, frame.area()))
                .unwrap();

            assert_eq!(buffer_lines(&terminal)[3], expected, "{first} to {last}");
        }
    }

    #[test]
    fn daily_chart_keeps_sixty_recorded_dates_when_adding_gaps() {
        let first = Date::new(2026, 1, 1).unwrap();
        let dates: Vec<_> = (0..61)
            .map(|index| first + jiff::Span::new().days(index * 2))
            .collect();
        let mut app = app_with_days(&dates);
        app.usage_mut_for_test().daily[60].tokens.input = 1_000_000;
        assert_eq!(daily_chart_data(&app, 119).daily_average, Some(55));
        let mut terminal = Terminal::new(TestBackend::new(119, 6)).unwrap();
        terminal
            .draw(|frame| render_chart(frame, &app, ChartGranularity::Daily, frame.area()))
            .unwrap();

        let lines = buffer_lines(&terminal);
        assert!(lines[0].starts_with("avg/day 55"), "{}", lines[0]);
        assert_eq!(lines[3], format!("{}█", "█ ".repeat(59)));
        assert!(lines[5].starts_with("Jan 3"), "{}", lines[5]);
        assert!(lines[5].ends_with("May 1"), "{}", lines[5]);
        assert_eq!(app.usage().daily.len(), 61);
    }

    #[test]
    fn daily_chart_adds_older_dates_at_the_initial_bar_width() {
        let first = Date::new(2026, 1, 1).unwrap();
        let dates: Vec<_> = (0..100)
            .map(|index| first + jiff::Span::new().days(index))
            .collect();
        let app = app_with_days(&dates);

        for (width, expected_bar_width, expected_days, left_margin, right_margin) in [
            (120, 2, 60, 0, 0),
            (121, 2, 60, 0, 1),
            (122, 2, 61, 0, 0),
            (179, 2, 89, 0, 1),
            (180, 3, 60, 0, 0),
            (185, 3, 61, 1, 1),
        ] {
            let chart = daily_chart_data(&app, width);
            assert_eq!(chart.bar_width, expected_bar_width, "width {width}");
            assert_eq!(chart.bars.len(), expected_days, "width {width}");
            assert_eq!(
                chart.bars[0].date,
                format_numeric_month_day(dates[100 - expected_days]),
                "width {width}"
            );

            let mut terminal = Terminal::new(TestBackend::new(width, 6)).unwrap();
            terminal
                .draw(|frame| render_chart(frame, &app, ChartGranularity::Daily, frame.area()))
                .unwrap();
            assert_eq!(
                buffer_lines(&terminal)[3],
                format!(
                    "{}{}{}",
                    " ".repeat(left_margin),
                    "█".repeat(expected_bar_width * expected_days),
                    " ".repeat(right_margin)
                ),
                "width {width}"
            );
        }
    }

    #[test]
    fn daily_chart_uses_calendar_days_to_size_and_extend_the_initial_window() {
        let first = Date::new(2026, 1, 1).unwrap();
        let dates: Vec<_> = (0..70)
            .map(|index| first + jiff::Span::new().days(index * 2))
            .collect();
        let app = app_with_days(&dates);
        let chart = daily_chart_data(&app, 250);
        assert_eq!(chart.bar_width, 2);
        assert_eq!(chart.bars.len(), 63);
        assert_eq!(chart.bars[0].date, "01/15");

        let mut terminal = Terminal::new(TestBackend::new(250, 6)).unwrap();
        terminal
            .draw(|frame| render_chart(frame, &app, ChartGranularity::Daily, frame.area()))
            .unwrap();
        assert_eq!(
            buffer_lines(&terminal)[3],
            format!("{}██", "██  ".repeat(62))
        );
    }

    #[test]
    fn daily_chart_can_extend_into_a_gap_but_not_before_available_history() {
        let first = Date::new(2026, 1, 1).unwrap();
        let dates: Vec<_> = std::iter::once(first)
            .chain((9..69).map(|index| first + jiff::Span::new().days(index)))
            .collect();
        let app = app_with_days(&dates);

        let chart = daily_chart_data(&app, 127);
        assert_eq!(chart.bar_width, 2);
        assert_eq!(chart.bars[0].date, "01/07");
        assert_eq!(chart.bars[0].total, 0);
        assert_eq!(chart.bars[1].date, "01/10");
        assert_eq!(chart.bars[1].empty_days_before, 2);
        assert_eq!(chart.daily_average, Some(104));

        for (width, expected, first_label) in [
            (
                127,
                format!("{}{} ", " ".repeat(6), "█".repeat(120)),
                "Jan 7",
            ),
            (
                179,
                format!(
                    "{}██{}{}{}",
                    " ".repeat(20),
                    " ".repeat(16),
                    "█".repeat(120),
                    " ".repeat(21)
                ),
                "Jan 1",
            ),
        ] {
            let mut terminal = Terminal::new(TestBackend::new(width, 6)).unwrap();
            terminal
                .draw(|frame| render_chart(frame, &app, ChartGranularity::Daily, frame.area()))
                .unwrap();
            let lines = buffer_lines(&terminal);
            assert_eq!(lines[3], expected, "width {width}");
            assert!(
                lines[5].trim_start().starts_with(first_label),
                "{}",
                lines[5]
            );
        }
    }

    #[test]
    fn narrow_daily_chart_compresses_gaps_without_removing_recorded_dates() {
        let first = Date::new(2026, 1, 1).unwrap();
        let dates: Vec<_> = (0..61)
            .map(|index| first + jiff::Span::new().days(index * 2))
            .collect();
        let app = app_with_days(&dates);
        for width in [60, 100] {
            let chart = daily_chart_data(&app, width);
            assert_eq!(chart.bar_width, 1);
            assert_eq!(chart.bars.len(), 60);
            assert_eq!(chart.bars[0].date, "01/03");
            assert_eq!(chart.bars[59].date, "05/01");
            assert_eq!(chart.daily_average, Some(55));

            let mut terminal = Terminal::new(TestBackend::new(width, 6)).unwrap();
            terminal
                .draw(|frame| render_chart(frame, &app, ChartGranularity::Daily, frame.area()))
                .unwrap();
            let lines = buffer_lines(&terminal);
            assert_eq!(lines[3].matches('█').count(), 60);
            assert_eq!(lines[3].matches(' ').count(), width as usize - 60);
            assert!(lines[5].starts_with("Jan 3"), "{}", lines[5]);
            assert!(lines[5].ends_with("May 1"), "{}", lines[5]);
        }
    }

    #[test]
    fn legend_only_includes_complete_items_that_fit() {
        // '■' + space + 18-cell name = 20 cells per item, gaps are 2 cells, and
        // while models stay hidden 4 more cells are reserved for the `+N` suffix.
        let models = ["123456789012345678"; 5];
        assert_eq!(visible_legend_count(models, 18, 67), 2);
        assert_eq!(visible_legend_count(models, 18, 68), 3);
        assert_eq!(visible_legend_count(models, 18, 89), 3);
        assert_eq!(visible_legend_count(models, 18, 90), 4);
        // Once every model fits, the last item needs no suffix reservation.
        assert_eq!(visible_legend_count(models, 18, 107), 4);
        assert_eq!(visible_legend_count(models, 18, 108), 5);
    }

    #[test]
    fn legend_suffix_width_grows_with_the_hidden_count() {
        // 2-cell names make each item 4 cells ('■' + space + name), gaps 2.
        let models = ["aa"; 12];
        // Two items plus `+10` need 15 cells; three plus `+9` need 20.
        assert_eq!(visible_legend_count(models, 18, 14), 1);
        assert_eq!(visible_legend_count(models, 18, 15), 2);
        assert_eq!(visible_legend_count(models, 18, 19), 2);
        assert_eq!(visible_legend_count(models, 18, 20), 3);
    }

    #[test]
    fn legend_width_uses_rendered_character_width() {
        assert_eq!(visible_legend_count(["模型"], 18, 5), 0);
        assert_eq!(visible_legend_count(["模型"], 18, 6), 1);
        assert_eq!(visible_legend_count(["e\u{301}"], 18, 3), 1);
    }

    #[test]
    fn legend_fills_its_available_width_without_a_model_count_limit() {
        for terminal_width in [40, 120] {
            let app = app_with_models(terminal_width, &["a", "b", "c", "d", "e", "f", "g", "h"]);
            for (legend_width, expected) in [
                (32, "■ a  ■ b  ■ c  ■ d  ■ e  ■ f  +2"),
                (38, "■ a  ■ b  ■ c  ■ d  ■ e  ■ f  ■ g  ■ h"),
            ] {
                let mut terminal = Terminal::new(TestBackend::new(terminal_width, 1)).unwrap();
                terminal
                    .draw(|frame| render_legend(frame, &app, Rect::new(2, 0, legend_width, 1)))
                    .unwrap();

                assert_eq!(buffer_lines(&terminal)[0].trim(), expected);
            }
        }
    }

    #[test]
    fn legend_preserves_model_name_truncation() {
        let model = "model-with-a-long-name";
        for (terminal_width, expected) in [(40, "■ model-with-…"), (120, "■ model-with-a-long…")]
        {
            let app = app_with_models(terminal_width, &[model]);
            let mut terminal = Terminal::new(TestBackend::new(terminal_width, 1)).unwrap();
            terminal
                .draw(|frame| render_legend(frame, &app, frame.area()))
                .unwrap();

            assert_eq!(buffer_lines(&terminal)[0].trim_end(), expected);
        }
    }

    #[test]
    fn legend_renders_square_markers_and_a_fully_visible_overflow_suffix() {
        let app = app_with_models(
            120,
            &[
                "model-alpha-000001",
                "model-alpha-000002",
                "model-alpha-000003",
                "model-alpha-000004",
            ],
        );
        // Exactly three 20-cell items plus gaps and the `+1` suffix fit.
        let legend_width = (3 * 20 + 2 * 2 + 2 + 2) as u16;
        let mut terminal = Terminal::new(TestBackend::new(legend_width, 1)).unwrap();

        terminal
            .draw(|frame| render_legend(frame, &app, frame.area()))
            .unwrap();

        let row = buffer_lines(&terminal).remove(0);
        let row = row.trim_end();
        assert_eq!(row.matches('■').count(), 3, "{row}");
        assert!(!row.contains('●'), "{row}");
        assert!(row.ends_with("+1"), "suffix must be fully visible: {row}");
    }

    #[test]
    fn legend_keeps_the_overflow_suffix_when_no_model_fits() {
        let app = app_with_models(120, &["一个名字非常非常长的模型"]);
        // Too narrow for even one truncated item: the legend must still show
        // the overflow count instead of going blank.
        let mut terminal = Terminal::new(TestBackend::new(10, 1)).unwrap();

        terminal
            .draw(|frame| render_legend(frame, &app, frame.area()))
            .unwrap();

        let row = buffer_lines(&terminal).remove(0);
        let row = row.trim_end();
        assert!(!row.contains('■'), "{row}");
        assert_eq!(row, "+1");
    }

    #[test]
    fn chart_box_renders_its_title_and_border_above_the_snapshot() {
        let width = 120;
        let height = 30;
        let app = make_app(width);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let state = crate::tui::page_state::PageStates::default();
        let presentation = crate::tui::presentation::Presentation::for_view(&app, &state);
        let actions = crate::tui::actions::ActionSet::for_view(&app, &state, presentation);
        let mut artifacts = crate::tui::render_artifacts::RenderArtifacts::default();

        terminal
            .draw(|frame| {
                crate::tui::ui::overview_snapshot::render(
                    frame,
                    &app,
                    &state,
                    &mut artifacts,
                    frame.area(),
                    None,
                    &actions,
                )
            })
            .unwrap();

        let lines = buffer_lines(&terminal);
        let title_row = lines
            .iter()
            .position(|line| line.contains("Token per Day"))
            .expect("chart box title should render");
        let top_border = &lines[title_row];
        assert!(top_border.starts_with('┌'), "{top_border}");
        assert!(top_border.ends_with('┐'), "{top_border}");
        let snapshot_row = lines
            .iter()
            .position(|line| line.contains("Snapshot"))
            .expect("snapshot box should render below the chart box");
        assert!(title_row < snapshot_row);
        let bottom_border = &lines[snapshot_row - 1];
        assert!(
            bottom_border.starts_with('└') && bottom_border.ends_with('┘'),
            "{bottom_border}"
        );
    }
}
