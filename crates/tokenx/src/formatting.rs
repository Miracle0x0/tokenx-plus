use std::borrow::Cow;

use tokenx_engine::{normalize_provider_for_grouping, ClientId};

use crate::terminal_text::truncate_with_suffix;

/// Show one canonical ID without echoing paths, URLs or terminal controls.
pub(crate) fn incomplete_price_example(
    models: &[tokenx_engine::projection::UsageModelEntry],
) -> Option<String> {
    models
        .iter()
        .filter(|row| !row.cost_provenance.complete)
        .map(|row| row.model_id.as_ref())
        .find(|id| {
            !id.is_empty()
                && !id.starts_with('.')
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b))
        })
        .map(truncate_model_display_name)
}

pub(crate) fn price_coverage_warning(
    summary: Option<Cow<'static, str>>,
    complete: bool,
    example: Option<&str>,
) -> Option<Cow<'static, str>> {
    if complete {
        return summary;
    }
    match (summary, example) {
        (Some(text), Some(model)) => Some(format!("{text} · {model}").into()),
        (Some(text), None) => Some(text),
        (None, Some(model)) => Some(rust_i18n::t!(
            "shared.pricing.incomplete_model",
            model = model
        )),
        (None, None) => Some(rust_i18n::t!("shared.pricing.incomplete")),
    }
}

pub(crate) fn format_tokens_compact(tokens: u64) -> String {
    if tokens >= 1_000_000_000 {
        format!("{:.1}B", tokens as f64 / 1_000_000_000.0)
    } else if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{}K", tokens / 1_000)
    } else {
        format_tokens_with_commas(tokens)
    }
}

pub(crate) fn format_tokens(tokens: u64) -> String {
    format_tokens_compact(tokens)
}

pub(crate) fn format_tokens_with_commas(n: u64) -> String {
    let s = n.to_string();
    let mut result = String::new();
    for (i, c) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            result.insert(0, ',');
        }
        result.insert(0, c);
    }
    result
}

pub(crate) fn format_cost(cost: f64) -> String {
    if !cost.is_finite() || cost < 0.0 {
        return "$0.00".to_string();
    }
    if cost >= 1000.0 {
        format!("${:.1}K", cost / 1000.0)
    } else {
        format!("${:.2}", cost)
    }
}

pub(crate) fn format_cost_per_million(cost: f64, total_tokens: u64) -> String {
    if total_tokens == 0 || !cost.is_finite() || cost < 0.0 {
        return "\u{2014}".to_string();
    }

    let per_million = cost / (total_tokens as f64) * 1_000_000.0;
    if cost > 0.0 && per_million < 0.01 {
        "<$0.01".to_string()
    } else {
        format!("${:.2}", per_million)
    }
}

/// Cache reuse multiplier: cached reads per full-price input token.
///
/// `cache_read / (input + cache_write)` measures how many low-cost reads were
/// obtained for each token paid at full price.
pub(crate) fn format_cache_hit_rate(cache_read: u64, input: u64, cache_write: u64) -> String {
    let paid = input
        .checked_add(cache_write)
        .expect("cache reuse denominator exceeds u64::MAX");
    if paid == 0 {
        return if cache_read > 0 {
            "∞".to_string()
        } else {
            "—".to_string()
        };
    }
    let ratio = cache_read as f64 / paid as f64;
    format!("{:.1}x", ratio)
}

pub(crate) const MODEL_DISPLAY_MAX_WIDTH: usize = 29;

pub(crate) fn truncate_display_width(s: &str, max_width: usize) -> String {
    truncate_with_suffix(s, max_width, "...")
}

pub(crate) fn truncate_model_display_name(model: &str) -> String {
    truncate_display_width(model, MODEL_DISPLAY_MAX_WIDTH)
}

pub(crate) fn truncate_model_display_name_to(model: &str, max_width: usize) -> String {
    truncate_display_width(model, max_width)
}

pub(crate) fn get_client_display_name(client: ClientId) -> String {
    client.display_name().to_string()
}

pub(crate) fn get_client_display_names(clients: &[ClientId]) -> String {
    clients
        .iter()
        .map(|client| get_client_display_name(*client))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn workspace_label_or_unknown<'a>(workspace: Option<&'a str>) -> Cow<'a, str> {
    workspace
        .map(Cow::Borrowed)
        .unwrap_or_else(|| Cow::Owned(rust_i18n::t!("tui.model.unknown_workspace").into_owned()))
}

pub(crate) fn get_provider_display_name(provider: &str) -> String {
    display_comma_list(provider, get_single_provider_display_name)
}

fn get_single_provider_display_name(provider: &str) -> String {
    if is_aws_provider_for_display(provider) {
        return "AWS".to_string();
    }
    match normalize_provider_for_grouping(provider).as_str() {
        "anthropic" => "Anthropic".to_string(),
        "openai" => "OpenAI".to_string(),
        "google" => "Google".to_string(),
        "deepseek" => "DeepSeek".to_string(),
        "zai" => "Z.AI".to_string(),
        "xiaomi" => "XiaoMi".to_string(),
        "minimax" => "MiniMax".to_string(),
        "kimi" => "Kimi".to_string(),
        "qwen" => "Qwen".to_string(),
        "meituan" => "Meituan".to_string(),
        "stepfun" => "Stepfun".to_string(),
        "doubao" => "Doubao".to_string(),
        "baidu" => "Baidu".to_string(),
        "baichuan" => "Baichuan".to_string(),
        "01-ai" => "01.AI".to_string(),
        "alibaba" => "Alibaba".to_string(),
        "tencent" => "Tencent".to_string(),
        "xai" => "xAI".to_string(),
        "meta" => "Meta".to_string(),
        "mistral" => "Mistral".to_string(),
        "cohere" => "Cohere".to_string(),
        "ai21" => "AI21".to_string(),
        "perplexity" => "Perplexity".to_string(),
        "microsoft" => "Microsoft".to_string(),
        "cline" => "Cline".to_string(),
        "opencode" => "OpenCode".to_string(),
        "openrouter" => "OpenRouter".to_string(),
        "owl" => "Owl".to_string(),
        "commandcode" => "Command".to_string(),
        "unisound" => "UniSound".to_string(),
        _ => provider.to_string(),
    }
}

fn is_aws_provider_for_display(provider: &str) -> bool {
    provider
        .to_lowercase()
        .split('/')
        .any(is_aws_provider_segment_for_display)
}

fn is_aws_provider_segment_for_display(segment: &str) -> bool {
    matches!(segment, "amazon" | "aws" | "bedrock")
        || segment.starts_with("amazon-")
        || segment.starts_with("amazon_")
        || segment.starts_with("aws-")
        || segment.starts_with("aws_")
        || segment.starts_with("bedrock-")
        || segment.starts_with("bedrock_")
        || segment.ends_with("-bedrock")
        || segment.ends_with("_bedrock")
}

fn display_comma_list<F>(value: &str, format_segment: F) -> String
where
    F: Fn(&str) -> String,
{
    if !value.contains(',') {
        return format_segment(value);
    }

    let mut labels = Vec::new();
    for segment in value.split(',') {
        let label = format_segment(segment.trim());
        if !labels.iter().any(|existing| existing == &label) {
            labels.push(label);
        }
    }

    labels.join(", ")
}

#[cfg(test)]
mod cost_per_million_tests {
    use super::format_cost_per_million;

    #[test]
    fn distinguishes_free_sub_cent_and_unavailable_rates() {
        for (cost, tokens, expected) in [
            (0.0, 1_000_000, "$0.00"),
            (0.00013, 1_000_000, "<$0.01"),
            (0.0099, 1_000_000, "<$0.01"),
            (0.01, 1_000_000, "$0.01"),
            (0.000004, 1_000, "<$0.01"),
            (15.5, 1_000_000, "$15.50"),
            (1.0, 0, "—"),
            (-1.0, 1_000, "—"),
            (f64::NAN, 1_000, "—"),
        ] {
            assert_eq!(format_cost_per_million(cost, tokens), expected);
        }
    }
}
