use config::{Config, ConfigError, Environment, Map};
use serde::Deserialize;

fn split_comma_separated(s: &str) -> Vec<String> {
    s.split(',')
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

#[derive(Debug, Deserialize, Clone, Default)]
#[allow(unused)]
pub struct BuiltinProbes {
    pub llm: Option<bool>,
    /// Probe executables with OpenSSL built in (Node.js) or Go crypto/tls, and scan them for AEAD tables when
    /// `llm_aead` is on; on unless set to false.
    pub llm_executables: Option<bool>,
    /// Experimental: record LLM calls to hosts no provider lists, by request path + response usage
    /// shape; off by default.
    pub llm_detect_by_shape: Option<bool>,
    /// Experimental: probe the AEAD cipher of a BoringSSL or aws-lc built into an executable (Bun, rustls),
    /// found by scanning the memory of each new process; off by default.
    pub llm_aead: Option<bool>,
    /// Executable names the AEAD scan is limited to (`claude`, `codex`); any with the library when unset. A
    /// file named only by its version (`claude/versions/2.1.328`) goes by its program's folder.
    #[serde(skip)]
    pub llm_aead_executables: Option<Vec<String>>,
    /// Log one `llm_call` event per recorded call, for a log pipeline; off by default.
    pub llm_call_events: Option<bool>,
    /// Pod labels copied onto LLM metrics (k8s feature); each adds series, so none by default.
    #[serde(skip)]
    pub llm_pod_labels: Option<Vec<String>>,
    /// Namespaces whose pods' TLS calls are recorded (k8s feature); every pod and process when unset.
    #[serde(skip)]
    pub llm_namespaces: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Clone, Default)]
#[allow(unused)]
pub struct Settings {
    #[serde(default)]
    pub builtin_probes: BuiltinProbes,
}

impl Settings {
    pub fn new() -> Result<Self, ConfigError> {
        for (key, value) in std::env::vars() {
            if key.starts_with("BUILTIN") || key.starts_with("RUST_LOG") {
                log::debug!("ENV: {key}={value}");
            }
        }

        let settings = Self::from_vars(std::env::vars().collect())?;
        log::debug!("Parsed settings: {settings:?}");
        Ok(settings)
    }

    /// Settings from environment-style variables.
    fn from_vars(vars: Map<String, String>) -> Result<Self, ConfigError> {
        // Read raw: try_parsing turns a lone key like "2024" or "True" into a number or bool.
        let pod_labels = vars
            .get("BUILTIN_PROBES__LLM_POD_LABELS")
            .map(|v| split_comma_separated(v));
        let aead_executables = vars
            .get("BUILTIN_PROBES__LLM_AEAD_EXECUTABLES")
            .map(|v| split_comma_separated(v));
        let namespaces = vars
            .get("BUILTIN_PROBES__LLM_NAMESPACES")
            .map(|v| split_comma_separated(v))
            .filter(|n| !n.is_empty());
        let env = Environment::default().separator("__").try_parsing(true);
        let s = Config::builder()
            .add_source(env.source(Some(vars)))
            .build()?;

        let mut settings: Self = s.try_deserialize()?;
        settings.builtin_probes.llm_pod_labels = pod_labels;
        settings.builtin_probes.llm_aead_executables = aead_executables;
        settings.builtin_probes.llm_namespaces = namespaces;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    #[test]
    #[serial]
    fn test_load_settings() {
        unsafe {
            std::env::set_var("BUILTIN_PROBES__LLM_EXECUTABLES", "false");
            std::env::set_var(
                "BUILTIN_PROBES__LLM_POD_LABELS",
                "variant, app.kubernetes.io/Ver",
            );
        }

        let settings = Settings::new().expect("Failed to load settings");

        assert_eq!(settings.builtin_probes.llm_executables, Some(false));
        let pod_labels = settings.builtin_probes.llm_pod_labels.as_deref();
        assert_eq!(
            pod_labels,
            Some(&["variant", "app.kubernetes.io/Ver"].map(String::from)[..])
        );

        // Clean up the variables set above.
        unsafe {
            std::env::remove_var("BUILTIN_PROBES__LLM_EXECUTABLES");
            std::env::remove_var("BUILTIN_PROBES__LLM_POD_LABELS");
        }
    }

    #[test]
    fn a_file_in_the_working_directory_sets_nothing() -> std::io::Result<()> {
        const CHILD: &str = "HB_TEST_SETTINGS_FILE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let settings = Settings::new().expect("settings load");
            assert_eq!(settings.builtin_probes.llm_namespaces, None);
            return Ok(());
        }
        let dir = std::env::temp_dir().join(format!("hb-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(".env"), "BUILTIN_PROBES__LLM_NAMESPACES=team-a\n")?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "settings::tests::a_file_in_the_working_directory_sets_nothing",
            ])
            .current_dir(&dir)
            .env(CHILD, "1")
            .status()?;
        std::fs::remove_dir_all(&dir)?;
        assert!(status.success());
        Ok(())
    }

    #[test]
    fn test_namespaces_split_on_commas_and_an_empty_list_is_no_scope() {
        let namespaces = |value: &str| {
            let vars = Map::from([("BUILTIN_PROBES__LLM_NAMESPACES".into(), value.into())]);
            Settings::from_vars(vars)
                .expect("settings load")
                .builtin_probes
                .llm_namespaces
        };
        let expected = vec!["team-a".to_string(), "team-b".to_string()];
        assert_eq!(namespaces("team-a, team-b,"), Some(expected));
        assert_eq!(namespaces(""), None);
        assert_eq!(namespaces(" , "), None);
    }

    #[test]
    fn test_call_events_are_off_unless_asked_for() {
        let events = |vars| {
            Settings::from_vars(vars)
                .expect("settings load")
                .builtin_probes
                .llm_call_events
        };
        assert_eq!(events(Map::new()), None);
        let on = Map::from([("BUILTIN_PROBES__LLM_CALL_EVENTS".into(), "true".into())]);
        assert_eq!(events(on), Some(true));
    }

    /// `try_parsing` turns a single list value that looks like a number or bool into one.
    #[test]
    fn test_single_numeric_pod_label_still_loads() {
        for value in ["2024", "True", "007"] {
            let vars = Map::from([("BUILTIN_PROBES__LLM_POD_LABELS".into(), value.into())]);
            let pod_labels = Settings::from_vars(vars)
                .expect("settings load")
                .builtin_probes
                .llm_pod_labels;
            assert_eq!(pod_labels, Some(vec![value.to_string()]));
        }
    }

    #[test]
    fn test_aead_executables_split_on_commas() {
        let vars = Map::from([(
            "BUILTIN_PROBES__LLM_AEAD_EXECUTABLES".into(),
            "claude, codex,".into(),
        )]);
        let names = Settings::from_vars(vars)
            .expect("settings load")
            .builtin_probes
            .llm_aead_executables;
        assert_eq!(names, Some(vec!["claude".to_string(), "codex".to_string()]));
    }
}
