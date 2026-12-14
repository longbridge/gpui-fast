//! The stderr logger `RUST_LOG` asks for, shared by the examples that log the platform's
//! records next to their own lines: `RUST_LOG=<level>` prints records at that level or above,
//! `RUST_LOG=<target>=<level>` only those whose target starts with `<target>`.

/// The logger `RUST_LOG` asks for, if it does.
struct StderrLog {
    target: String,
}

impl log::Log for StderrLog {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.target().starts_with(&self.target)
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!(
                "{} [{} {}] {}",
                time_of_day(),
                record.level(),
                record.target(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}

pub(crate) fn install_log() {
    let Ok(filter) = std::env::var("RUST_LOG") else {
        return;
    };
    let (target, level) = filter.rsplit_once('=').unwrap_or(("", &filter));
    let Ok(level) = level.parse::<log::LevelFilter>() else {
        return;
    };
    let target = target.to_string();
    if log::set_boxed_logger(Box::new(StderrLog { target })).is_ok() {
        log::set_max_level(level);
    }
}

/// The UTC time of day, `HH:MM:SS.mmm`, to line logs up with other tools'.
pub(crate) fn time_of_day() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let (seconds, millis) = (now.as_secs() % 86_400, now.subsec_millis());
    format!(
        "{:02}:{:02}:{:02}.{millis:03}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}
