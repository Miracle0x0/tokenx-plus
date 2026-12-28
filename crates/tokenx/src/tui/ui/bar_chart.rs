//! Stacked bar chart for the daily and hourly Overview views.
//!
//! Rendering contract (implemented in this module):
//! - Recorded bars and missing dates share the whole-cell width chosen by the
//!   caller. If the calendar interval cannot fit even at one column per day,
//!   missing dates share the remaining columns and may collapse to zero width.
//!   Any remainder is split between the left and right margins (the right gets
//!   any odd column). Recorded bars clip at the right edge if they cannot fit.
//! - The gridline, baseline, summary markers, and labels use the same centered
//!   chart area, without a y-axis gutter or title row.
//! - Rows relative to the chart area: bars occupy rows `0..h-2`, row `h-2` is a
//!   baseline of '─', row `h-1` holds the date labels.
//! - Full cells split two family colors vertically in eighths. Partial cells
//!   keep the panel background and divide the bar's width among families.
//! - A single dotted gridline ('┄') crosses the vertical middle of the bar
//!   field; it is drawn before the bars so it only shows through empty cells.
//! - A compact `peak {max}` marker overlays the top-right of bar row 0.
//!   The daily average mirrors it at the top-left when both markers fit.
//! - Date labels are anchored to the edges: first date left-aligned, last date
//!   right-aligned, middle recorded date centered under its bar when it fits.

use ratatui::prelude::*;

use super::widgets::format_tokens;
use crate::date_display::month_name;
use crate::terminal_text::{char_width, width_u16};
use crate::tui::model::TuiModel;

/// 8-level block characters for sub-cell precision (matching OpenTUI)
const BLOCKS: &[char] = &[' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// One model family's contribution, ordered from the bottom of the bar up.
#[derive(Debug, Clone)]
pub struct BarSegment {
    pub tokens: u64,
    pub color: Color,
}

/// Data for a single bar in the stacked chart
#[derive(Debug, Clone)]
pub struct StackedBarData {
    pub date: String,
    /// Missing dates since the preceding recorded bar; zero for the first bar.
    pub empty_days_before: usize,
    pub segments: Vec<BarSegment>,
    pub total: u64,
}

struct BarChartLayout {
    bar_width: usize,
    offsets: Vec<usize>,
    width: u16,
}

impl BarChartLayout {
    /// Place the selected series at its fixed width, compressing gaps only
    /// when the caller's one-column calendar interval exceeds the viewport.
    fn new(data: &[StackedBarData], available_width: u16, bar_width: usize) -> Self {
        let available_width = available_width as usize;
        let recorded_width = bar_width * data.len();
        let remaining_width = available_width - recorded_width.min(available_width);
        let empty_days: usize = data.iter().map(|bar| bar.empty_days_before).sum();
        let gap_width = remaining_width.min(empty_days * bar_width);
        let mut preceding_empty_days = 0;
        let mut preceding_gap_width = 0;
        let offsets = data
            .iter()
            .enumerate()
            .map(|(index, bar)| {
                if bar.empty_days_before > 0 {
                    preceding_empty_days += bar.empty_days_before;
                    preceding_gap_width = preceding_empty_days * gap_width / empty_days;
                }
                index * bar_width + preceding_gap_width
            })
            .collect();

        Self {
            bar_width,
            offsets,
            width: (recorded_width + gap_width).min(available_width) as u16,
        }
    }
}

/// Render a stacked bar chart showing the model family breakdown.
pub fn render_stacked_bar_chart(
    frame: &mut Frame,
    app: &TuiModel,
    area: Rect,
    data: &[StackedBarData],
    bar_width: usize,
    daily_average: Option<u64>,
) {
    if data.is_empty() || area.height < 2 || area.width == 0 {
        return;
    }

    let layout = BarChartLayout::new(data, area.width, bar_width);
    let area = Rect {
        x: area.x + (area.width - layout.width) / 2,
        width: layout.width,
        ..area
    };
    let chart_height = area.height.saturating_sub(2) as usize;

    let peak = data.iter().map(|bar| bar.total).max().unwrap();
    let log_peak = app
        .settings
        .overview_log_scale
        .then(|| (peak as f64).ln_1p());

    let buf = frame.buffer_mut();

    // Dotted mid gridline, drawn before the bars so they overwrite it and it
    // only shows through the empty cells above shorter bars.
    if chart_height >= 4 {
        let grid_y = area.y + (chart_height / 2) as u16;
        for x in area.x..area.x + area.width {
            buf[(x, grid_y)]
                .set_char('┄')
                .set_style(Style::default().fg(app.theme.visualization.grid));
        }
    }

    let mut bands = Vec::new();
    for (bar, &offset) in data.iter().zip(&layout.offsets) {
        if offset >= area.width as usize {
            break;
        }
        if bar.total == 0 || bar.segments.is_empty() {
            continue;
        }

        // Work in raw tokens. In log mode, adjust the full-height range for
        // this bar so only its height changes, preserving family proportions.
        let total = bar.total as f64;
        let full_height_tokens = match log_peak {
            Some(log_peak) => (log_peak / total.ln_1p()) * total,
            None => peak as f64,
        };
        let row_boundary = |row: usize| row as f64 * full_height_tokens / chart_height as f64;
        let width = layout.bar_width.min(area.width as usize - offset);
        bands.clear();
        let mut bottom = 0_u64;
        for segment in &bar.segments {
            let top = bottom
                .checked_add(segment.tokens)
                .expect("bar token total exceeds u64::MAX");
            bands.push(Band {
                start: bottom as f64,
                end: top as f64,
                color: segment.color,
            });
            bottom = top;
        }

        for row in 0..chart_height {
            let start = row_boundary(row);
            if start >= total {
                break;
            }
            let end = row_boundary(row + 1);
            let fill = (total - start) / (end - start);
            let eighths = (fill * 8.0).floor().clamp(1.0, 8.0) as usize;
            let y = area.y + (chart_height - 1 - row) as u16;
            let end = end.min(total);
            let first = bands.partition_point(|band| band.end <= start);
            let last = bands.partition_point(|band| band.start < end);
            let row_area = Rect::new(area.x + offset as u16, y, width as u16, 1);
            render_bar_row(buf, row_area, &bands[first..last], start, end, eighths);
        }
    }

    // Baseline separating the bars from the date labels
    let baseline_y = area.y + area.height - 2;
    for x in area.x..area.x + area.width {
        buf[(x, baseline_y)]
            .set_char('─')
            .set_style(Style::default().fg(app.theme.visualization.grid));
    }

    // Compact summary markers on the top bar row; drawn after the
    // bars with an explicit background so it reads over any bar beneath it.
    if chart_height > 0 {
        let peak_label =
            rust_i18n::t!("tui.ui.bar_chart.peak", max = compact_tokens(peak)).into_owned();
        let peak_width = width_u16(peak_label.as_str());
        if area.width >= peak_width + 2 {
            let peak_x = area.x + area.width - peak_width;
            let style = Style::default()
                .fg(app.theme.text.secondary)
                .bg(app.theme.surface.panel);
            buf.set_string(peak_x, area.y, &peak_label, style);

            if let Some(average) = daily_average {
                let average_label = rust_i18n::t!(
                    "tui.ui.bar_chart.daily_average",
                    average = compact_tokens(average)
                );
                if area.width >= width_u16(average_label.as_ref()) + peak_width + 2 {
                    buf.set_string(area.x, area.y, &average_label, style);
                }
            }
        }
    }

    render_date_labels(buf, app, area, data, &layout);
}

/// Date labels anchored to the edges of the chart: first date left-aligned at
/// `area.x`, last date right-aligned to end at the right edge, and — unless the
/// app is very narrow — the middle recorded date centered under its bar. When
/// labels would overlap, the middle one is dropped first; if the remaining two
/// still collide, the right one is truncated from the left, keeping its tail.
fn render_date_labels(
    buf: &mut Buffer,
    app: &TuiModel,
    area: Rect,
    data: &[StackedBarData],
    layout: &BarChartLayout,
) {
    let label_y = area.y + area.height - 1;
    let is_very_narrow = app.is_very_narrow();
    let bar_count = data.len();

    let first_label = format_date_label(&data[0].date, is_very_narrow);
    let first_width = width_u16(first_label.as_str());

    let mut labels: Vec<(String, u16)> = vec![(first_label, area.x)];

    if bar_count > 1 {
        let last_label = format_date_label(&data[bar_count - 1].date, is_very_narrow);
        let last_width = width_u16(last_label.as_str());

        if !is_very_narrow && bar_count > 2 {
            let middle_label = format_date_label(&data[bar_count / 2].date, is_very_narrow);
            let middle_width = width_u16(middle_label.as_str());
            let middle_center = layout.offsets[bar_count / 2] + layout.bar_width / 2;
            if let Some(middle_x) = middle_center.checked_sub(middle_width as usize / 2) {
                // Keep labels separated while following the bar's actual position.
                if middle_x > first_width as usize
                    && middle_x + middle_width as usize + (last_width as usize)
                        < area.width as usize
                {
                    labels.push((middle_label, area.x + middle_x as u16));
                }
            }
        }

        let last_label = if first_width + last_width + 1 > area.width {
            // Still colliding without the middle label: truncate the right
            // label from the left, keeping its tail.
            let keep = area.width.saturating_sub(first_width + 1) as usize;
            truncate_left_to_width(&last_label, keep)
        } else {
            last_label
        };
        let last_width = width_u16(last_label.as_str());
        if last_width > 0 {
            labels.push((last_label, area.x + area.width - last_width));
        }
    }

    for (label, label_x) in labels {
        buf.set_string(
            label_x,
            label_y,
            &label,
            Style::default().fg(app.theme.text.secondary),
        );
    }
}

fn truncate_left_to_width(label: &str, max_width: usize) -> String {
    let mut width = 0;
    let mut kept = Vec::new();
    for ch in label.chars().rev() {
        let ch_width = char_width(ch);
        if width + ch_width > max_width {
            break;
        }
        kept.push(ch);
        width += ch_width;
    }
    kept.into_iter().rev().collect()
}

/// Format a raw `month/day` date string for the label row.
fn format_date_label(date_str: &str, is_very_narrow: bool) -> String {
    if let Some((month_str, day_str)) = date_str.split_once('/') {
        if let (Ok(month), Ok(day)) = (month_str.parse::<usize>(), day_str.parse::<u32>()) {
            if (1..=12).contains(&month) {
                return if is_very_narrow {
                    format!("{}/{}", month, day)
                } else {
                    rust_i18n::t!(
                        "tui.date.month_day",
                        month = month_name(month as u32, true),
                        day = day
                    )
                    .into_owned()
                };
            }
        }
    }
    date_str.to_string()
}

/// Compact token count for the summary markers: when the integer part has 2+
/// digits, drop the decimal ("38.2B" -> "38B", "123.4B" -> "123B"; "2.1B"
/// stays as-is).
fn compact_tokens(tokens: u64) -> String {
    let formatted = format_tokens(tokens);
    if let Some(dot) = formatted.find('.') {
        let int_digits = formatted[..dot]
            .chars()
            .filter(|c| c.is_ascii_digit())
            .count();
        if int_digits >= 2 {
            let unit = formatted[dot + 1..].trim_start_matches(|c: char| c.is_ascii_digit());
            return format!("{}{}", &formatted[..dot], unit);
        }
    }
    formatted
}

struct Band {
    start: f64,
    end: f64,
    color: Color,
}

impl Band {
    fn overlap(&self, start: f64, end: f64) -> f64 {
        (self.end.min(end) - self.start.max(start)).max(0.0)
    }
}

fn render_bar_row(
    buf: &mut Buffer,
    area: Rect,
    bands: &[Band],
    start: f64,
    end: f64,
    eighths: usize,
) {
    if let [band] = bands {
        for x in area.x..area.right() {
            buf[(x, area.y)]
                .set_char(BLOCKS[eighths])
                .set_fg(band.color);
        }
        return;
    }

    if eighths < 8 {
        // One foreground per column. Largest remainder allocation keeps a
        // substantial middle share visible even when it straddles a boundary.
        let mut widths: Vec<_> = bands
            .iter()
            .map(|band| {
                let share = band.overlap(start, end) / (end - start) * f64::from(area.width);
                (share as u16, share.fract())
            })
            .collect();
        let assigned: u16 = widths.iter().map(|(n, _)| n).sum();
        for _ in assigned..area.width {
            let (count, remainder) = widths
                .iter_mut()
                .rev()
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap();
            *count += 1;
            *remainder = 0.0;
        }
        let mut x = area.x;
        for (band, (count, _)) in bands.iter().zip(widths) {
            for _ in 0..count {
                buf[(x, area.y)]
                    .set_char(BLOCKS[eighths])
                    .set_fg(band.color);
                x += 1;
            }
        }
        return;
    }

    // Keep a horizontal boundary across the bar when two colors fit.
    // For more colors, give each column an equal part of this row's range.
    let step = (end - start) / f64::from(area.width);
    for x in area.x..area.right() {
        let (from, to) = if bands.len() == 2 {
            (start, end)
        } else {
            let from = start + f64::from(x - area.x) * step;
            (from, from + step)
        };
        let (ch, style) = full_bar_cell(bands, from, to);
        buf[(x, area.y)].set_char(ch).set_style(style);
    }
}

/// A cell has two colors. Keep the two largest overlaps in stack order.
fn full_bar_cell(bands: &[Band], start: f64, end: f64) -> (char, Style) {
    let mut first = (0.0, 0);
    let mut second = (0.0, 0);
    for (index, band) in bands.iter().enumerate() {
        let share = band.overlap(start, end);
        if share > first.0 {
            second = first;
            first = (share, index);
        } else if share > second.0 {
            second = (share, index);
        }
    }
    let ((bottom, lower), (top, upper)) = if first.1 < second.1 {
        (first, second)
    } else {
        (second, first)
    };
    let split = (8.0 * bottom / (bottom + top)).round() as usize;
    let lower = bands[lower].color;
    let upper = bands[upper].color;
    match split {
        0 => ('█', Style::default().fg(upper)),
        8 => ('█', Style::default().fg(lower)),
        _ => (BLOCKS[split], Style::default().fg(lower).bg(upper)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::model::TuiConfig;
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
        app.terminal_width = width;
        app
    }

    fn bar(date: &str, total: u64) -> StackedBarData {
        segmented_bar(date, &[(total, Color::Green)])
    }

    fn segmented_bar(date: &str, parts: &[(u64, Color)]) -> StackedBarData {
        StackedBarData {
            date: date.to_string(),
            empty_days_before: 0,
            segments: parts
                .iter()
                .map(|&(tokens, color)| BarSegment { tokens, color })
                .collect(),
            total: parts.iter().map(|&(tokens, _)| tokens).sum(),
        }
    }

    fn render_chart(
        app: &TuiModel,
        area: Rect,
        data: &[StackedBarData],
        width: u16,
        height: u16,
    ) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let day_count = data.len() + data.iter().map(|bar| bar.empty_days_before).sum::<usize>();
        let bar_width = (area.width as usize / day_count.max(1)).max(1);
        terminal
            .draw(|frame| render_stacked_bar_chart(frame, app, area, data, bar_width, None))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn row_string(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect()
    }

    #[test]
    fn linear_chart_keeps_a_large_middle_share_across_two_rows() {
        let app = make_app(120);
        let today = segmented_bar(
            "1/6",
            &[
                (600_000, Color::Red),
                (800_000, Color::Blue),
                (600_000, Color::Green),
            ],
        );
        let data = [bar("1/5", 8_000_000), today];
        let buf = render_chart(&app, Rect::new(0, 0, 4, 10), &data, 4, 10);
        for x in 2..4 {
            let lower = &buf[(x, 7)];
            assert_eq!(lower.symbol(), "▅");
            assert_eq!((lower.fg, lower.bg), (Color::Red, Color::Blue));
            let upper = &buf[(x, 6)];
            assert_eq!(upper.symbol(), "▃");
            assert_eq!((upper.fg, upper.bg), (Color::Blue, Color::Green));
            assert_eq!(buf[(x, 5)].symbol(), " ");
        }
    }

    #[test]
    fn linear_row_boundary_excludes_the_family_ending_on_it() {
        let app = make_app(120);
        // Ten tokens per row. Converting 10 to a share of 77 and back
        // would include a sliver of red and split this row across columns.
        let today = segmented_bar(
            "1/6",
            &[(10, Color::Red), (5, Color::Blue), (62, Color::Green)],
        );
        let data = [bar("1/5", 80), today];
        let buf = render_chart(&app, Rect::new(0, 0, 4, 10), &data, 4, 10);
        for x in 2..4 {
            let cell = &buf[(x, 6)];
            assert_eq!(cell.symbol(), "▄");
            assert_eq!((cell.fg, cell.bg), (Color::Blue, Color::Green));
        }
    }

    #[test]
    fn crowded_full_row_shows_the_two_largest_shares_or_uses_extra_columns() {
        let app = make_app(120);
        let data = [segmented_bar(
            "1/6",
            &[(2, Color::Red), (3, Color::Blue), (3, Color::Green)],
        )];
        let narrow = render_chart(&app, Rect::new(0, 0, 1, 3), &data, 1, 3);
        let cell = &narrow[(0, 0)];
        assert_eq!(cell.symbol(), "▄");
        assert_eq!((cell.fg, cell.bg), (Color::Blue, Color::Green));

        let wide = render_chart(&app, Rect::new(0, 0, 2, 3), &data, 2, 3);
        assert_eq!(row_string(&wide, 0), "▄▂");
        assert_eq!(
            (wide[(0, 0)].fg, wide[(0, 0)].bg),
            (Color::Red, Color::Blue)
        );
        assert_eq!(
            (wide[(1, 0)].fg, wide[(1, 0)].bg),
            (Color::Blue, Color::Green)
        );
    }

    #[test]
    fn partial_rows_use_the_bar_width_without_filling_the_empty_background() {
        let app = make_app(120);
        let today = segmented_bar(
            "1/6",
            &[(15, Color::Red), (20, Color::Blue), (15, Color::Green)],
        );
        let data = [bar("1/5", 800), today];
        for expected in [
            vec![Color::Blue],
            vec![Color::Red, Color::Blue],
            vec![Color::Red, Color::Blue, Color::Blue, Color::Green],
        ] {
            let width = expected.len() as u16 * 2;
            let buf = render_chart(&app, Rect::new(0, 0, width, 10), &data, width, 10);
            for (i, color) in expected.into_iter().enumerate() {
                let x = width / 2 + i as u16;
                let cell = &buf[(x, 7)];
                assert_eq!(cell.symbol(), "▄");
                assert_eq!(cell.fg, color);
                assert_eq!(cell.bg, buf[(x, 6)].bg);
            }
        }
    }

    #[test]
    fn log_scale_lifts_small_bars_and_keeps_raw_model_shares() {
        let mut app = make_app(120);
        let small = segmented_bar("1/6", &[(75, Color::Blue), (180, Color::Green)]);
        let data = [bar("1/5", 0), small, bar("1/7", 32_767)];
        let area = Rect::new(0, 0, 3, 10);
        let linear = render_chart(&app, area, &data, 3, 10);
        assert_eq!(row_string(&linear, 7), " ▁█");
        assert_eq!(row_string(&linear, 6), "  █");

        app.settings.overview_log_scale = true;
        let log = render_chart(&app, area, &data, 3, 10);
        // ln(256) / ln(32768) fills 8/15 of the eight rows.
        assert_eq!(row_string(&log, 2), "  █");
        assert_eq!(row_string(&log, 3), " ▂█");
        assert_eq!(row_string(&log, 4), "┄██");
        assert_eq!(row_string(&log, 7), " ██");
        assert_eq!(log[(1, 7)].fg, Color::Blue);
        // The blue segment occupies 75/255 of the scaled bar, about 1.25 rows.
        assert_eq!(log[(1, 6)].symbol(), "▂");
        assert_eq!(
            (log[(1, 6)].fg, log[(1, 6)].bg),
            (Color::Blue, Color::Green)
        );
        for y in 3..=5 {
            assert_eq!(log[(1, y)].fg, Color::Green);
        }
    }

    #[test]
    fn log_scale_leaves_zero_usage_empty_and_reports_the_actual_peak() {
        let mut app = make_app(120);
        app.settings.overview_log_scale = true;
        let area = Rect::new(0, 0, 12, 8);
        let buf = render_chart(&app, area, &[bar("1/5", 0)], 12, 8);
        assert!(row_string(&buf, 0).ends_with("peak 0"));
        assert_eq!(row_string(&buf, 3), "┄".repeat(12));
        assert_eq!(row_string(&buf, 5), " ".repeat(12));
    }

    #[test]
    fn bars_have_equal_widths_with_centered_margins() {
        let app = make_app(120);
        let data: Vec<StackedBarData> = (0..7)
            .map(|i| {
                let mut bar = bar(&format!("1/{}", i + 1), 100);
                bar.segments[0].color = if i % 2 == 0 {
                    Color::Green
                } else {
                    Color::Blue
                };
                bar
            })
            .collect();

        // Divisible widths, even/odd remainders, and one-column bars.
        for (width, bar_width, left_margin, right_margin) in [
            (35, 5, 0, 0),
            (39, 5, 2, 2),
            (40, 5, 2, 3),
            (7, 1, 0, 0),
            (6, 1, 0, 0),
        ] {
            let area = Rect::new(2, 1, width, 10);
            let buf = render_chart(&app, area, &data, area.right() + 2, 12);
            let chart_start = area.x + left_margin;
            let chart_end = area.right() - right_margin;
            let bar_y = area.bottom() - 3;

            for x in chart_start..chart_end {
                let bar_index = ((x - chart_start) / bar_width) as usize;
                assert_eq!(buf[(x, bar_y)].symbol(), "█", "width {width}, x {x}");
                assert_eq!(
                    buf[(x, bar_y)].fg,
                    data[bar_index].segments[0].color,
                    "width {width}, x {x} belongs to bar {bar_index}"
                );
            }
            for y in area.y..area.bottom() {
                for x in (0..chart_start).chain(chart_end..buf.area.width) {
                    assert_eq!(buf[(x, y)].symbol(), " ", "width {width}, ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn missing_dates_match_bar_width_except_when_the_calendar_cannot_fit() {
        let app = make_app(120);
        for (width, gaps, expected) in [
            // Five dates at two columns each, with one unused column on the right.
            (11, vec![0, 1, 1], "██  ██  ██ "),
            (12, vec![0, 1, 3], "  █ █   █   "),
            (13, vec![0, 0, 0, 1, 0, 0, 0], "  ███ ████   "),
            // Five missing dates share two columns, keeping all recorded bars.
            (5, vec![0, 2, 3], "██  █"),
            (3, vec![0, 2, 3], "███"),
            // A long interval keeps one-column recorded bars and compresses its gap.
            (11, vec![0, 0, 1_000_000], "██        █"),
        ] {
            let data: Vec<_> = gaps
                .into_iter()
                .map(|empty_days_before| {
                    let mut bar = bar("1/5", 100);
                    bar.empty_days_before = empty_days_before;
                    bar
                })
                .collect();
            let area = Rect::new(0, 0, width, 8);
            let buf = render_chart(&app, area, &data, width, 8);
            assert_eq!(row_string(&buf, 5), expected, "width {width}");
        }
    }

    #[test]
    fn missing_dates_leave_the_gridline_visible() {
        let app = make_app(120);
        let mut data = vec![bar("1/5", 100), bar("1/7", 100), bar("1/9", 100)];
        data[1].empty_days_before = 1;
        data[2].empty_days_before = 1;
        let area = Rect::new(0, 0, 10, 8);
        let buf = render_chart(&app, area, &data, 10, 8);

        assert_eq!(row_string(&buf, 3), "██┄┄██┄┄██");
        assert_eq!(row_string(&buf, 6), "──────────");
    }

    #[test]
    fn baseline_row_is_all_horizontal_lines() {
        let app = make_app(120);
        let data = vec![bar("1/5", 100), bar("1/6", 0), bar("1/7", 50)];
        let area = Rect::new(0, 0, 30, 8);
        let buf = render_chart(&app, area, &data, 30, 8);

        let baseline_y = area.y + area.height - 2;
        for x in area.x..area.x + area.width {
            assert_eq!(buf[(x, baseline_y)].symbol(), "─");
            assert_eq!(buf[(x, baseline_y)].fg, app.theme.visualization.grid);
        }
    }

    #[test]
    fn summary_labels_mirror_each_other_at_the_centered_chart_edges() {
        let mut app = make_app(120);
        app.settings.overview_log_scale = true;
        let data = vec![bar("1/5", 38_200_000_000), bar("1/6", 100)];
        // Two 15-column bars leave one unused column on either side.
        let area = Rect::new(2, 1, 32, 8);
        let mut terminal = Terminal::new(TestBackend::new(36, 10)).unwrap();
        terminal
            .draw(|frame| {
                render_stacked_bar_chart(frame, &app, area, &data, 15, Some(19_100_000_050))
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let row = row_string(buf, area.y);

        for (label, start_x) in [("avg/day 19B", 3), ("peak 38B", 25)] {
            let rendered: String = row.chars().skip(start_x).take(label.len()).collect();
            assert_eq!(rendered, label);
            assert_eq!(buf[(start_x as u16, area.y)].fg, app.theme.text.secondary);
            assert_eq!(buf[(start_x as u16, area.y)].bg, app.theme.surface.panel);
        }
    }

    #[test]
    fn summary_labels_do_not_overlap_when_the_chart_is_narrow() {
        let app = make_app(120);
        let data = vec![bar("1/5", 100)];
        for (width, show_average) in [(20, false), (21, true)] {
            let mut terminal = Terminal::new(TestBackend::new(width, 8)).unwrap();
            terminal
                .draw(|frame| {
                    render_stacked_bar_chart(
                        frame,
                        &app,
                        Rect::new(0, 0, width, 8),
                        &data,
                        width as usize,
                        Some(100),
                    )
                })
                .unwrap();
            let row = row_string(terminal.backend().buffer(), 0);
            assert!(row.ends_with("peak 100"), "{row}");
            assert_eq!(row.starts_with("avg/day 100"), show_average, "{row}");
        }
    }

    #[test]
    fn compact_tokens_drops_decimals_for_two_or_more_integer_digits() {
        assert_eq!(compact_tokens(38_200_000_000), "38B");
        assert_eq!(compact_tokens(123_400_000_000), "123B");
        assert_eq!(compact_tokens(2_100_000_000), "2.1B");
        assert_eq!(compact_tokens(500), "500");
    }

    #[test]
    fn mid_gridline_shows_only_through_empty_cells() {
        let app = make_app(120);
        // Left half full height, right half empty.
        let data = vec![bar("1/5", 100), bar("1/6", 0)];
        let area = Rect::new(0, 0, 20, 10);
        let buf = render_chart(&app, area, &data, 20, 10);

        let chart_height = area.height - 2;
        let grid_y = area.y + chart_height / 2;
        // Full bar overwrites the gridline on the left half.
        assert_eq!(buf[(2, grid_y)].symbol(), "█");
        // Empty bar lets the gridline show through on the right half.
        assert_eq!(buf[(15, grid_y)].symbol(), "┄");
        assert_eq!(buf[(15, grid_y)].fg, app.theme.visualization.grid);
    }

    #[test]
    fn date_labels_anchor_to_the_centered_chart_edges() {
        let app = make_app(120);
        let data = vec![bar("1/5", 10), bar("6/15", 20), bar("12/25", 30)];
        // Three 13-column bars, with one unused column on either side.
        let area = Rect::new(3, 2, 41, 8);
        let buf = render_chart(&app, area, &data, 46, 12);

        let label_y = area.y + area.height - 1;
        let row = row_string(&buf, label_y);
        let inner: String = row
            .chars()
            .skip(area.x as usize)
            .take(area.width as usize)
            .collect();
        assert!(
            inner.starts_with(" Jan 5"),
            "first date after the left margin: {inner:?}"
        );
        assert!(
            inner.ends_with("Dec 25 "),
            "last date before the right margin: {inner:?}"
        );
        assert!(inner.contains("Jun 15"), "middle date centered: {inner:?}");
        let middle_start = inner.find("Jun 15").unwrap();
        let expected = (area.width as usize - "Jun 15".len()) / 2;
        assert!(
            middle_start.abs_diff(expected) <= 1,
            "middle label roughly centered at {middle_start}, expected ~{expected}"
        );
    }

    #[test]
    fn middle_date_label_follows_its_bar_after_a_gap() {
        let app = make_app(120);
        let mut data: Vec<_> = [1, 2, 3, 9, 10, 11, 12]
            .into_iter()
            .map(|day| bar(&format!("1/{day}"), 100))
            .collect();
        data[3].empty_days_before = 5;
        let area = Rect::new(0, 0, 41, 8);
        let buf = render_chart(&app, area, &data, 41, 8);

        // Twelve dates at three columns each, with a two-column left margin.
        // Jan 9 starts at x=26; its five-column label centers at x=27.
        assert_eq!(row_string(&buf, 7).find("Jan 9"), Some(25));
    }

    #[test]
    fn very_narrow_app_renders_only_two_labels() {
        let app = make_app(50);
        let data = vec![bar("1/5", 10), bar("6/15", 20), bar("12/25", 30)];
        let area = Rect::new(0, 0, 30, 8);
        let buf = render_chart(&app, area, &data, 30, 8);

        let label_y = area.y + area.height - 1;
        let inner = row_string(&buf, label_y);
        assert!(inner.starts_with("1/5"), "first date at area.x: {inner:?}");
        assert!(
            inner.ends_with("12/25"),
            "last date at right edge: {inner:?}"
        );
        assert!(
            !inner.contains("6/15"),
            "very narrow apps drop the middle label: {inner:?}"
        );
    }

    #[test]
    fn tiny_and_empty_inputs_do_not_panic() {
        let app = make_app(120);
        let data = vec![bar("1/5", 100), bar("1/6", 50)];
        for (width, height) in [(0, 0), (1, 0), (0, 1), (1, 1), (4, 1), (3, 2), (1, 5)] {
            let _ = render_chart(&app, Rect::new(0, 0, width, height), &data, 8, 8);
        }
        let _ = render_chart(&app, Rect::new(0, 0, 8, 8), &[], 8, 8);
    }
}
