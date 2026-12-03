//! Process-wide logging.
//!
//! This is the one module every other module may call. It has no
//! dependencies inside the crate and no side effects apart from emitting
//! log records: each record goes to stderr, optionally to a file, and into an
//! in-memory ring buffer that the UI can display.
//!
//! Use the macros: `crate::info!("parsed {} files", n)`. The record's source
//! is the calling module's path, so log lines say where they came from.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const RING_CAPACITY: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }

    pub fn parse(text: &str) -> Option<Level> {
        match text.to_ascii_lowercase().as_str() {
            "debug" => Some(Level::Debug),
            "info" => Some(Level::Info),
            "warn" | "warning" => Some(Level::Warn),
            "error" => Some(Level::Error),
            _ => None,
        }
    }
}

/// One emitted log line.
#[derive(Debug, Clone)]
pub struct Record {
    /// Seconds since the logger was initialised.
    pub seconds: f64,
    pub level: Level,
    /// Module that emitted the record, e.g. `analysis::extract`.
    pub source: String,
    pub message: String,
}

struct Logger {
    min_level: Level,
    started: Instant,
    ring: Mutex<VecDeque<Record>>,
    file: Option<Mutex<File>>,
    revision: AtomicU64,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();

/// Sets up the logger. Later calls are ignored. Logging before `init` uses
/// the defaults (info level, no file).
pub fn init(min_level: Level, file: Option<&Path>) {
    let file = file.and_then(|path| match File::create(path) {
        Ok(f) => Some(Mutex::new(f)),
        Err(err) => {
            eprintln!("callscope: cannot open log file {}: {err}", path.display());
            None
        }
    });
    let _ = LOGGER.set(Logger::new(min_level, file));
}

/// Emits a record. Prefer the `debug!`/`info!`/`warn!`/`error!` macros.
pub fn write(level: Level, module_path: &str, message: String) {
    let logger = LOGGER.get_or_init(|| Logger::new(Level::Info, None));
    if level < logger.min_level {
        return;
    }
    let source = module_path
        .split_once("::")
        .map_or(module_path, |(_, rest)| rest);
    let record = Record {
        seconds: logger.started.elapsed().as_secs_f64(),
        level,
        source: source.to_string(),
        message,
    };
    let line = format!(
        "{:9.3} {:5} [{}] {}",
        record.seconds,
        level.label(),
        record.source,
        record.message
    );
    eprintln!("{line}");
    if let Some(file) = &logger.file
        && let Ok(mut file) = file.lock()
    {
        let _ = writeln!(file, "{line}");
    }
    if let Ok(mut ring) = logger.ring.lock() {
        if ring.len() == RING_CAPACITY {
            ring.pop_front();
        }
        ring.push_back(record);
    }
    logger.revision.fetch_add(1, Ordering::Relaxed);
}

/// The most recent records, oldest first.
pub fn recent(max: usize) -> Vec<Record> {
    let Some(logger) = LOGGER.get() else {
        return Vec::new();
    };
    let Ok(ring) = logger.ring.lock() else {
        return Vec::new();
    };
    let skip = ring.len().saturating_sub(max);
    ring.iter().skip(skip).cloned().collect()
}

/// Increases every time a record is stored; lets readers skip unchanged logs.
pub fn revision() -> u64 {
    LOGGER
        .get()
        .map_or(0, |l| l.revision.load(Ordering::Relaxed))
}

impl Logger {
    fn new(min_level: Level, file: Option<Mutex<File>>) -> Self {
        Logger {
            min_level,
            started: Instant::now(),
            ring: Mutex::new(VecDeque::with_capacity(RING_CAPACITY)),
            file,
            revision: AtomicU64::new(0),
        }
    }
}

#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => { $crate::logging::write($crate::logging::Level::Debug, module_path!(), format!($($arg)*)) };
}

#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => { $crate::logging::write($crate::logging::Level::Info, module_path!(), format!($($arg)*)) };
}

#[macro_export]
macro_rules! warn {
    ($($arg:tt)*) => { $crate::logging::write($crate::logging::Level::Warn, module_path!(), format!($($arg)*)) };
}

#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => { $crate::logging::write($crate::logging::Level::Error, module_path!(), format!($($arg)*)) };
}
