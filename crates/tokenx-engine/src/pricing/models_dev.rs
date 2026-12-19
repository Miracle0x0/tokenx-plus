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
            let Some(pricing) = model.cost.and_then(cost_to_pricing) else {
                continue;
            };
            result.insert(format!("{provider_id}/{model_id}").to_lowercase(), pricing);
        }
    }

    result
}

fn cost_to_pricing(cost: ModelCost) -> Option<ModelPricing> {
    let input = per_token(cost.input?)?;
    let output = per_token(cost.output?)?;

    let tier = cost.tiers.iter().find(|tier| {
        tier.tier.get("type").and_then(serde_json::Value::as_str) == Some("context")
            && matches!(
                tier.tier.get("size").and_then(serde_json::Value::as_u64),
                Some(100_000 | 100_001)
            )
    });
    Some(ModelPricing {
        input_cost_per_token_above_100k_tokens: tier
            .and_then(|tier| tier.input)
            .and_then(per_token),
        output_cost_per_token_above_100k_tokens: tier
            .and_then(|tier| tier.output)
            .and_then(per_token),
        cache_read_input_token_cost_above_100k_tokens: tier
            .and_then(|tier| tier.cache_read)
            .and_then(per_token),
        cache_creation_input_token_cost_above_100k_tokens: tier
            .and_then(|tier| tier.cache_write)
            .and_then(per_token),
        input_cost_per_token: Some(input),
        output_cost_per_token: Some(output),
        cache_read_input_token_cost: cost.cache_read.and_then(per_token),
        cache_creation_input_token_cost: cost.cache_write.and_then(per_token),
        ..Default::default()
    })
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
