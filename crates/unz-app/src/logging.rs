//! Logging: everything goes to the terminal as before (env_logger, `RUST_LOG`), and
//! the engine's messages (from `unz_core`) also go to the activity log in the window.
//! Once the data folder is known, the app's messages also go to `data/unz.log`:
//! the Windows app has no terminal, and a log file is how a problem gets reported.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::sync::Mutex;

use log::{Level, Log, Metadata, Record};

/// The log file, once `to_file` opened it.
static FILE: Mutex<Option<File>> = Mutex::new(None);
/// Past this size the log starts over (the previous one is kept as `unz.log.1`).
const MAX_BYTES: u64 = 5 << 20;

struct Logger {
    terminal: env_logger::Logger,
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        self.terminal.enabled(metadata) || is_engine(metadata)
    }

    fn log(&self, record: &Record) {
        if for_file(record.metadata())
            && let Ok(mut file) = FILE.lock()
            && let Some(file) = file.as_mut()
        {
            let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
            let _ = writeln!(
                file,
                "{time} {:5} {}: {}",
                record.level(),
                record.target(),
                record.args()
            );
        }
        if is_engine(record.metadata()) {
            unz_core::activity::record(record.args().to_string(), record.level() <= Level::Warn);
        }
        if self.terminal.matches(record) {
            self.terminal.log(record);
        }
    }

    fn flush(&self) {
        self.terminal.flush();
    }
}

/// What goes into the log file: our own messages from info up, others' warnings.
fn for_file(metadata: &Metadata) -> bool {
    let ours = metadata.target().starts_with("unz");
    metadata.level() <= if ours { Level::Info } else { Level::Warn }
}

/// Starts writing the log to `path` too, and logs crashes (with where they
/// happened) before the usual report.
pub fn to_file(path: &Path) {
    if path.metadata().is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
    match OpenOptions::new().create(true).append(true).open(path) {
        Ok(file) => *FILE.lock().unwrap() = Some(file),
        Err(e) => log::warn!("can't write the log to {}: {e}", path.display()),
    }
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("crash: {info}");
        usual(info);
    }));
}

/// An engine message worth showing: info and above from `unz_core`.
fn is_engine(metadata: &Metadata) -> bool {
    metadata.target().starts_with("unz_core") && metadata.level() <= Level::Info
}

pub fn init() {
    let terminal = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(
        // the graphics and desktop-portal libraries report every fallback they try
        "info,zbus=error,tracing=warn,gpui::text_system=error,wgpu_hal=off,wgpu_core=warn",
    ))
    .build();
    // the most detailed level either side wants; each side filters for itself
    log::set_max_level(terminal.filter().max(log::LevelFilter::Info));
    log::set_boxed_logger(Box::new(Logger { terminal })).expect("the logger is set up only once");
}
