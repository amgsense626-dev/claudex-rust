//! Provider-published model limits, discovered from a deployment's own
//! `/models` listing.
//!
//! OpenAI-compatible gateways publish the facts the built-in catalogue cannot
//! know: a deployment id such as `scnet/SCNet-Max` carries its real
//! `context_window` (1M, say) and `max_output_tokens` (128k). The catalogue only
//! knows the model families it ships, so an unknown gateway id used to fall back
//! to the conservative 200k window and a 32k output default. That made a 1M
//! deployment show `Context 0/200000`, compact at 167k, and cap every response
//! at 32k — the tool silently used a fifth of the window the model really has.
//!
//! This module is the missing half of that pipeline:
//!
//! * [`parse_model_row`] reads the window from every spelling gateways use
//!   (`context_window`, `context_length`, `max_input_tokens`, `max_context_length`,
//!   `context_window_size`) and the output cap from `max_output_tokens` /
//!   `max_completion_tokens` / `top_provider.max_completion_tokens`.
//! * [`store`] / [`load_cached`] persist the answer per `(origin, model)` next to
//!   the config, so the window is known before the first request of the next
//!   process — no network round trip on the startup path.
//! * [`register`] / [`context_window_for`] hold the same answer in memory for the
//!   current process, which is how `compact::model_context_window` (a function
//!   that only receives a model id) learns the real window.
//!
//! A negative result is cached too, briefly: a deployment whose listing does not
//! mention the model must not make every launch pay the same failed request.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use serde_json::Value;

/// How long a positive answer (a row that published a window) stays valid.
const POSITIVE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// How long "this deployment did not publish this model" stays valid. Short
/// enough that a gateway coming up after the editor does not stay invisible for
/// a day, long enough that a dead endpoint costs one probe every few minutes.
const NEGATIVE_TTL: Duration = Duration::from_secs(15 * 60);

/// The per-model facts a `/models` row can supply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DeploymentLimits {
    /// Total input window the deployment will accept.
    pub context_window: Option<u64>,
    /// Largest `max_tokens` / `max_completion_tokens` the deployment accepts.
    pub max_output: Option<u64>,
}

impl DeploymentLimits {
    fn is_empty(&self) -> bool {
        self.context_window.is_none() && self.max_output.is_none()
    }
}

/// One registered deployment model: the origin it was discovered on plus the
/// limits it published.
#[derive(Clone, Debug)]
struct Entry {
    origin: String,
    model: String,
    limits: DeploymentLimits,
}

fn registry() -> &'static Mutex<Vec<Entry>> {
    static REGISTRY: OnceLock<Mutex<Vec<Entry>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Vec::new()))
}

/// Remember what a deployment published for one model.
///
/// Later registrations of the same `(origin, model)` win, so a refresh after a
/// gateway upgrade is visible immediately. Entries are also keyed for lookups
/// that only have the model id (the compaction and footer paths), which is why
/// the origin is stored rather than dropped.
pub(crate) fn register(origin: &str, model: &str, limits: DeploymentLimits) {
    if model.is_empty() || limits.is_empty() {
        return;
    }
    let mut entries = registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = entries
        .iter_mut()
        .find(|entry| entry.model == model && entry.origin == origin)
    {
        existing.limits = limits;
        return;
    }
    entries.push(Entry {
        origin: origin.to_owned(),
        model: model.to_owned(),
        limits,
    });
}

/// The window a deployment published for `model`, preferring `origin` when the
/// caller knows which deployment it is talking to.
pub(crate) fn context_window_for(origin: Option<&str>, model: &str) -> Option<u64> {
    let entries = registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let matches = |entry: &&Entry| entry.model == model;
    entries
        .iter()
        .filter(matches)
        .find(|entry| Some(entry.origin.as_str()) == origin)
        .or_else(|| entries.iter().filter(matches).next())
        .and_then(|entry| entry.limits.context_window)
}

/// The largest output the deployment published for `model`.
pub(crate) fn max_output_for(origin: Option<&str>, model: &str) -> Option<u64> {
    let entries = registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let matches = |entry: &&Entry| entry.model == model;
    entries
        .iter()
        .filter(matches)
        .find(|entry| Some(entry.origin.as_str()) == origin)
        .or_else(|| entries.iter().filter(matches).next())
        .and_then(|entry| entry.limits.max_output)
}

/// Read one `/models` row.
///
/// Gateways disagree on the field name, so every published spelling is tried in
/// order of specificity. A row that names its window in `max_input_tokens` but
/// not `context_window` is still a 1M deployment, and reading only one spelling
/// is what left such models on the 200k default.
pub(crate) fn parse_model_row(row: &Value) -> DeploymentLimits {
    let positive = |value: Option<&Value>| -> Option<u64> {
        value
            .and_then(Value::as_u64)
            .filter(|tokens| *tokens > 0)
            .or_else(|| {
                // Some gateways emit the number as a string.
                value
                    .and_then(Value::as_str)
                    .and_then(|raw| raw.trim().parse::<u64>().ok())
                    .filter(|tokens| *tokens > 0)
            })
    };
    let context_window = [
        "/context_window",
        "/context_length",
        "/max_input_tokens",
        "/max_context_length",
        "/context_window_size",
        "/top_provider/context_length",
    ]
    .iter()
    .find_map(|field| positive(row.pointer(field)));
    let max_output = [
        "/max_output_tokens",
        "/max_completion_tokens",
        "/max_tokens",
        "/top_provider/max_completion_tokens",
        "/output_token_limit",
    ]
    .iter()
    .find_map(|field| positive(row.pointer(field)));
    DeploymentLimits {
        context_window,
        max_output,
    }
}

/// Cache root for discovered deployment limits.
pub(crate) fn cache_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("cache").join("deployment-limits")
}

/// Cache file for one `(origin, model)` pair.
///
/// The digest covers the origin, so two gateways serving the same deployment id
/// never share an entry.
pub(crate) fn cache_path(config_dir: &Path, origin: &str, model: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let identity = format!("{}\0{}", origin.trim_end_matches('/'), model);
    cache_dir(config_dir).join(format!("{:x}", Sha256::digest(identity.as_bytes())))
}

/// A cache file's contents plus whether it is still fresh.
struct Cached {
    limits: DeploymentLimits,
    fresh: bool,
}

fn read_cache(config_dir: &Path, origin: &str, model: &str) -> Option<Cached> {
    let path = cache_path(config_dir, origin, model);
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > 512 {
        return None;
    }
    let age = metadata
        .modified()
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok());
    let value: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    let published = value.get("published").and_then(Value::as_bool)?;
    let limits = if published {
        DeploymentLimits {
            context_window: value.get("context_window").and_then(Value::as_u64),
            max_output: value.get("max_output").and_then(Value::as_u64),
        }
    } else {
        DeploymentLimits::default()
    };
    let ttl = if published {
        POSITIVE_TTL
    } else {
        NEGATIVE_TTL
    };
    Some(Cached {
        limits,
        fresh: age.is_some_and(|age| age < ttl),
    })
}

/// The cached answer for `(origin, model)` when it is still fresh.
///
/// Used both to prime the in-memory registry at startup and to skip a network
/// probe inside [`crate::api::ApiClient`].
pub(crate) fn load_cached(
    config_dir: &Path,
    origin: &str,
    model: &str,
) -> Option<DeploymentLimits> {
    let cached = read_cache(config_dir, origin, model)?;
    if !cached.fresh {
        return None;
    }
    Some(cached.limits)
}

/// Whether a fresh cache entry exists at all, including a cached negative.
///
/// A caller that would otherwise probe the deployment uses this to avoid paying
/// the same failed request on every launch.
pub(crate) fn has_fresh_entry(config_dir: &Path, origin: &str, model: &str) -> bool {
    read_cache(config_dir, origin, model).is_some_and(|cached| cached.fresh)
}

/// Persist one answer. A row with no window is stored as a negative entry so the
/// next process skips the probe (`published: false`).
pub(crate) fn store(
    config_dir: &Path,
    origin: &str,
    model: &str,
    limits: &DeploymentLimits,
) -> std::io::Result<()> {
    let path = cache_path(config_dir, origin, model);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let payload = if limits.is_empty() {
        serde_json::json!({ "published": false })
    } else {
        serde_json::json!({
            "published": true,
            "context_window": limits.context_window,
            "max_output": limits.max_output,
        })
    };
    // Write beside the destination and rename, so a reader never sees a partial
    // document (the same discipline `fs_atomic` uses elsewhere).
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, payload.to_string())?;
    std::fs::rename(&temporary, &path)
}

/// Fill an in-memory map used by the differential tests and by diagnostics.
///
/// Kept small: the production lookups above are the real interface.
#[allow(dead_code)] // PARK: awaiting a diagnostics surface
pub(crate) fn snapshot() -> BTreeMap<(String, String), DeploymentLimits> {
    registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .map(|entry| {
            (
                (entry.origin.clone(), entry.model.clone()),
                entry.limits,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_published_window_spelling_is_read() {
        let rows = [
            serde_json::json!({"context_window": 1_000_000, "max_output_tokens": 128_000}),
            serde_json::json!({"context_length": 1_000_000, "max_output_tokens": 128_000}),
            serde_json::json!({"max_input_tokens": 1_000_000, "max_completion_tokens": 64_000}),
            serde_json::json!({"context_window_size": 1_000_000}),
            serde_json::json!({"top_provider": {"context_length": 1_000_000, "max_completion_tokens": 32_768}}),
            serde_json::json!({"context_window": "1000000", "max_tokens": "16000"}),
        ];
        for row in rows {
            let limits = parse_model_row(&row);
            assert_eq!(
                limits.context_window,
                Some(1_000_000),
                "window missed in {row}"
            );
            assert!(limits.max_output.is_some(), "output missed in {row}");
        }
        // The reported shape of a real gateway row: 1M window, 128k output.
        let real = serde_json::json!({
            "id": "scnet/SCNet-Max",
            "context_length": 1_000_000,
            "context_window": 1_000_000,
            "max_input_tokens": 1_000_000,
            "max_output_tokens": 128_000,
            "object": "model"
        });
        assert_eq!(
            parse_model_row(&real),
            DeploymentLimits {
                context_window: Some(1_000_000),
                max_output: Some(128_000)
            }
        );
    }

    #[test]
    fn zero_and_missing_values_are_not_limits() {
        let limits = parse_model_row(&serde_json::json!({
            "context_window": 0,
            "max_output_tokens": null
        }));
        assert_eq!(limits, DeploymentLimits::default());
        assert!(limits.is_empty());
    }

    #[test]
    fn registered_limits_are_visible_by_model_id() {
        register(
            "https://gateway.example/v1",
            "lab/big-model",
            DeploymentLimits {
                context_window: Some(1_000_000),
                max_output: Some(128_000),
            },
        );
        assert_eq!(context_window_for(None, "lab/big-model"), Some(1_000_000));
        assert_eq!(
            context_window_for(Some("https://gateway.example/v1"), "lab/big-model"),
            Some(1_000_000)
        );
        assert_eq!(max_output_for(None, "lab/big-model"), Some(128_000));
        // An unknown origin still resolves through the single registered entry,
        // which is what the model-id-only compaction path needs.
        assert_eq!(
            context_window_for(Some("https://other.example/v1"), "lab/big-model"),
            Some(1_000_000)
        );
        assert_eq!(context_window_for(None, "lab/other-model"), None);
    }

    #[test]
    fn cache_round_trips_and_marks_negatives() {
        let dir = std::env::temp_dir().join(format!(
            "claudex-deployment-limits-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let origin = "https://gateway.example/v1";
        let model = "lab/cached-model";
        let limits = DeploymentLimits {
            context_window: Some(1_000_000),
            max_output: Some(128_000),
        };
        store(&dir, origin, model, &limits).unwrap();
        assert_eq!(load_cached(&dir, origin, model), Some(limits));
        assert!(has_fresh_entry(&dir, origin, model));

        store(&dir, origin, "lab/unknown-model", &DeploymentLimits::default()).unwrap();
        assert_eq!(load_cached(&dir, origin, "lab/unknown-model"), None);
        assert!(has_fresh_entry(&dir, origin, "lab/unknown-model"));

        // A different origin must not read the first entry.
        assert_eq!(load_cached(&dir, "https://elsewhere.example/v1", model), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
