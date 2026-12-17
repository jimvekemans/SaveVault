//! Observational logging facade over `tracing` with TTY-aware console and rotating `0600` JSONL sinks.

use crate::config::scrub_credentials_in_text;
use anyhow::Result;
use std::fs::{self, OpenOptions};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::Layer;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

const DEFAULT_MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogFormat {
    #[default]
    Pretty,
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorChoice {
    #[default]
    Auto,
    Never,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogSettings {
    pub log_dir: PathBuf,
    pub format: LogFormat,
    pub verbosity: u8,
    pub color: ColorChoice,
    pub enable_console: bool,
}

impl LogSettings {
    pub fn for_cli(
        log_dir: PathBuf,
        format: LogFormat,
        verbosity: u8,
        color: ColorChoice,
    ) -> Self {
        Self {
            log_dir,
            format,
            verbosity,
            color,
            enable_console: verbosity > 0,
        }
    }
}

/// True when ANSI styling should be emitted given `choice`, `is_tty`, and `NO_COLOR`.
pub fn should_use_color(choice: ColorChoice, is_tty: bool) -> bool {
    choice == ColorChoice::Auto
        && is_tty
        && std::env::var_os("NO_COLOR").is_none_or(|val| val.is_empty())
}

/// Rotating, owner-only (`0600`) line-buffered writer that scrubs URL credentials from every line.
#[derive(Clone)]
pub struct RotatingJsonlWriter {
    path: PathBuf,
    prev_path: PathBuf,
    max_bytes: u64,
    lock: Arc<Mutex<()>>,
}

impl RotatingJsonlWriter {
    pub fn new(path: PathBuf) -> Self {
        Self::with_max_bytes(path, DEFAULT_MAX_LOG_BYTES)
    }

    pub fn with_max_bytes(path: PathBuf, max_bytes: u64) -> Self {
        let prev_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| format!("{n}.prev"))
            .unwrap_or_else(|| "savevault.log.prev".to_string());
        let prev_path = path.with_file_name(prev_name);
        Self {
            path,
            prev_path,
            max_bytes: max_bytes.max(1),
            lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn prev_path(&self) -> &Path {
        &self.prev_path
    }

    pub fn write_scrubbed_bytes(&self, raw: &[u8]) -> std::io::Result<()> {
        let lossy = String::from_utf8_lossy(raw);
        let scrubbed = scrub_credentials_in_text(&lossy);
        let bytes = scrubbed.as_bytes();
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());

        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        if let Ok(meta) = fs::metadata(&self.path)
            && meta.len() > 0
            && meta.len().saturating_add(bytes.len() as u64) > self.max_bytes
        {
            let _ = fs::remove_file(&self.prev_path);
            fs::rename(&self.path, &self.prev_path)?;
        }

        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&self.path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600));
        }
        file.write_all(bytes)?;
        file.flush()?;
        Ok(())
    }
}

pub struct RotatingGuard {
    writer: RotatingJsonlWriter,
    buf: Vec<u8>,
}

impl Write for RotatingGuard {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.ends_with(b"\n") {
            let _ = self.writer.write_scrubbed_bytes(&self.buf);
            self.buf.clear();
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() {
            let _ = self.writer.write_scrubbed_bytes(&self.buf);
            self.buf.clear();
        }
        Ok(())
    }
}

impl Drop for RotatingGuard {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

impl<'a> MakeWriter<'a> for RotatingJsonlWriter {
    type Writer = RotatingGuard;

    fn make_writer(&'a self) -> Self::Writer {
        RotatingGuard {
            writer: self.clone(),
            buf: Vec::new(),
        }
    }
}

/// Initializes the global `tracing` subscriber once per process (binaries only).
pub fn init(settings: LogSettings) -> Result<()> {
    static INIT: OnceLock<()> = OnceLock::new();
    let mut called = false;
    INIT.get_or_init(|| {
        called = true;
        let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            let directive = match settings.verbosity {
                0 => "save_game_manager=info,warn",
                1 => "save_game_manager=debug,info",
                _ => "trace",
            };
            EnvFilter::new(directive)
        });

        let jsonl_writer =
            RotatingJsonlWriter::new(settings.log_dir.join("savevault.jsonl"));
        let file_layer = tracing_subscriber::fmt::layer()
            .json()
            .with_ansi(false)
            .with_writer(jsonl_writer);

        let use_color =
            should_use_color(settings.color, std::io::stderr().is_terminal());
        let console_layer = settings.enable_console.then(|| match settings.format {
            LogFormat::Pretty => tracing_subscriber::fmt::layer()
                .with_ansi(use_color)
                .with_target(false)
                .with_writer(std::io::stderr)
                .boxed(),
            LogFormat::Json => tracing_subscriber::fmt::layer()
                .json()
                .with_ansi(false)
                .with_target(true)
                .with_writer(std::io::stderr)
                .boxed(),
        });

        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(file_layer)
            .with(console_layer)
            .try_init();
    });
    let _ = called;
    Ok(())
}

/// Appends one scrubbed line to the GUI log file with `0600` permissions and size rotation.
/// Never panics or surfaces errors to callers.
pub fn write_gui_log_line(log_path: &Path, line: &str) {
    let writer = RotatingJsonlWriter::new(log_path.to_path_buf());
    let mut payload = scrub_credentials_in_text(line);
    if !payload.ends_with('\n') {
        payload.push('\n');
    }
    let _ = writer.write_scrubbed_bytes(payload.as_bytes());
}

/// Emits an observational info event with any URL credentials scrubbed.
pub fn info(component: &str, message: &str) {
    let clean = scrub_credentials_in_text(message);
    tracing::info!(component, "{clean}");
}

/// What a caught panic said, for a message to the player or the log.
pub fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no message".to_string())
}

/// Emits an observational warning event with any URL credentials scrubbed.
pub fn warn(component: &str, message: &str) {
    let clean = scrub_credentials_in_text(message);
    tracing::warn!(component, "{clean}");
}

/// Emits an observational error event with any URL credentials scrubbed.
pub fn error(component: &str, message: &str) {
    let clean = scrub_credentials_in_text(message);
    tracing::error!(component, "{clean}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn log_facade_scrubs_credentials_and_rotates_owner_only_jsonl_file() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("logs/savevault.jsonl");
        let writer = RotatingJsonlWriter::with_max_bytes(path.clone(), 120);

        writer
            .write_scrubbed_bytes(
                b"{\"msg\":\"failed https://user:SUPERSECRET_99@git.example.org/repo.git\"}\n",
            )
            .unwrap();
        writer
            .write_scrubbed_bytes(
                b"{\"msg\":\"second line triggering rotation past 120 bytes easily\"}\n",
            )
            .unwrap();

        assert!(path.is_file());
        assert!(writer.prev_path().is_file(), "rotated log should exist");

        let cur_text = fs::read_to_string(&path).unwrap();
        let prev_text = fs::read_to_string(writer.prev_path()).unwrap();
        assert!(
            prev_text.contains("https://user:***@git.example.org/repo.git"),
            "{prev_text}"
        );
        assert!(
            cur_text.contains("second line triggering rotation"),
            "{cur_text}"
        );
        let combined = format!("{prev_text}\n{cur_text}");
        assert!(!combined.contains("SUPERSECRET_99"), "{combined}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
