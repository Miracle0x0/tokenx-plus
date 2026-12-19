use super::{
    cache, emit_warning, litellm::PricingDataset, PricingDiagnosticSink, PricingDiagnostics,
};
use std::path::Path;

pub(super) const MAX_ATTEMPTS: u32 = 3;
const INITIAL_BACKOFF_MS: u64 = 200;

pub(super) fn build_client(
    builder: reqwest::ClientBuilder,
) -> Result<reqwest::Client, reqwest::Error> {
    builder
        .timeout(std::time::Duration::from_secs(30))
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
}

#[derive(Debug, thiserror::Error)]
pub enum CatalogFetchError {
    #[error(transparent)]
    Request(#[from] reqwest::Error),
    #[error("catalog HTTP status {0}")]
    Status(reqwest::StatusCode),
    #[error(transparent)]
    InvalidCatalog(#[from] serde_json::Error),
}

/// These feeds supply a complete dataset in one response. OpenRouter also
/// fetches author-specific rates before it can publish its dataset.
pub(super) struct Catalog {
    pub name: &'static str,
    pub url: &'static str,
    pub filename: &'static str,
    pub decode: fn(&[u8]) -> Result<PricingDataset, serde_json::Error>,
}

impl Catalog {
    pub async fn fetch(&self, dir: &Path) -> Result<PricingDataset, CatalogFetchError> {
        if let Some(data) = cache::load_cache(dir, self.filename) {
            return Ok(data);
        }
        self.download(reqwest::Client::builder(), dir, self.url, &mut None)
            .await
    }
    pub async fn refresh(
        &self,
        dir: &Path,
        diagnostics: &mut PricingDiagnostics,
    ) -> Result<PricingDataset, String> {
        self.download(
            reqwest::Client::builder(),
            dir,
            self.url,
            &mut Some(diagnostics),
        )
        .await
        .map_err(|e| e.to_string())
    }
    pub async fn download(
        &self,
        builder: reqwest::ClientBuilder,
        dir: &Path,
        url: &str,
        diagnostics: &mut PricingDiagnosticSink<'_>,
    ) -> Result<PricingDataset, CatalogFetchError> {
        let client = build_client(builder)?;
        let data = fetch_catalog(&client, url, self.name, diagnostics, self.decode).await?;
        if let Err(error) = cache::save_cache(dir, self.filename, &data) {
            let path = cache::get_cache_path(dir, self.filename);
            emit_warning(
                diagnostics,
                format!(
                    "[tokenx] Warning: Failed to cache {} pricing at {}: {error}",
                    self.name,
                    path.display()
                ),
            );
        }
        Ok(data)
    }
}

/// Retry incomplete transfers inside the same attempt budget as connection
/// errors. A complete body that fails schema validation is a terminal error.
pub(super) async fn fetch_catalog<T>(
    client: &reqwest::Client,
    url: &str,
    source: &str,
    diagnostics: &mut PricingDiagnosticSink<'_>,
    decode: impl Fn(&[u8]) -> Result<T, serde_json::Error>,
) -> Result<T, CatalogFetchError> {
    for attempt in 0..MAX_ATTEMPTS {
        let Some(response) = request_attempt(client, url, source, attempt, diagnostics).await?
        else {
            continue;
        };
        match response.bytes().await {
            Ok(bytes) => {
                return decode(&bytes).map_err(|error| {
                    emit_warning(
                        diagnostics,
                        format!("[tokenx] {source} JSON parse failed: {error}"),
                    );
                    CatalogFetchError::InvalidCatalog(error)
                })
            }
            Err(error) => {
                let number = attempt + 1;
                emit_warning(diagnostics, format!(
                    "[tokenx] {source} response body error (attempt {number}/{MAX_ATTEMPTS}): {error}"
                ));
                if attempt + 1 == MAX_ATTEMPTS {
                    return Err(error.into());
                }
                retry_delay(attempt).await;
            }
        }
    }
    unreachable!("the final attempt returns a catalog or an error")
}

/// `None` advances the caller's attempt loop after a diagnosed, delayed retry.
async fn request_attempt(
    client: &reqwest::Client,
    url: &str,
    source: &str,
    attempt: u32,
    diagnostics: &mut PricingDiagnosticSink<'_>,
) -> Result<Option<reqwest::Response>, CatalogFetchError> {
    match client.get(url).send().await {
        Ok(response) => {
            let status = response.status();
            if status.is_success() {
                return Ok(Some(response));
            }

            let retryable =
                status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS;
            if retryable {
                emit_warning(
                    diagnostics,
                    format!(
                        "[tokenx] {source} HTTP {status} (attempt {}/{MAX_ATTEMPTS})",
                        attempt + 1,
                    ),
                );
            } else {
                emit_warning(diagnostics, format!("[tokenx] {source} HTTP {status}"));
            }
            if !retryable || attempt == MAX_ATTEMPTS - 1 {
                return Err(CatalogFetchError::Status(status));
            }
        }
        Err(error) => {
            emit_warning(
                diagnostics,
                format!(
                    "[tokenx] {source} network error (attempt {}/{MAX_ATTEMPTS}): {error}",
                    attempt + 1,
                ),
            );
            if attempt == MAX_ATTEMPTS - 1 {
                return Err(error.into());
            }
        }
    }
    retry_delay(attempt).await;
    Ok(None)
}

async fn retry_delay(attempt: u32) {
    tokio::time::sleep(std::time::Duration::from_millis(
        INITIAL_BACKOFF_MS * (1 << attempt),
    ))
    .await;
}

#[cfg(test)]
pub(super) fn truncated_then_complete(body: &'static [u8]) -> String {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());

    thread::spawn(move || {
        for attempt in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0; 1024];
            let _ = stream.read(&mut buffer);
            let declared_len = if attempt == 0 {
                body.len() + 16
            } else {
                body.len()
            };
            let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {declared_len}\r\nConnection: close\r\n\r\n"
                );
            stream.write_all(response.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        }
    });
    url
}
