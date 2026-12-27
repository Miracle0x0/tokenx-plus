use super::litellm::ModelPricing;
use super::{cache, http, CatalogFetchError};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

const CACHE_FILENAME: &str = "pricing-models-dev.json";
const MODELS_DEV_URL: &str = "https://models.dev/api.json";
const PER_MILLION: f64 = 1_000_000.0;

#[derive(Deserialize)]
struct Provider {
    #[serde(default)]
    models: HashMap<String, Model>,
}

#[derive(Deserialize)]
struct Model {
    id: Option<String>,
    cost: Option<ModelCost>,
}

#[derive(Deserialize)]
struct ModelCost {
    input: Option<f64>,
    output: Option<f64>,
    cache_read: Option<f64>,
    cache_write: Option<f64>,
    #[serde(default)]
    tiers: Vec<ModelCostTier>,
}

#[derive(Deserialize)]
struct ModelCostTier {
    tier: serde_json::Value,
    input: Option<f64>,
    output: Option<f64>,
    cache_read: Option<f64>,
    cache_write: Option<f64>,
}

impl ModelCostTier {
    fn context_size(&self) -> Option<u64> {
        if self.tier.get("type")?.as_str()? != "context" {
            return None;
        }
        self.tier.get("size")?.as_u64()
    }
}

pub type PricingDataset = HashMap<String, ModelPricing>;

pub fn load_cached(cache_dir: &Path) -> Option<PricingDataset> {
    cache::load_cache(cache_dir, CACHE_FILENAME)
}

pub fn load_cached_any_age(cache_dir: &Path) -> Option<PricingDataset> {
    cache::load_cache_any_age(cache_dir, CACHE_FILENAME)
}

pub(crate) fn parse_dataset(content: &str) -> Result<PricingDataset, serde_json::Error> {
    let providers: HashMap<String, Provider> = serde_json::from_str(content)?;
    Ok(map_providers(providers))
}

pub(super) const CATALOG: http::Catalog = http::Catalog {
    name: "models.dev",
    url: MODELS_DEV_URL,
    filename: CACHE_FILENAME,
    decode: |body| parse_dataset(&String::from_utf8_lossy(body)),
};

pub async fn fetch(cache_dir: &Path) -> Result<PricingDataset, CatalogFetchError> {
    CATALOG.fetch(cache_dir).await
}

fn map_providers(providers: HashMap<String, Provider>) -> PricingDataset {
    let mut result = HashMap::new();

    for (provider_id, provider) in providers {
        for (model_key, model) in provider.models {
            let model_id = model.id.as_deref().unwrap_or(&model_key);
            let key = format!("{provider_id}/{model_id}").to_lowercase();
            if let Some(pricing) = model.cost.and_then(|cost| cost_to_pricing(&key, cost)) {
                result.insert(key, pricing);
            }
        }
    }

    result
}

pub(super) fn requires_272k_tier(key: &str) -> bool {
    // Only these provider-qualified keys have verified whole-request semantics.
    matches!(
        key,
        "kunavo/gpt-5-5"
            | "kunavo/gpt-5-6-sol"
            | "kunavo/gpt-5-6-terra"
            | "kunavo/gpt-6-astra"
            | "kunavo/gpt-6-sol"
            | "kunavo/gpt-6-luna"
            | "kunavo/gpt-6-1-sol"
            | "kunavo/gpt-6-1-terra"
            | "kunavo/gpt-6-2-astra"
            | "kunavo/gpt-6-2-sol"
    )
}

fn cost_to_pricing(key: &str, cost: ModelCost) -> Option<ModelPricing> {
    let mut pricing = ModelPricing {
        input_cost_per_token: Some(per_token(cost.input?)?),
        output_cost_per_token: Some(per_token(cost.output?)?),
        cache_read_input_token_cost: cost.cache_read.and_then(per_token),
        cache_creation_input_token_cost: cost.cache_write.and_then(per_token),
        ..Default::default()
    };
    if let Some(tier) = cost
        .tiers
        .iter()
        .find(|t| matches!(t.context_size(), Some(100_000 | 100_001)))
    {
        pricing.input_cost_per_token_above_100k_tokens = tier.input.and_then(per_token);
        pricing.output_cost_per_token_above_100k_tokens = tier.output.and_then(per_token);
        pricing.cache_read_input_token_cost_above_100k_tokens = tier.cache_read.and_then(per_token);
        pricing.cache_creation_input_token_cost_above_100k_tokens =
            tier.cache_write.and_then(per_token);
    }
    if requires_272k_tier(key) {
        let mut tiers = cost
            .tiers
            .iter()
            .filter(|tier| tier.context_size() == Some(272_000));
        // Ambiguous cards cannot establish any long rate. Keep the short
        // rates and let request pricing report the missing long rates.
        if let (Some(tier), None) = (tiers.next(), tiers.next()) {
            pricing.input_cost_per_token_above_272k_tokens = tier.input.and_then(per_token);
            pricing.output_cost_per_token_above_272k_tokens = tier.output.and_then(per_token);
            pricing.cache_read_input_token_cost_above_272k_tokens =
                tier.cache_read.and_then(per_token);
            pricing.cache_creation_input_token_cost_above_272k_tokens =
                tier.cache_write.and_then(per_token);
        }
    }
    Some(pricing)
}

fn per_token(value: f64) -> Option<f64> {
    value
        .is_finite()
        .then_some(value)
        .filter(|v| *v >= 0.0)
        .map(|v| v / PER_MILLION)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[tokio::test]
    async fn body_and_status_failures_share_the_same_attempt_budget() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for response in [
                "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{",
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{",
            ] {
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
                stream.write_all(response.as_bytes()).unwrap();
            }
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

        assert!(matches!(result, Err(CatalogFetchError::Request(_))));
        assert_eq!(diagnostics.len(), 3);
        assert!(diagnostics[0]
            .message()
            .contains("response body error (attempt 1/3)"));
        assert!(diagnostics[1].message().contains("models.dev HTTP 503"));
        assert!(diagnostics[2]
            .message()
            .contains("response body error (attempt 3/3)"));
        assert!(!cache_dir.path().join(CACHE_FILENAME).exists());
    }

    #[test]
    fn kunavo_prices_the_entire_request_above_272k_from_the_selected_row() {
        use crate::pricing::{PricingComputationError, PricingService, UsagePricingContext};
        use crate::TokenBreakdown;
        use serde_json::json;

        let cost = json!({"input":0.8,"output":4,"cache_read":0.04,"cache_write":1,
            "tiers":[{"tier":{"type":"context","size":272000},
                "input":1.6,"output":6,"cache_read":0.08,"cache_write":2.5}]});
        let mut duplicate = cost.clone();
        duplicate["tiers"] = json!([cost["tiers"][0], cost["tiers"][0]]);
        let mut partial = cost.clone();
        partial["tiers"][0]["cache_read"] = json!(null);
        let data = parse_dataset(
            &json!({
                "kunavo":{"models":{
                    "alias":{"id":"gpt-6-2-sol","cost":cost},
                    "gpt-6-sol":{"cost":partial},
                    "gpt-6-luna":{"cost":duplicate},
                    "gpt-5-5":{"cost":{"input":0.8,"output":4}},
                    "gpt-other":{"cost":cost}
                }},
                "other":{"models":{"gpt-6-2-sol":{"cost":cost}}}
            })
            .to_string(),
        )
        .unwrap();
        for key in ["kunavo/gpt-other", "other/gpt-6-2-sol"] {
            assert_eq!(data[key].input_cost_per_token_above_272k_tokens, None);
        }
        let cache_dir = tempfile::tempdir().unwrap();
        cache::save_cache(cache_dir.path(), CACHE_FILENAME, &data).unwrap();
        let service = PricingService::new_with_custom_and_models_dev(
            Default::default(),
            HashMap::new(),
            HashMap::new(),
            load_cached(cache_dir.path()).unwrap(),
        );
        let usage = |input| TokenBreakdown {
            input,
            output: 1_000,
            cache_read: 1,
            cache_write: 1,
            ..Default::default()
        };
        for (input, expected) in [(271_998, 0.22159944), (271_999, 0.44120098)] {
            let cost = service
                .calculate_cost_with_provider("gpt-6-2-sol", Some("kunavo"), &usage(input))
                .unwrap();
            assert!((cost - expected).abs() < 1e-12, "{cost}");
        }
        for model in ["gpt-6-luna", "gpt-5-5"] {
            let cost = |input| {
                service.calculate_cost_with_provider(
                    model,
                    Some("kunavo"),
                    &TokenBreakdown {
                        input,
                        ..Default::default()
                    },
                )
            };
            assert!((cost(272_000).unwrap() - 0.2176).abs() < 1e-12);
            assert!(matches!(
                cost(272_001),
                Err(PricingComputationError::MissingServiceTierRate {
                    component: "input",
                    ..
                })
            ));
        }
        assert!(matches!(
            service.calculate_cost_with_provider("gpt-6-sol", Some("kunavo"), &usage(271_999)),
            Err(PricingComputationError::MissingServiceTierRate {
                component: "cache-read",
                ..
            })
        ));
        assert!(matches!(
            service.calculate_canonical_cost_with_provider_and_time(
                "gpt-6-2-sol",
                Some("kunavo"),
                &usage(271_999),
                UsagePricingContext {
                    is_aggregate: true,
                    ..Default::default()
                }
            ),
            Err(PricingComputationError::AmbiguousRequestTier { threshold: 272_000 })
        ));
    }

    #[test]
    fn context_tiers_preserve_published_rates_without_inventing_duration_prices() {
        for boundary in [100_000, 100_001] {
            let data = parse_dataset(
                &serde_json::json!({"anthropic":{"models":{
                    "claude-haiku-5-5":{"cost":{"input":0.1,"output":0.5,"tiers":[{
                        "tier":{"type":"context","size":boundary},
                        "input":0.5,"output":2.5,"cache_read":0.05,"cache_write":0.625
                    }]}}
                }}})
                .to_string(),
            )
            .unwrap();
            let row = &data["anthropic/claude-haiku-5-5"];
            assert_eq!(
                row.input_cost_per_token_above_100k_tokens,
                Some(0.5 / 1_000_000.0)
            );
            assert_eq!(
                row.cache_creation_input_token_cost_above_100k_tokens,
                Some(0.625 / 1_000_000.0)
            );
            assert_eq!(
                row.cache_creation_input_token_cost_above_1hr_above_100k_tokens,
                None
            );
        }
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
        let url = retryable_status_server("HTTP/1.1 503 Service Unavailable");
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
                .any(|diagnostic| diagnostic.message().contains("models.dev HTTP 503")),
            "diagnostics missing retryable status: {diagnostics:?}"
        );
    }

    #[tokio::test]
    async fn refresh_propagates_invalid_catalog_json() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buffer = [0; 1024];
            let _ = stream.read(&mut buffer);
            let body = b"{not-json";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(body);
        });
        let cache_dir = tempfile::TempDir::new().unwrap();
        let mut diagnostics = Vec::new();
        let mut sink = Some(&mut diagnostics);

        let result = CATALOG
            .download(
                reqwest::Client::builder().no_proxy(),
                cache_dir.path(),
                &url,
                &mut sink,
            )
            .await;

        assert!(result.is_err());
        assert!(diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message().contains("JSON parse failed")));
    }

    #[tokio::test]
    async fn truncated_response_body_is_retried_and_successful_retry_is_cached() {
        let body = br#"{"provider":{"models":{"model":{"cost":{"input":1.0,"output":2.0}}}}}"#;
        let url = http::truncated_then_complete(body);
        let cache_dir = tempfile::TempDir::new().unwrap();
        let mut diagnostics = Vec::new();
        let mut sink = Some(&mut diagnostics);

        let data = CATALOG
            .download(
                reqwest::Client::builder().no_proxy(),
                cache_dir.path(),
                &url,
                &mut sink,
            )
            .await
            .unwrap_or_else(|error| panic!("models.dev retry failed: {error}"));

        assert!(data.contains_key("provider/model"));
        assert!(load_cached(cache_dir.path())
            .unwrap()
            .contains_key("provider/model"));
        assert!(diagnostics.iter().any(|diagnostic| diagnostic
            .message()
            .contains("response body error (attempt 1/3)")));
    }
}
