use std::path::Path;

pub fn prime_pricing_cache(home: &Path) {
    prime_override_pricing_cache(&home.join(".tokenx"));
}

pub fn prime_override_pricing_cache(config: &Path) {
    let cache = config.join("cache");
    for source in ["litellm", "openrouter", "models-dev"] {
        tokenx_engine::pricing::cache::save_cache(
            &cache,
            &format!("pricing-{source}.json"),
            &serde_json::json!({}),
        )
        .unwrap();
    }
}
