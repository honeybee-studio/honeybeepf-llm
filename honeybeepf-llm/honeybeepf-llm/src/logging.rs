//! Log setup: `RUST_LOG` picks the levels and `LOG_FORMAT` the format; audit and call events stay on unless
//! `RUST_LOG` names them.

use std::io::IsTerminal;
use tracing_subscriber::EnvFilter;

/// How each log line is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogFormat {
    /// For people: level, target, message, then any fields.
    Text,
    /// One JSON object per line, for a log pipeline or a SIEM.
    Json,
}

impl LogFormat {
    /// The format `LOG_FORMAT` asks for; unset or empty is text.
    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        match value.map(str::trim).unwrap_or_default() {
            "" | "text" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            other => Err(format!(
                "LOG_FORMAT={other:?} is not text or json; using text"
            )),
        }
    }
}

/// The filter from `rust_log`, or `info`/`warn` by `verbose`, with audit and call events at info unless it sets them.
/// An empty `rust_log` counts as unset; one that does not parse falls back too, and the error says so.
pub fn filter(rust_log: Option<&str>, verbose: bool) -> (EnvFilter, Option<String>) {
    let fallback = if verbose { "info" } else { "warn" };
    let rust_log = rust_log.filter(|v| !v.trim().is_empty());
    let (mut base, error) = match rust_log.map(|v| (v, EnvFilter::try_new(v))) {
        Some((_, Ok(f))) => (f, None),
        Some((v, Err(e))) => (
            EnvFilter::new(fallback),
            Some(format!("RUST_LOG={v:?} is invalid ({e}); using {fallback}")),
        ),
        None => (EnvFilter::new(fallback), None),
    };
    for target in [crate::audit::TARGET, crate::telemetry::CALL_EVENT_TARGET] {
        let named = error.is_none() && rust_log.is_some_and(|v| v.contains(target));
        if !named && let Ok(directive) = format!("{target}=info").parse() {
            base = base.add_directive(directive);
        }
    }
    (base, error)
}

/// Install the global logger; `log` macros reach it through the bridge `init` sets up.
pub fn init(verbose: bool) {
    let rust_log = std::env::var("RUST_LOG").ok();
    let format = LogFormat::parse(std::env::var("LOG_FORMAT").ok().as_deref());
    let (filter, filter_error) = filter(rust_log.as_deref(), verbose);
    // Colour only on a terminal: in kubectl logs or a log pipeline the escape codes split field names.
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(std::io::stdout().is_terminal());
    if format == Ok(LogFormat::Json) {
        builder
            .json()
            .with_current_span(false)
            .with_span_list(false)
            .init();
    } else {
        builder.init();
    }
    if let Err(e) = format {
        log::warn!("{e}");
    }
    if let Some(e) = filter_error {
        log::warn!("{e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_format_is_text_unless_json_is_asked_for() {
        assert_eq!(LogFormat::parse(None), Ok(LogFormat::Text));
        assert_eq!(LogFormat::parse(Some("")), Ok(LogFormat::Text));
        assert_eq!(LogFormat::parse(Some("json")), Ok(LogFormat::Json));
        assert_eq!(LogFormat::parse(Some(" json ")), Ok(LogFormat::Json));
        assert!(LogFormat::parse(Some("JSON5")).is_err());
    }

    #[test]
    fn audit_events_stay_on_unless_rust_log_sets_them() {
        assert!(
            filter(Some("warn"), false)
                .0
                .to_string()
                .contains("audit=info")
        );
        assert!(filter(None, false).0.to_string().contains("audit=info"));
        let own = filter(Some("warn,audit=off"), false).0.to_string();
        assert!(
            own.contains("audit=off") && !own.contains("audit=info"),
            "{own}"
        );
    }

    #[test]
    fn call_events_stay_on_unless_rust_log_sets_them() {
        let quiet = filter(Some("warn"), false).0.to_string();
        assert!(quiet.contains("llm_call=info"), "{quiet}");
        let own = filter(Some("info,llm_call=off"), false).0.to_string();
        assert!(own.contains("llm_call=off"), "{own}");
        assert!(!own.contains("llm_call=info"), "{own}");
    }

    #[test]
    fn an_invalid_or_empty_rust_log_falls_back_and_an_invalid_one_says_why() {
        let (bad, error) = filter(Some("info,kube=warning"), false);
        assert_eq!(bad.to_string(), "llm_call=info,audit=info,warn");
        assert!(error.is_some_and(|e| e.contains("kube=warning")));
        let (empty, error) = filter(Some(" "), false);
        assert_eq!(empty.to_string(), "llm_call=info,audit=info,warn");
        assert_eq!(error, None);
        assert_eq!(filter(Some("info"), false).1, None);
    }
}
