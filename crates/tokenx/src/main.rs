mod acquisition;
mod claude_diagnostics;
mod cli;
mod commands;
mod date_display;
mod failure;
mod formatting;
mod generation_cache;
mod i18n;
mod product_paths;
mod report;
mod settings;
mod subscription;
mod terminal_text;
mod theme;
mod tui;

rust_i18n::i18n!("locales", fallback = "en");

use cli::{Cli, ExecutionPlan, PricingSource, PricingSubcommand, TerminalState};
use commands::cache::{run_input_record_cache_prune, run_warm_generation_cache};
use commands::models::run_models;
use commands::pricing::{run_pricing_list_overrides, run_pricing_lookup};
use commands::render::LightSpinner;
use failure::{CliFailure, FailureClass};

const TOKIO_WORKER_THREADS: usize = 2;

fn main() {
    match run() {
        Ok(ExecutionOutcome::Completed) => {}
        Ok(ExecutionOutcome::Interrupted) => std::process::exit(130),
        Err(error) => {
            let prefix = match error.class() {
                FailureClass::InvalidInvocation => rust_i18n::t!("main.error.prefix_invalid"),
                FailureClass::Operational => rust_i18n::t!("main.error.prefix_operational"),
            };
            eprintln!("{prefix}: {error}");
            std::process::exit(error.exit_code());
        }
    }
}

fn build_process_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(TOKIO_WORKER_THREADS)
        .enable_all()
        .build()
}

// Headless scans release their arenas on exit. The long-lived TUI instead
// keeps one arena so successive refreshes do not retain per-worker heaps.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn configure_allocator(plan: &ExecutionPlan<cli::PendingPricing>) -> std::io::Result<()> {
    if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
        let arenas = match plan {
            ExecutionPlan::Models(_) | ExecutionPlan::CacheWarm(_) => 4,
            _ => 1,
        };
        let configured = unsafe { libc::mallopt(libc::M_ARENA_MAX, arenas) };
        if configured == 0 {
            return Err(std::io::Error::other(
                "glibc rejected the process allocator arena limit",
            ));
        }
    }
    Ok(())
}

fn run() -> std::result::Result<ExecutionOutcome, CliFailure> {
    // Clap owns validation and error reporting, but raw scanning lets us set
    // the locale before Clap renders help or a parse error.
    let cli_language = i18n::scan_cli_language(std::env::args_os());
    let settings_language = load_settings_language()?;
    i18n::init(cli_language, settings_language);

    let cli = Cli::parse_from_env();
    let plan = ExecutionPlan::resolve(cli, TerminalState::detect())?;
    let init_error = |error: std::io::Error| {
        anyhow::anyhow!(
            "{}",
            rust_i18n::t!("main.error.runtime_init", error = error)
        )
    };
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    configure_allocator(&plan).map_err(init_error)?;
    let runtime = build_process_runtime().map_err(init_error)?;
    let plan = bind_pricing(plan, &runtime);
    execute(plan, &runtime)
}

fn load_settings_language() -> std::result::Result<Option<i18n::Language>, CliFailure> {
    let paths = match product_paths::ProductPaths::resolve() {
        Ok(paths) => paths,
        Err(_) => return Ok(None),
    };
    settings::Settings::load_language(&paths).map_err(CliFailure::from)
}

fn bind_pricing(
    plan: ExecutionPlan<cli::PendingPricing>,
    runtime: &tokio::runtime::Runtime,
) -> ExecutionPlan<cli::RuntimePricing> {
    let spinner = match &plan {
        ExecutionPlan::Models(plan)
            if !plan.startup.offline && !effective_no_spinner(plan.json, plan.no_spinner) =>
        {
            Some(LightSpinner::start(rust_i18n::t!(
                "main.pricing.refreshing"
            )))
        }
        _ => None,
    };
    let plan = runtime.block_on(plan.bind_pricing());
    if let Some(spinner) = spinner {
        spinner.stop();
    }
    plan
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExecutionOutcome {
    Completed,
    Interrupted,
}

impl From<tui::TuiExit> for ExecutionOutcome {
    fn from(exit: tui::TuiExit) -> Self {
        match exit {
            tui::TuiExit::Quit => Self::Completed,
            tui::TuiExit::Interrupted => Self::Interrupted,
        }
    }
}

fn execute(
    plan: ExecutionPlan<cli::RuntimePricing>,
    runtime: &tokio::runtime::Runtime,
) -> std::result::Result<ExecutionOutcome, CliFailure> {
    match plan {
        ExecutionPlan::Tui(plan) => {
            return tui::run(runtime.handle().clone(), plan)
                .map(ExecutionOutcome::from)
                .map_err(CliFailure::from);
        }
        ExecutionPlan::Models(plan) => {
            let no_spinner = effective_no_spinner(plan.json, plan.no_spinner);
            run_models(plan, no_spinner)
        }
        ExecutionPlan::Pricing {
            paths,
            subcommand,
            offline,
        } => match subcommand {
            PricingSubcommand::Refresh { no_spinner } => {
                runtime.block_on(commands::pricing::run_pricing_refresh(&paths, no_spinner))
            }
            PricingSubcommand::Lookup {
                model_id,
                json,
                pricing_source,
                billing_provider,
                no_spinner,
            } => runtime.block_on(run_pricing_lookup(
                &paths,
                &model_id,
                json,
                pricing_source.map(PricingSource::as_str),
                billing_provider.as_deref(),
                effective_no_spinner(json, no_spinner),
                offline,
            )),
            PricingSubcommand::Overrides { json } => run_pricing_list_overrides(&paths, json),
        },
        ExecutionPlan::InitModelMappings { paths, no_spinner } => {
            commands::config::init_model_mappings(&paths, no_spinner)
        }
        ExecutionPlan::CachePrune(paths) => run_input_record_cache_prune(&paths),
        ExecutionPlan::CacheWarm(startup) => run_warm_generation_cache(startup),
    }?;

    Ok(ExecutionOutcome::Completed)
}

const fn effective_no_spinner(json: bool, explicit_no_spinner: bool) -> bool {
    json || explicit_no_spinner
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod main_tests;
