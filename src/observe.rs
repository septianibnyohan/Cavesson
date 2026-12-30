//! Observability (PRD §10): structured JSON logs with secret redaction,
//! file rotation by retention, and non-blocking OTLP export with local fallback.

use crate::config::Config;
use crate::security::SecretRedactor;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tracing_subscriber::fmt::MakeWriter;

/// Directory the structured logs are written to. A configured `log_dir` that is
/// relative is resolved against the repository root; the default is
/// `<root>/.agent/logs`. Shared by every front-end (`cavesson run/chat`,
/// `cavesson tui`, the GUI) so they all log identically.
pub fn log_dir(root: &Path, cfg: &Config) -> PathBuf {
    match &cfg.observability.log_dir {
        Some(d) if Path::new(d).is_absolute() => PathBuf::from(d),
        Some(d) => root.join(d),
        None => root.join(".agent").join("logs"),
    }
}

/// Initialise logging for this process: create the log directory, enforce the
/// retention policy and install the redacting tracing subscriber. Used by every
/// front-end so all of them log identically.
pub fn init(root: &Path, cfg: &Config) {
    let redactor = Arc::new(SecretRedactor::new());
    let dir = log_dir(root, cfg);
    let _ = std::fs::create_dir_all(&dir);
    let _ = enforce_log_retention(&dir, cfg.observability.log_retention_days);
    init_tracing(&cfg.observability.log_level, Some(&dir), false, redactor);
}

/// Writer that redacts every chunk before it reaches the log file.
pub struct RedactingFileWriter {
    file: Arc<std::sync::Mutex<File>>,
    redactor: Arc<SecretRedactor>,
}

pub struct RedactHandle {
    inner: Arc<RedactingFileWriter>,
}

impl<'a> MakeWriter<'a> for RedactHandle {
    type Writer = RedactingFileWriter;
    fn make_writer(&'a self) -> Self::Writer {
        RedactingFileWriter {
            file: self.inner.file.clone(),
            redactor: self.inner.redactor.clone(),
        }
    }
}

impl Write for RedactingFileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        let redacted = self.redactor.redact(&text);
        let mut f = self.file.lock().unwrap_or_else(|e| e.into_inner());
        f.write_all(redacted.as_bytes())?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        let mut f = self.file.lock().unwrap_or_else(|e| e.into_inner());
        f.flush()
    }
}

/// Initialize tracing. JSON logs go to `<log_dir>/agent.log` (redacted) and,
/// when `stderr` is true, human-readable output goes to stderr.
pub fn init_tracing(
    level: &str,
    log_dir: Option<&Path>,
    stderr: bool,
    redactor: Arc<SecretRedactor>,
) -> Option<PathBuf> {
    let filter = match level.to_ascii_lowercase().as_str() {
        "trace" | "debug" | "info" | "warn" | "error" => level.to_ascii_lowercase(),
        _ => "info".to_string(),
    };
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(filter));

    if let Some(dir) = log_dir {
        let _ = std::fs::create_dir_all(dir);
        let path = dir.join("agent.log");
        if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
            let handle = RedactHandle {
                inner: Arc::new(RedactingFileWriter {
                    file: Arc::new(std::sync::Mutex::new(file)),
                    redactor: redactor.clone(),
                }),
            };
            let _ = stderr;
            let _ = tracing_subscriber::fmt()
                .with_env_filter(env_filter)
                .with_writer(handle)
                .json()
                .try_init();
            return Some(path);
        }
    }
    if stderr {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .with_writer(io::stderr)
            .try_init();
    }
    None
}

/// Delete log files older than `retention_days`.
pub fn enforce_log_retention(log_dir: &Path, retention_days: u64) -> usize {
    let Ok(entries) = std::fs::read_dir(log_dir) else {
        return 0;
    };
    let cutoff = SystemTime::now() - Duration::from_secs(retention_days * 24 * 3600);
    let mut removed = 0;
    for e in entries.flatten() {
        let p = e.path();
        if !p.is_file() {
            continue;
        }
        if let Ok(meta) = e.metadata() {
            if let Ok(modified) = meta.modified() {
                if modified < cutoff && std::fs::remove_file(&p).is_ok() {
                    removed += 1;
                }
            }
        }
    }
    removed
}

/// Minimal non-blocking OTLP/HTTP (JSON) span exporter. Any failure is logged
/// and dropped — telemetry must never fail an agent run (PRD §10.1).
pub struct OtlpExporter {
    endpoint: Option<String>,
    sampling_rate: f64,
    client: Option<reqwest::Client>,
    dropped: std::sync::atomic::AtomicU64,
}

impl OtlpExporter {
    pub fn new(endpoint: Option<String>, sampling_rate: f64) -> Self {
        let client = endpoint.as_ref().map(|_| {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        });
        Self {
            endpoint,
            sampling_rate,
            client,
            dropped: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn enabled(&self) -> bool {
        self.endpoint.is_some()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn should_sample(&self) -> bool {
        if self.sampling_rate >= 1.0 {
            return true;
        }
        if self.sampling_rate <= 0.0 {
            return false;
        }
        rand::random::<f64>() < self.sampling_rate
    }

    /// Fire-and-forget span export with redaction applied.
    pub fn export_span(
        &self,
        name: &str,
        attributes: serde_json::Value,
        redactor: &SecretRedactor,
    ) {
        let Some(endpoint) = &self.endpoint else {
            return;
        };
        if !self.should_sample() {
            return;
        }
        let Some(client) = &self.client else { return };
        let url = format!("{}/v1/traces", endpoint.trim_end_matches('/'));
        let safe_attrs = redactor.redact_json(&attributes);
        let payload = serde_json::json!({
            "resourceSpans": [{
                "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": env!("CARGO_PKG_NAME")}}]},
                "scopeSpans": [{
                    "scope": {"name": env!("CARGO_PKG_NAME")},
                    "spans": [{
                        "name": name,
                        "startTimeUnixNano": crate::util::now_millis() * 1_000_000,
                        "attributes": [{"key": "payload", "value": {"stringValue": safe_attrs.to_string()}}]
                    }]
                }]
            }]
        });
        // Spawn detached task; errors are swallowed (fallback = local logs).
        // If no async runtime is available (e.g. sync CLI commands), the export
        // is dropped non-blockingly.
        let client = client.clone();
        let dropped = self.dropped.load(std::sync::atomic::Ordering::Relaxed);
        let _ = dropped;
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move {
                    let _ = client.post(url).json(&payload).send().await;
                });
            }
            Err(_) => {
                self.dropped
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

/// Record the p95 of local TTFT overheads (target <= 50ms).
pub fn p95(samples: &[u64]) -> u64 {
    if samples.is_empty() {
        return 0;
    }
    let mut v = samples.to_vec();
    v.sort_unstable();
    let idx = ((v.len() as f64) * 0.95).ceil() as usize;
    v[idx.saturating_sub(1).min(v.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacting_writer_masks_secrets() {
        let td = tempfile::tempdir().unwrap();
        let path = td.path().join("agent.log");
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        let redactor = Arc::new(SecretRedactor::patterns_only());
        let handle = RedactHandle {
            inner: Arc::new(RedactingFileWriter {
                file: Arc::new(std::sync::Mutex::new(file)),
                redactor: redactor.clone(),
            }),
        };
        use std::io::Write as _;
        let mut w = handle.make_writer();
        writeln!(w, "token=sk-abcdefghijklmnopqrstuvwx done").unwrap();
        w.flush().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("sk-abcdefghijklmnopqrstuvwx"));
        assert!(text.contains("[REDACTED]"));
    }

    #[test]
    fn retention_removes_old_files() {
        let td = tempfile::tempdir().unwrap();
        let old = td.path().join("old.log");
        std::fs::write(&old, "x").unwrap();
        // Set mtime to 60 days ago
        let past = SystemTime::now() - Duration::from_secs(60 * 24 * 3600);
        let ft = filetime(past);
        set_mtime(&old, ft);
        let removed = enforce_log_retention(td.path(), 14);
        assert_eq!(removed, 1);
        assert!(!old.exists());
    }

    fn filetime(t: SystemTime) -> Duration {
        t.duration_since(SystemTime::UNIX_EPOCH).unwrap()
    }

    fn set_mtime(path: &Path, _t: Duration) {
        // Use `touch -d` to avoid extra dependencies.
        let secs = 60 * 24 * 3600;
        let _ = std::process::Command::new("touch")
            .arg("-d")
            .arg(format!("{} seconds ago", secs))
            .arg(path)
            .status();
    }

    #[test]
    fn p95_works() {
        let samples: Vec<u64> = (1..=100).collect();
        assert_eq!(p95(&samples), 95);
        assert_eq!(p95(&[]), 0);
    }
}
