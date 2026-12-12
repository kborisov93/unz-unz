//! Logging: everything goes to the terminal as before (env_logger, `RUST_LOG`), and
//! the engine's messages (from `unz_core`) also go to the activity log in the window.

use log::{Level, Log, Metadata, Record};

struct Logger {
    terminal: env_logger::Logger,
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        self.terminal.enabled(metadata) || is_engine(metadata)
    }

    fn log(&self, record: &Record) {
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
