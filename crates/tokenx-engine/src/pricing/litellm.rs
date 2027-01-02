use super::{cache, http, lookup, CatalogFetchError};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

const CACHE_FILENAME: &str = "pricing-litellm.json";
const PRICING_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TimePeriodPrice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_days: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_start: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_end: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_cost_per_token: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_cost_per_token: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_token_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_token_cost: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ModelPricing {
    pub input_cost_per_token_above_100k_tokens: Option<f64>,
    pub output_cost_per_token_above_100k_tokens: Option<f64>,
    pub cache_read_input_token_cost_above_100k_tokens: Option<f64>,
    pub cache_creation_input_token_cost_above_100k_tokens: Option<f64>,
    pub cache_creation_input_token_cost_above_1hr_above_100k_tokens: Option<f64>,

    /// Source-declared provider for native LiteLLM rows without a route prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub litellm_provider: Option<String>,
    #[serde(flatten)]
    pub service_tiers: super::service_tier::ServiceTierPricing,
    pub input_cost_per_token: Option<f64>,
    pub input_cost_per_token_above_128k_tokens: Option<f64>,
    pub input_cost_per_token_above_200k_tokens: Option<f64>,
    pub input_cost_per_token_above_256k_tokens: Option<f64>,
    pub input_cost_per_token_above_272k_tokens: Option<f64>,
    pub output_cost_per_token: Option<f64>,
    pub output_cost_per_token_above_128k_tokens: Option<f64>,
    pub output_cost_per_token_above_200k_tokens: Option<f64>,
    pub output_cost_per_token_above_256k_tokens: Option<f64>,
    pub output_cost_per_token_above_272k_tokens: Option<f64>,
    pub cache_creation_input_token_cost: Option<f64>,
    pub cache_creation_input_token_cost_above_200k_tokens: Option<f64>,
    pub cache_creation_input_token_cost_above_1hr: Option<f64>,
    pub cache_creation_input_token_cost_above_1hr_above_200k_tokens: Option<f64>,
    pub cache_creation_input_token_cost_above_272k_tokens: Option<f64>,
    pub cache_read_input_token_cost: Option<f64>,
    pub cache_read_input_token_cost_above_200k_tokens: Option<f64>,
    pub cache_read_input_token_cost_above_272k_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_period_prices: Option<Vec<TimePeriodPrice>>,
}

pub type PricingDataset = HashMap<String, ModelPricing>;

#[derive(Deserialize)]
struct CatalogRow {
    #[serde(default)]
    alias_of: serde_json::Value,
    #[serde(flatten)]
    pricing: ModelPricing,
}

fn namespace(key: &str) -> Option<&str> {
    key.split_once('/').map(|(provider, _)| provider)
}

fn decode_catalog(body: &[u8]) -> serde_json::Result<PricingDataset> {
    let rows: HashMap<String, CatalogRow> = serde_json::from_slice(body)?;
    let mut prices = PricingDataset::with_capacity(rows.len());
    // Read only the original rows so aliases cannot chain in any iteration order.
    for (key, row) in &rows {
        let Some(target_key) = row.alias_of.as_str() else {
            continue;
        };
        if namespace(key) != namespace(target_key)
            || lookup::all_rates(&row.pricing).next().is_some()
        {
            continue;
        }
        let Some(target) = rows.get(target_key) else {
            continue;
        };
        let providers = row
            .pricing
            .litellm_provider
            .as_ref()
            .zip(target.pricing.litellm_provider.as_ref());
        if providers.is_some_and(|(alias, target)| alias != target)
            || !lookup::has_any_usable_pricing(&target.pricing)
        {
            continue;
        }
        let mut price = target.pricing.clone();
        if price.litellm_provider.is_none() {
            price
                .litellm_provider
                .clone_from(&row.pricing.litellm_provider);
        }
        prices.insert(key.clone(), price);
    }
    for (key, row) in rows {
        prices.entry(key).or_insert(row.pricing);
    }
    Ok(prices)
}

pub fn load_cached(cache_dir: &Path) -> Option<PricingDataset> {
    cache::load_cache(cache_dir, CACHE_FILENAME)
}

pub fn load_cached_any_age(cache_dir: &Path) -> Option<PricingDataset> {
    cache::load_cache_any_age(cache_dir, CACHE_FILENAME)
}

pub(super) const CATALOG: http::Catalog = http::Catalog {
    name: "LiteLLM",
    url: PRICING_URL,
    filename: CACHE_FILENAME,
    decode: decode_catalog,
};

pub async fn fetch(cache_dir: &Path) -> Result<PricingDataset, CatalogFetchError> {
    CATALOG.fetch(cache_dir).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn direct_alias_keeps_its_price_key_and_rates_across_cache_reuse() {
        let data = (CATALOG.decode)(
            br#"{
            "gemini/gemini-4-helium":{"alias_of":"gemini/gemini-helium"},
            "gemini/gemini-helium":{
                "input_cost_per_token":0.0000015,
                "output_cost_per_token":0.0000075,
                "cache_read_input_token_cost":0.000000075
            }
        }"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        cache::save_cache(dir.path(), CACHE_FILENAME, &data).unwrap();
        for prices in [data, load_cached(dir.path()).unwrap()] {
            let service = crate::pricing::PricingService::new(prices, HashMap::new());
            let model = "gemini-4-helium";
            let row = service
                .lookup_with_pricing_source_and_provider(model, Some("litellm"), Some("google"))
                .unwrap();
            assert_eq!(row.matched_key, "gemini/gemini-4-helium");
            let cost = service
                .calculate_cost(model, 1000, 100, 10000, 0, 0)
                .unwrap();
            assert!((cost - 0.003).abs() < 1e-12);
        }
    }

    #[test]
    fn aliases_never_replace_explicit_prices_or_cross_provider_boundaries() {
        let data = decode_catalog(
            br#"{
            "a/base":{"input_cost_per_token":1,"output_cost_per_token":2},
            "a/direct":{"alias_of":"a/base"},
            "a/free":{"alias_of":"a/base","input_cost_per_token":0},
            "a/tier":{"alias_of":"a/base","input_cost_per_token_priority":3},
            "a/chain":{"alias_of":"a/direct"},
            "a/cycle":{"alias_of":"a/cycle"},
            "a/missing":{"alias_of":"a/absent"},
            "a/malformed":{"alias_of":42},
            "b/cross":{"alias_of":"a/base"},
            "unscoped":{"alias_of":"a/base"},
            "native":{"litellm_provider":"openai","input_cost_per_token":1},
            "gpt-fixture":{"alias_of":"native"},
            "gpt-alias":{"litellm_provider":"openai","alias_of":"bare"},
            "bare":{"input_cost_per_token":0},
            "conflict":{"litellm_provider":"other","alias_of":"native"}
        }"#,
        )
        .unwrap();
        assert_eq!(data["a/direct"].input_cost_per_token, Some(1.0));
        assert_eq!(data["a/free"].input_cost_per_token, Some(0.0));
        assert_eq!(data["a/free"].output_cost_per_token, None);
        assert_eq!(data["gpt-alias"].input_cost_per_token, Some(0.0));
        for key in ["gpt-fixture", "gpt-alias"] {
            assert_eq!(data[key].litellm_provider.as_deref(), Some("openai"));
        }
        assert_eq!(
            data["a/tier"].service_tiers.input_cost_per_token_priority,
            Some(3.0)
        );
        for key in [
            "a/tier",
            "a/chain",
            "a/cycle",
            "a/missing",
            "a/malformed",
            "b/cross",
            "unscoped",
            "conflict",
        ] {
            assert_eq!(data[key].input_cost_per_token, None, "{key}");
        }
    }

    #[tokio::test]
    async fn incomplete_litellm_transfer_retries_before_decoding() {
        let url = http::truncated_then_complete(br#"{"model":{"input_cost_per_token":0.25}}"#);
        let cache = tempfile::tempdir().unwrap();
        let mut diagnostics = Vec::new();
        let result = CATALOG
            .download(
                reqwest::Client::builder().no_proxy(),
                cache.path(),
                &url,
                &mut Some(&mut diagnostics),
            )
            .await
            .unwrap();
        assert_eq!(result["model"].input_cost_per_token, Some(0.25));
        assert!(diagnostics[0].message().contains("response body error"));
    }

    #[tokio::test]
    async fn invalid_complete_body_is_not_retried() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = std::io::BufReader::new(&mut stream);
            loop {
                let mut header = String::new();
                assert_ne!(request.read_line(&mut header).unwrap(), 0);
                if header == "\r\n" {
                    break;
                }
            }
            drop(request);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n{")
                .unwrap();
        });
        let cache_dir = tempfile::TempDir::new().unwrap();
        let mut diagnostics = Vec::new();
        let result = CATALOG
            .download(
                reqwest::Client::builder().no_proxy(),
                cache_dir.path(),
                &url,
                &mut Some(&mut diagnostics),
            )
            .await;
        server.join().unwrap();

        assert!(result.is_err());
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0]
            .message()
            .contains("LiteLLM JSON parse failed"));
        assert!(!cache_dir.path().join(CACHE_FILENAME).exists());
    }

    fn retryable_status_server(status_line: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());

        thread::spawn(move || {
            for _ in 0..http::MAX_ATTEMPTS {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buffer = [0; 1024];
                let _ = stream.read(&mut buffer);
                let response =
                    format!("{status_line}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(response.as_bytes());
            }
        });

        url
    }

    #[tokio::test]
    async fn fetch_returns_error_after_retryable_http_statuses() {
        let url = retryable_status_server("HTTP/1.1 503 Service Unavailable");
        let mut diagnostics = None;
        let cache_dir = tempfile::TempDir::new().unwrap();

        let result = CATALOG
            .download(
                reqwest::Client::builder().no_proxy(),
                cache_dir.path(),
                &url,
                &mut diagnostics,
            )
            .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn fetch_with_diagnostics_collects_retryable_http_statuses() {
        let url = retryable_status_server("HTTP/1.1 429 Too Many Requests");
        let mut diagnostics = Vec::new();
        let mut sink = Some(&mut diagnostics);
        let cache_dir = tempfile::TempDir::new().unwrap();

        let result = CATALOG
            .download(
                reqwest::Client::builder().no_proxy(),
                cache_dir.path(),
                &url,
                &mut sink,
            )
            .await;

        assert!(result.is_err());
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message().contains("LiteLLM HTTP 429")),
            "diagnostics missing retryable status: {diagnostics:?}"
        );
    }

    #[tokio::test]
    async fn successful_fetch_survives_cache_write_failure() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buffer = [0; 1024];
            let _ = stream.read(&mut buffer);
            let body = br#"{"snapshot-model":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(body);
        });
        let temp = tempfile::TempDir::new().unwrap();
        let cache_dir = temp.path().join("not-a-directory");
        std::fs::write(&cache_dir, b"blocks cache directory creation").unwrap();
        let mut diagnostics = Vec::new();
        let mut sink = Some(&mut diagnostics);

        let result = CATALOG
            .download(
                reqwest::Client::builder().no_proxy(),
                &cache_dir,
                &url,
                &mut sink,
            )
            .await
            .unwrap();

        assert!(result.contains_key("snapshot-model"));
        assert!(diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message().contains("Failed to cache LiteLLM")));
    }

    #[test]
    fn test_deserialize_model_pricing_with_above_200k_fields() {
        let pricing: ModelPricing = serde_json::from_str(
            r#"{
                "input_cost_per_token": 0.0000015,
                "input_cost_per_token_above_200k_tokens": 0.000003,
                "output_cost_per_token": 0.0000075,
                "output_cost_per_token_above_200k_tokens": 0.000015,
                "cache_creation_input_token_cost": 0.000001875,
                "cache_creation_input_token_cost_above_200k_tokens": 0.00000375,
                "cache_read_input_token_cost": 0.00000015,
                "cache_read_input_token_cost_above_200k_tokens": 0.0000003
            }"#,
        )
        .unwrap();

        assert_eq!(pricing.input_cost_per_token, Some(0.0000015));
        assert_eq!(
            pricing.input_cost_per_token_above_200k_tokens,
            Some(0.000003)
        );
        assert_eq!(pricing.output_cost_per_token, Some(0.0000075));
        assert_eq!(
            pricing.output_cost_per_token_above_200k_tokens,
            Some(0.000015)
        );
        assert_eq!(pricing.cache_creation_input_token_cost, Some(0.000001875));
        assert_eq!(
            pricing.cache_creation_input_token_cost_above_200k_tokens,
            Some(0.00000375)
        );
        assert_eq!(pricing.cache_read_input_token_cost, Some(0.00000015));
        assert_eq!(
            pricing.cache_read_input_token_cost_above_200k_tokens,
            Some(0.0000003)
        );
    }

    #[test]
    fn test_deserialize_model_pricing_without_above_200k_fields() {
        let pricing: ModelPricing = serde_json::from_str(
            r#"{
                "input_cost_per_token": 0.00000125,
                "output_cost_per_token": 0.00001,
                "cache_creation_input_token_cost": 0.00000125,
                "cache_read_input_token_cost": 0.000000125
            }"#,
        )
        .unwrap();

        assert_eq!(pricing.input_cost_per_token, Some(0.00000125));
        assert_eq!(pricing.input_cost_per_token_above_200k_tokens, None);
        assert_eq!(pricing.output_cost_per_token, Some(0.00001));
        assert_eq!(pricing.output_cost_per_token_above_200k_tokens, None);
        assert_eq!(pricing.cache_creation_input_token_cost, Some(0.00000125));
        assert_eq!(
            pricing.cache_creation_input_token_cost_above_200k_tokens,
            None
        );
        assert_eq!(pricing.cache_read_input_token_cost, Some(0.000000125));
        assert_eq!(pricing.cache_read_input_token_cost_above_200k_tokens, None);
    }

    #[test]
    fn test_deserialize_model_pricing_with_above_272k_fields() {
        let pricing: ModelPricing = serde_json::from_str(
            r#"{
                "input_cost_per_token": 0.000005,
                "input_cost_per_token_above_272k_tokens": 0.000010,
                "output_cost_per_token": 0.000030,
                "output_cost_per_token_above_272k_tokens": 0.000045,
                "cache_read_input_token_cost": 0.0000005,
                "cache_read_input_token_cost_above_272k_tokens": 0.000001
            }"#,
        )
        .unwrap();

        assert_eq!(pricing.input_cost_per_token, Some(0.000005));
        assert_eq!(
            pricing.input_cost_per_token_above_272k_tokens,
            Some(0.000010)
        );
        assert_eq!(pricing.output_cost_per_token, Some(0.000030));
        assert_eq!(
            pricing.output_cost_per_token_above_272k_tokens,
            Some(0.000045)
        );
        assert_eq!(pricing.cache_read_input_token_cost, Some(0.0000005));
        assert_eq!(
            pricing.cache_read_input_token_cost_above_272k_tokens,
            Some(0.000001)
        );
    }
}
