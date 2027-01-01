//! Provider registry loaded from config and shared by the HTTP parsers.

#[cfg(not(test))]
use std::sync::atomic::{AtomicBool, Ordering};

use once_cell::sync::Lazy;

use honeybeepf_llm_core::providers::{ConfigurableProvider, ProviderRegistry, path_matches};

/// Shape detection: when on, an LLM call to a host no entry lists is still admitted and
/// recorded by request path plus response usage shape. Off by default; set once at probe start.
#[cfg(not(test))]
static DETECT_BY_SHAPE: AtomicBool = AtomicBool::new(false);

// Per thread in tests: a test that turns it on must not change what tests running beside it detect.
#[cfg(test)]
thread_local! {
    static DETECT_BY_SHAPE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn set_detect_by_shape(on: bool) {
    #[cfg(not(test))]
    DETECT_BY_SHAPE.store(on, Ordering::Relaxed);
    #[cfg(test)]
    DETECT_BY_SHAPE.set(on);
}

pub(super) fn detect_by_shape() -> bool {
    #[cfg(not(test))]
    return DETECT_BY_SHAPE.load(Ordering::Relaxed);
    #[cfg(test)]
    DETECT_BY_SHAPE.get()
}

/// Cached providers - built once at initialization
static CACHED_PROVIDERS: Lazy<Vec<ConfigurableProvider>> = Lazy::new(|| {
    PROVIDER_REGISTRY
        .providers
        .iter()
        .cloned()
        .map(ConfigurableProvider::new)
        .collect()
});

/// Providers from LLM_PROVIDERS_CONFIG_FILE or LLM_PROVIDERS_CONFIG, loaded once.
pub(super) static CONFIGURED: Lazy<Option<ProviderRegistry>> = Lazy::new(load_configured);

/// Global provider registry - for host/path matching only
pub(super) static PROVIDER_REGISTRY: Lazy<ProviderRegistry> =
    Lazy::new(|| merged(CONFIGURED.clone()));

/// Distinct provider hosts: the HTTP/2 pre-check scans the whole buffer once per entry.
pub(super) static KNOWN_HOSTS: Lazy<Vec<&'static str>> = Lazy::new(|| {
    let mut hosts: Vec<&'static str> = Vec::new();
    for pattern in PROVIDER_REGISTRY.providers.iter().flat_map(|p| &p.hosts) {
        // A `*` pattern is pre-checked by its first literal part (`aiplatform.`, not `.rep.googleapis.com`).
        let host = pattern
            .split('*')
            .find(|s| !s.is_empty())
            .unwrap_or(pattern.as_str());
        if !host.is_empty() && !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    hosts
});

fn load_configured() -> Option<ProviderRegistry> {
    let file = std::env::var("LLM_PROVIDERS_CONFIG_FILE").ok();
    let inline = std::env::var("LLM_PROVIDERS_CONFIG").ok();
    configured_from(file.as_deref(), inline.as_deref())
}

/// The configured providers, from the file if it loads, else from the inline JSON.
pub(super) fn configured_from(
    file: Option<&str>,
    inline: Option<&str>,
) -> Option<ProviderRegistry> {
    // 1. Try loading from config file (supports YAML, JSON, TOML via config crate)
    if let Some(path) = file {
        if let Ok(settings) = config::Config::builder()
            .add_source(config::File::with_name(path))
            .build()
            && let Ok(reg) = settings.try_deserialize::<ProviderRegistry>()
        {
            log::info!("Loaded LLM providers from: {path}");
            return Some(reg);
        }
        log::warn!("Failed to load or parse config file: {path}");
    }

    // 2. Try inline JSON (for Kubernetes ConfigMap)
    let config = inline.filter(|config| !config.is_empty())?;
    match ProviderRegistry::from_json(config) {
        Ok(reg) => Some(reg),
        Err(e) => {
            log::warn!("Ignoring LLM_PROVIDERS_CONFIG, built-in providers only: {e}");
            None
        }
    }
}

/// Built-in providers plus the configured ones.
pub(super) fn merged(configured: Option<ProviderRegistry>) -> ProviderRegistry {
    let defaults = ProviderRegistry::with_defaults();
    match configured {
        Some(reg) => {
            let (reg, dropped) = reg.checked();
            for why in dropped {
                log::warn!("Ignoring LLM provider {why}");
            }
            defaults.merge(reg)
        }
        None => defaults,
    }
}

#[cfg(test)]
fn registry_from(file: Option<&str>, inline: Option<&str>) -> ProviderRegistry {
    merged(configured_from(file, inline))
}

/// Get cached providers (no allocation per call)
pub(super) fn get_providers() -> &'static [ConfigurableProvider] {
    &CACHED_PROVIDERS
}

pub(super) fn is_llm_path(path: &str) -> bool {
    PROVIDER_REGISTRY
        .providers
        .iter()
        .any(|config| config.paths.iter().any(|p| path_matches(path, p)))
}

/// The built-in path pattern a POST to `path` matches when no provider lists `host`, so it is not recorded; none
/// with shape detection on, which records it.
pub(super) fn unlisted_llm_path(host: &str, path: &str) -> Option<&'static str> {
    static BUILTIN: Lazy<ProviderRegistry> = Lazy::new(ProviderRegistry::with_defaults);
    let path = path.split_once('?').map_or(path, |(p, _)| p);
    // Not a record-only entry's: no setting reads another host's, and `POST /v1/sessions` is often a login.
    let entries = BUILTIN.providers.iter().filter(|p| !p.record_only);
    let mut patterns = entries.flat_map(|p| &p.paths);
    let pattern = patterns.find(|p| path_matches(path, p))?;
    (!detect_by_shape() && !PROVIDER_REGISTRY.may_serve_host(host))
        .then(|| pattern.trim_end_matches('$'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_llm_path_on_an_unlisted_host_is_named() {
        for (host, path, want) in [
            (
                "llm.corp.example",
                "/openai/v1/chat/completions?key=k",
                Some("/chat/completions"),
            ),
            (
                "llm.corp.example:8443",
                "/v1/messages",
                Some("/v1/messages"),
            ),
            (
                "gw.example",
                "/m/gemini-3-flash:streamGenerateContent",
                Some("streamGenerateContent"),
            ),
            ("api.openai.com", "/v1/chat/completions", None),
            // Listed, though not with this path.
            ("api.anthropic.com", "/v1/chat/completions", None),
            ("noise.example", "/api/data", None),
            ("noise.example", "/api?next=/v1/messages", None),
            ("noise.example", "/api?m=generateContent", None),
            ("shop.example", "/v1/sessions", None),
        ] {
            assert_eq!(unlisted_llm_path(host, path), want, "{host}{path}");
        }
        set_detect_by_shape(true);
        assert_eq!(unlisted_llm_path("gw.example", "/v1/messages"), None);
        set_detect_by_shape(false);
    }

    #[test]
    fn known_hosts_are_distinct() {
        let hosts = &*KNOWN_HOSTS;
        assert!(hosts.contains(&"api.openai.com"));
        assert!(
            hosts
                .iter()
                .enumerate()
                .all(|(i, h)| !hosts[..i].contains(h))
        );
        // Wildcard hosts are pre-checked by their literal part.
        assert!(hosts.contains(&"bedrock-mantle.") && !hosts.contains(&".rep.googleapis.com"));
        assert!(hosts.iter().all(|h| !h.contains('*') && !h.is_empty()));
    }

    #[test]
    fn configured_providers_keep_the_builtins() -> std::io::Result<()> {
        let ollama = r#"{"providers":[{"name":"ollama","hosts":["ollama.internal"],"paths":["/api/chat$"]}]}"#;
        let path = std::env::temp_dir().join("hb-test-providers-keep-builtins.json");
        std::fs::write(&path, ollama)?;
        for registry in [
            registry_from(None, Some(ollama)),
            registry_from(path.to_str(), None),
        ] {
            let found =
                |host: &str, url: &str| registry.find_provider(host, url).map(|p| p.name.clone());
            assert_eq!(
                found("api.openai.com", "/v1/chat/completions").as_deref(),
                Some("openai")
            );
            assert_eq!(
                found("ollama.internal", "/api/chat").as_deref(),
                Some("ollama")
            );
        }
        std::fs::remove_file(path)
    }

    // LLM_PROVIDERS_CONFIG_FILE goes through the config crate, which also turns `yes` and `1` into booleans.
    #[test]
    fn config_file_reads_flat_response_fields() -> Result<(), config::ConfigError> {
        let yaml = "providers:\n  - name: proxy\n    response:\n      usage_path: meta.usage\n      \
                    prompt_tokens: in\n      cached_tokens: hit\n      prompt_excludes_cache: yes\n      \
                    completion_optional: 1\n      model_path: served.model\n      speed: mode\n";
        let registry = config::Config::builder()
            .add_source(config::File::from_str(yaml, config::FileFormat::Yaml))
            .build()
            .and_then(config::Config::try_deserialize::<ProviderRegistry>)?;
        let provider = ConfigurableProvider::new(registry.providers[0].clone());
        let body = serde_json::json!({"served": {"model": "m-1"},
            "meta": {"usage": {"in": 10, "hit": 3, "mode": "fast"}}});
        let Some(usage) = provider.parse_usage(&body) else {
            panic!("no usage read from {body}");
        };
        assert_eq!((usage.prompt_tokens, usage.completion_tokens), (13, 0));
        assert_eq!(usage.cache_read_tokens, Some(3));
        assert_eq!(usage.model.as_deref(), Some("m-1"));
        assert_eq!(usage.speed.as_deref(), Some("fast"));
        Ok(())
    }
}
