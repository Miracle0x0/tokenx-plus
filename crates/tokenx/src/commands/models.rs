use crate::acquisition::build_generation;
use crate::claude_diagnostics;
use crate::cli::{
    ModelsPlan, ResolvedDateRange, ResolvedInputScope, ResolvedModelsPlan, StartupSnapshot,
};
use crate::commands::render::{dim_borders, format_currency, LightSpinner, TABLE_PRESET};
use crate::commands::shared::emit_client_diagnostics;
use crate::formatting::{
    format_cache_hit_rate, format_cost_per_million, format_tokens_with_commas,
    get_client_display_names, get_provider_display_name, truncate_model_display_name,
};
use crate::generation_cache::{load_generation_cache, CacheResult};
use anyhow::Result;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use tokenx_engine::projection::{ModelProjection, UsageModelEntry, UsageTokenBreakdown};
use tokenx_engine::{AcquisitionEngine, ClientId, ClientSelection, Generation, GroupBy};

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelsReport {
    data: serde_json::Value,
    health: tokenx_engine::input_health::HealthSummary,
    metadata: ModelsMetadata,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelsMetadata {
    input_footprint: tokenx_engine::InputFootprint,
    processing_time_ms: u64,
    pricing_status: tokenx_engine::pricing::PricingStatus,
    pricing_diagnostics: Vec<tokenx_engine::pricing::PricingDiagnostic>,
}

#[derive(Debug, thiserror::Error)]
#[error("Models projection token totals exceed u64::MAX")]
struct ModelsProjectionOverflow;

fn checked_add_tokens(
    total: &UsageTokenBreakdown,
    tokens: &UsageTokenBreakdown,
) -> Result<UsageTokenBreakdown, ModelsProjectionOverflow> {
    total.checked_add(tokens).ok_or(ModelsProjectionOverflow)
}

fn model_totals(
    models: &[UsageModelEntry],
) -> Result<UsageTokenBreakdown, ModelsProjectionOverflow> {
    models
        .iter()
        .try_fold(UsageTokenBreakdown::default(), |total, model| {
            checked_add_tokens(&total, &model.tokens)
        })
}

fn model_clients_include(model: &UsageModelEntry, client: ClientId) -> bool {
    model.clients.contains(&client)
}

fn models_generation(acquisition: &AcquisitionEngine, path: &Path) -> Result<Generation> {
    let prepared = acquisition.prepare()?;
    // The CLI always checks the current inputs, even for a fresh cache.
    // Age alone does not invalidate a generation confirmed by this inventory.
    match load_generation_cache(path, acquisition.config()) {
        CacheResult::Fresh(generation)
        | CacheResult::Stale {
            generation,
            retry_backoff: None,
        } if prepared.can_reuse_generation(&generation) => {
            return Ok(generation
                .with_pricing_diagnostics(acquisition.pricing_snapshot().diagnostics().to_vec()));
        }
        CacheResult::Failure(failure) => {
            eprintln!(
                "{}",
                rust_i18n::t!("commands.models.cache_rebuild", failure = failure)
            );
        }
        _ => {}
    }
    build_generation(acquisition, prepared)
}

pub(crate) fn run_models(plan: ResolvedModelsPlan, no_spinner: bool) -> Result<()> {
    use std::time::Instant;

    let ModelsPlan {
        json,
        startup:
            StartupSnapshot {
                offline: _,
                paths,
                input:
                    ResolvedInputScope {
                        home: home_dir,
                        client_roots,
                        universe,
                        restricted,
                    },
                settings,
                calendar,
                pricing,
            },
        date:
            ResolvedDateRange {
                range: date_range_filter,
                label: date_range,
                relative: _,
                effective_date: _,
            },
        benchmark,
        no_spinner: _,
        group_by,
    } = plan;

    let spinner =
        (!no_spinner).then(|| LightSpinner::start(rust_i18n::t!("commands.models.scanning")));
    let start = Instant::now();
    let acquisition = crate::acquisition::acquisition_engine_with_client_roots(
        paths.cache_dir(),
        home_dir,
        universe.clone(),
        date_range_filter,
        settings.scanner,
        calendar,
        pricing,
        client_roots,
        settings.model_mappings.clone(),
    )?;
    let resolved_home_dir = acquisition.config().resolved_home_dir().to_path_buf();
    let generation = models_generation(&acquisition, &paths.generation_cache_file())?;
    let clients = ClientSelection::all(generation.universe());
    let data = generation.project_models(&clients, group_by)?;
    let input_footprint = generation.input_footprint().clone();
    let health = generation.health();
    let pricing_status = generation.pricing_status();
    let pricing_diagnostics = generation.pricing_diagnostics().to_vec();

    if let Some(spinner) = spinner {
        spinner.stop();
    }
    crate::commands::shared::emit_health_summary(health);
    let processing_time_ms = start.elapsed().as_millis();
    let claude_has_usage = data
        .models
        .iter()
        .any(|model| model_clients_include(model, ClientId::Claude));
    let diagnostics = claude_diagnostics::diagnostics_for_empty_explicit_models(
        &resolved_home_dir,
        restricted && universe.contains(ClientId::Claude),
        if claude_has_usage { 1 } else { 0 },
    );
    emit_client_diagnostics(&diagnostics);

    if json {
        let output = ModelsReport {
            data: crate::report::build_models_report_value(&data, &group_by),
            health: health.clone(),
            metadata: ModelsMetadata {
                input_footprint,
                processing_time_ms: processing_time_ms as u64,
                pricing_status,
                pricing_diagnostics,
            },
        };
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        emit_pricing_warning(pricing_status, &pricing_diagnostics, &data);
        render_models_table(&data, &group_by, date_range.as_deref())?;
    }

    if benchmark {
        use colored::Colorize;
        eprintln!(
            "{}",
            format!(
                "  {}",
                rust_i18n::t!("commands.models.processing_time", ms = processing_time_ms)
            )
            .bright_black()
        );
    }

    Ok(())
}

fn render_models_table(
    data: &ModelProjection,
    group_by: &GroupBy,
    date_range: Option<&str>,
) -> Result<()> {
    use comfy_table::{Attribute, Cell, Color, ContentArrangement, Table};

    let mut table = Table::new();
    table.load_preset(TABLE_PRESET);
    table.set_content_arrangement(if std::io::stdout().is_terminal() {
        ContentArrangement::DynamicFullWidth
    } else {
        ContentArrangement::Dynamic
    });
    table.enforce_styling();

    let workspace_grouping = *group_by == GroupBy::WorkspaceModel;
    let mut header = Vec::new();
    if *group_by == GroupBy::MachineModel {
        header.push(Cell::new(rust_i18n::t!("commands.models.header.machine")).fg(Color::Cyan));
    }
    if workspace_grouping {
        header.push(Cell::new(rust_i18n::t!("commands.models.header.workspace")).fg(Color::Cyan));
    }
    header.extend([
        Cell::new(rust_i18n::t!("commands.models.header.model")).fg(Color::Cyan),
        Cell::new(rust_i18n::t!("commands.models.header.client")).fg(Color::Cyan),
        Cell::new(rust_i18n::t!("commands.models.header.provider")).fg(Color::Cyan),
        Cell::new(rust_i18n::t!("commands.models.header.input")).fg(Color::Cyan),
        Cell::new(rust_i18n::t!("commands.models.header.output")).fg(Color::Cyan),
        Cell::new(rust_i18n::t!("commands.models.header.cache_hit")).fg(Color::Cyan),
        Cell::new(rust_i18n::t!("commands.models.header.cache_read")).fg(Color::Cyan),
        Cell::new(rust_i18n::t!("commands.models.header.cache_write")).fg(Color::Cyan),
        Cell::new(rust_i18n::t!("commands.models.header.total")).fg(Color::Cyan),
        Cell::new(rust_i18n::t!("commands.models.header.cost")).fg(Color::Cyan),
        Cell::new(rust_i18n::t!("commands.models.header.cost_per_million")).fg(Color::Cyan),
    ]);
    table.set_header(header);

    for model in &data.models {
        let mut row = Vec::new();
        if *group_by == GroupBy::MachineModel {
            row.push(Cell::new(
                model
                    .machine
                    .as_deref()
                    .expect("machine grouping carries a label"),
            ));
        }
        if workspace_grouping {
            row.push(Cell::new(
                model
                    .workspace_label
                    .as_deref()
                    .or(model.workspace_key.as_deref())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        rust_i18n::t!("commands.models.unknown_workspace").into_owned()
                    }),
            ));
        }
        row.extend([
            Cell::new(truncate_model_display_name(&model.display_name)),
            Cell::new(get_client_display_names(&model.clients)),
            Cell::new(get_provider_display_name(&model.provider)),
            numeric_cell(format_tokens_with_commas(model.tokens.input)),
            numeric_cell(format_tokens_with_commas(model.tokens.displayed_output())),
            numeric_cell(format_cache_hit_rate(
                model.tokens.cache_read,
                model.tokens.input,
                model.tokens.cache_write,
            )),
            numeric_cell(format_tokens_with_commas(model.tokens.cache_read)),
            numeric_cell(format_tokens_with_commas(model.tokens.cache_write)),
            numeric_cell(format_tokens_with_commas(model.tokens.total())),
            numeric_cell(format_currency(model.cost)),
            numeric_cell(format_cost_per_million(model.cost, model.tokens.total())),
        ]);
        table.add_row(row);
    }

    let totals = model_totals(&data.models)?;
    debug_assert_eq!(totals.total(), data.total_tokens);
    let mut total_row = Vec::new();
    if workspace_grouping || *group_by == GroupBy::MachineModel {
        total_row.push(Cell::new(""));
    }
    total_row.extend([
        Cell::new(rust_i18n::t!("commands.models.header.total"))
            .fg(Color::Yellow)
            .add_attribute(Attribute::Bold),
        Cell::new(""),
        Cell::new(""),
        total_cell(format_tokens_with_commas(totals.input)),
        total_cell(format_tokens_with_commas(totals.displayed_output())),
        total_cell(format_cache_hit_rate(
            totals.cache_read,
            totals.input,
            totals.cache_write,
        )),
        total_cell(format_tokens_with_commas(totals.cache_read)),
        total_cell(format_tokens_with_commas(totals.cache_write)),
        total_cell(format_tokens_with_commas(totals.total())),
        total_cell(format_currency(data.total_cost)),
        total_cell(format_cost_per_million(data.total_cost, totals.total())),
    ]);
    table.add_row(total_row);

    let title = date_range.map_or_else(
        || rust_i18n::t!("commands.models.title").into_owned(),
        |range| rust_i18n::t!("commands.models.title_with_range", range = range).into_owned(),
    );
    println!("\n  \x1b[36m{title}\x1b[0m\n");
    println!("{}", dim_borders(&table.to_string()));
    println!(
        "\x1b[90m\n  {}\x1b[32m{}\x1b[90m\x1b[0m",
        rust_i18n::t!(
            "commands.models.footer_total_prefix",
            tokens = format_tokens_with_commas(data.total_tokens)
        ),
        format_currency(data.total_cost)
    );
    io::stdout().flush()?;
    Ok(())
}

fn emit_pricing_warning(
    status: tokenx_engine::pricing::PricingStatus,
    diagnostics: &[tokenx_engine::pricing::PricingDiagnostic],
    data: &ModelProjection,
) {
    use colored::Colorize;

    let summary = match status {
        tokenx_engine::pricing::PricingStatus::Available => None,
        tokenx_engine::pricing::PricingStatus::AvailableWithWarnings => Some(rust_i18n::t!(
            "commands.models.pricing_available_with_warnings"
        )),
        tokenx_engine::pricing::PricingStatus::CachedFallback => {
            Some(rust_i18n::t!("commands.models.pricing_cached_fallback"))
        }
        tokenx_engine::pricing::PricingStatus::Unavailable => {
            Some(rust_i18n::t!("commands.models.pricing_unavailable"))
        }
    };
    let example = crate::formatting::incomplete_price_example(&data.models);
    if let Some(text) = crate::formatting::price_coverage_warning(
        summary,
        data.cost_provenance.complete,
        example.as_deref(),
    ) {
        eprintln!("{}", format!("  {text}").yellow());
    }
    for diagnostic in diagnostics {
        eprintln!(
            "{}",
            format!(
                "  pricing {:?}: {}",
                diagnostic.kind(),
                diagnostic.message()
            )
            .bright_black()
        );
    }
}

fn numeric_cell(value: impl ToString) -> comfy_table::Cell {
    use comfy_table::{Cell, CellAlignment};
    Cell::new(value).set_alignment(CellAlignment::Right)
}

fn total_cell(value: impl ToString) -> comfy_table::Cell {
    use comfy_table::{Cell, CellAlignment, Color};
    Cell::new(value)
        .fg(Color::Yellow)
        .set_alignment(CellAlignment::Right)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_totals_return_a_typed_error_on_cross_model_overflow() {
        let model = |input| UsageModelEntry {
            machine: None,
            cost_provenance: Default::default(),
            model_id: "model".into(),
            display_name: "Model".into(),
            provider: "provider".into(),
            clients: vec![ClientId::Codex],
            workspace_key: None,
            workspace_label: None,
            tokens: UsageTokenBreakdown {
                input,
                ..UsageTokenBreakdown::default()
            },
            cost: 0.0,
            session_count: 0,
        };

        let error = model_totals(&[model(u64::MAX), model(1)]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Models projection token totals exceed u64::MAX"
        );
    }

    #[test]
    fn models_metadata_serializes_pricing_status_and_typed_diagnostics() {
        let metadata = ModelsMetadata {
            input_footprint: tokenx_engine::InputFootprint::default(),
            processing_time_ms: 7,
            pricing_status: tokenx_engine::pricing::PricingStatus::Unavailable,
            pricing_diagnostics: vec![tokenx_engine::pricing::PricingDiagnostic::unavailable(
                "catalog unavailable",
            )],
        };

        let value = serde_json::to_value(metadata).unwrap();
        assert_eq!(value["pricingStatus"], "unavailable");
        assert_eq!(value["pricingDiagnostics"][0]["kind"], "unavailable");
        assert_eq!(
            value["pricingDiagnostics"][0]["message"],
            "catalog unavailable"
        );
    }
}
