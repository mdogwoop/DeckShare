//! Unified English structured logging and redaction helpers.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    fs::OpenOptions,
    io,
    path::Path,
    sync::{Arc, Mutex},
};
use tracing_subscriber::{EnvFilter, fmt::MakeWriter, layer::SubscriberExt, util::SubscriberInitExt};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LogFormat {
    #[default]
    Compact,
    Pretty,
    Json,
}

#[derive(Clone, Debug)]
pub struct LogConfig {
    pub verbosity: u8,
    pub quiet: bool,
    pub format: LogFormat,
    pub log_file: Option<std::path::PathBuf>,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            verbosity: 0,
            quiet: false,
            format: LogFormat::Compact,
            log_file: None,
        }
    }
}

/// Wrapper that prevents secret bytes or strings from ever leaking via Debug/Display.
#[derive(Clone, PartialEq, Eq)]
pub struct Redacted<T>(T);

impl<T> Redacted<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }
    pub fn expose(&self) -> &T {
        &self.0
    }
}

impl<T> fmt::Debug for Redacted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl<T> fmt::Display for Redacted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

struct DualWriter {
    file: Option<Arc<Mutex<std::fs::File>>>,
}

struct DualGuard {
    file: Option<Arc<Mutex<std::fs::File>>>,
}

impl io::Write for DualGuard {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = io::stderr().write(buf)?;
        if let Some(file) = &self.file
            && let Ok(mut guard) = file.lock()
        {
            let _ = guard.write_all(&buf[..written]);
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = io::stderr().flush();
        if let Some(file) = &self.file
            && let Ok(mut guard) = file.lock()
        {
            let _ = guard.flush();
        }
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for DualWriter {
    type Writer = DualGuard;

    fn make_writer(&'a self) -> Self::Writer {
        DualGuard {
            file: self.file.clone(),
        }
    }
}

fn open_log_file(path: &Path) -> Result<Arc<Mutex<std::fs::File>>> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create log directory {}", parent.display()))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("failed to open log file {}", path.display()))?;
    Ok(Arc::new(Mutex::new(file)))
}

pub fn init(config: &LogConfig) -> Result<()> {
    let default_level = if config.quiet {
        "warn"
    } else {
        match config.verbosity {
            0 => "info",
            1 => "debug",
            _ => "trace",
        }
    };
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(format!("deckshare={default_level},{default_level}")));

    let file = config.log_file.as_deref().map(open_log_file).transpose()?;
    let writer = DualWriter { file };

    match config.format {
        LogFormat::Compact => {
            let layer = tracing_subscriber::fmt::layer()
                .compact()
                .with_target(true)
                .with_writer(writer);
            let _ = tracing_subscriber::registry().with(filter).with(layer).try_init();
        }
        LogFormat::Pretty => {
            let layer = tracing_subscriber::fmt::layer()
                .pretty()
                .with_target(true)
                .with_writer(writer);
            let _ = tracing_subscriber::registry().with(filter).with(layer).try_init();
        }
        LogFormat::Json => {
            let layer = tracing_subscriber::fmt::layer()
                .json()
                .with_target(true)
                .with_writer(writer);
            let _ = tracing_subscriber::registry().with(filter).with(layer).try_init();
        }
    }
    Ok(())
}

/// Forward a structured JSON log event emitted by the Python Wi-Fi helper into tracing.
pub fn forward_helper_log(level: &str, target: &str, message: &str, fields: &serde_json::Value) {
    let fields_str = if fields.is_null() || fields == &serde_json::json!({}) {
        String::new()
    } else {
        fields.to_string()
    };
    match level.to_ascii_uppercase().as_str() {
        "ERROR" => tracing::error!(helper_target = target, details = %fields_str, "{message}"),
        "WARN" | "WARNING" => {
            tracing::warn!(helper_target = target, details = %fields_str, "{message}")
        }
        "DEBUG" => tracing::debug!(helper_target = target, details = %fields_str, "{message}"),
        "TRACE" => tracing::trace!(helper_target = target, details = %fields_str, "{message}"),
        _ => tracing::info!(helper_target = target, details = %fields_str, "{message}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_never_exposes_secret_in_format() {
        let secret = Redacted::new("top-secret-key-1234");
        assert_eq!(format!("{secret}"), "<redacted>");
        assert_eq!(format!("{secret:?}"), "<redacted>");
        assert_eq!(*secret.expose(), "top-secret-key-1234");
    }
}
