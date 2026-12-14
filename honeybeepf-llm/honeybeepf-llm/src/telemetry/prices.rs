//! Price table loading and periodic reload: the built-in table or a synced copy of the published one, with the
//! user's prices over it.

use arc_swap::ArcSwapOption;
use honeybeepf_llm_core::pricing::{Overrides, PriceTable};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::Prices;

/// How often the user price file is reread; kubelet refreshes a ConfigMap volume only about once a minute.
const PRICE_RELOAD_INTERVAL_SECS: u64 = 10;

/// A price file (`LLM_PRICES_SYNCED_FILE` or `LLM_PRICES_CONFIG_FILE`), read again whenever its contents change.
pub(super) struct PriceFile {
    path: String,
    /// Contents last read, so a rewrite with the same bytes reloads nothing.
    seen: Option<String>,
    unreadable: bool,
}

impl PriceFile {
    pub(super) fn new(path: String) -> Self {
        Self {
            path,
            seen: None,
            unreadable: false,
        }
    }

    /// The file's contents if they differ from the last read; a read error is logged once.
    pub(super) fn changed(&mut self) -> Option<&str> {
        match std::fs::read_to_string(&self.path) {
            Ok(json) => {
                self.unreadable = false;
                if self.seen.as_ref() == Some(&json) {
                    return None;
                }
                Some(self.seen.insert(json).as_str())
            }
            Err(e) => {
                if !std::mem::replace(&mut self.unreadable, true) {
                    log::warn!("Price file {} not read: {e}", self.path);
                }
                None
            }
        }
    }

    /// The contents last read, changed or not.
    fn seen(&self) -> Option<&str> {
        self.seen.as_deref()
    }
}

/// The price files the agent watches: a synced copy of the published table and the user's own prices.
#[derive(Default)]
pub(super) struct PriceInputs {
    pub(super) synced: Option<PriceFile>,
    pub(super) custom: Option<PriceFile>,
}

impl PriceInputs {
    /// Whether either file's contents changed since the last read; reads both.
    fn changed(&mut self) -> bool {
        let synced = self.synced.as_mut().is_some_and(|f| f.changed().is_some());
        let custom = self.custom.as_mut().is_some_and(|f| f.changed().is_some());
        synced || custom
    }

    /// The user's prices: the file's last contents, else the inline ones.
    fn custom(&self) -> Option<String> {
        self.custom
            .as_ref()
            .and_then(PriceFile::seen)
            .map(str::to_owned)
            .or_else(inline_prices)
    }
}

/// The newest `checked` date of a table's providers (YYYY-MM-DD dates sort as strings).
fn newest_checked(table: &PriceTable) -> Option<&str> {
    table.sources().iter().map(|s| s.checked.as_str()).max()
}

/// The table under the user's prices: the synced copy of the published table when it passes the checks and is no
/// older than the built-in one, else the built-in table.
pub(super) fn base_table(synced: Option<&str>) -> Result<PriceTable, serde_json::Error> {
    let builtin = PriceTable::builtin()?;
    let Some(json) = synced else {
        return Ok(builtin);
    };
    match PriceTable::from_json(json) {
        Ok(table) if newest_checked(&table) >= newest_checked(&builtin) => Ok(table),
        Ok(table) => {
            log::warn!(
                "Synced price table {} is older than the built-in {}; using the built-in one",
                table.version(),
                builtin.version()
            );
            Ok(builtin)
        }
        Err(e) => {
            log::warn!("Synced price table rejected, using the built-in one: {e}");
            Ok(builtin)
        }
    }
}

/// The base table with the user's prices merged over it.
fn merged_table(
    synced: Option<&str>,
    custom: Option<&str>,
) -> Result<(PriceTable, Overrides), serde_json::Error> {
    let mut table = base_table(synced)?;
    let overrides = match custom {
        Some(json) => table.merge_custom(json)?,
        None => Overrides::default(),
    };
    Ok((table, overrides))
}

/// Inline user prices in `LLM_PRICES_CONFIG` (chart), used when no price file was read.
pub(super) fn inline_prices() -> Option<String> {
    std::env::var("LLM_PRICES_CONFIG")
        .ok()
        .filter(|json| !json.is_empty())
}

/// Swap in the base table merged with the user's prices when either file changed and the result passes the checks.
pub(super) fn reload_prices(prices: &ArcSwapOption<Prices>, files: &mut PriceInputs) {
    let Some(current) = prices.load_full() else {
        return;
    };
    if !files.changed() {
        return;
    }
    let synced = files.synced.as_ref().and_then(PriceFile::seen);
    match merged_table(synced, files.custom().as_deref()) {
        // Back to the contents already loaded, after a rejected file in between.
        Ok((table, _)) if table.version() == current.table.version() => {}
        Ok((table, o)) => {
            crate::audit::prices_reloaded(
                current.table.version(),
                table.version(),
                &o.replaced,
                &o.added,
            );
            prices.store(Some(Arc::new(Prices::new(table))));
        }
        Err(e) => log::warn!(
            "Custom prices rejected, keeping price table {}: {e}",
            current.table.version()
        ),
    }
}

/// Reread the price files every PRICE_RELOAD_INTERVAL_SECS until shutdown.
pub(super) fn start_price_reload(prices: Arc<ArcSwapOption<Prices>>, mut files: PriceInputs) {
    let shutdown = crate::probes::shutdown_flag();
    std::thread::spawn(move || {
        while !shutdown.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(PRICE_RELOAD_INTERVAL_SECS));
            reload_prices(&prices, &mut files);
        }
    });
}

/// Load the built-in price table and merge user prices over it; a rejected user file keeps the built-in one.
#[cfg(test)]
pub(super) fn load_prices(custom: Option<&str>) -> Option<Prices> {
    load_prices_over(None, custom)
}

/// Load the base table (see [`base_table`]) and merge user prices over it; rejected user prices keep the base one.
pub(super) fn load_prices_over(synced: Option<&str>, custom: Option<&str>) -> Option<Prices> {
    let mut table = match base_table(synced) {
        Ok(table) => table,
        Err(e) => {
            log::warn!("Built-in price table rejected, LLM cost not recorded: {e}");
            return None;
        }
    };
    let mut changed = (Vec::new(), Vec::new());
    if let Some(json) = custom {
        match table.merge_custom(json) {
            Ok(o) => changed = (o.replaced, o.added),
            Err(e) => log::warn!(
                "Custom price table rejected, using price table {} without it: {e}",
                table.version()
            ),
        }
    }
    crate::audit::prices_loaded(table.version(), &changed.0, &changed.1);
    for s in table.sources() {
        log::debug!(
            "Price table {}: {} prices from {} (checked {})",
            table.version(),
            s.provider,
            s.url,
            s.checked
        );
    }
    Some(Prices::new(table))
}
