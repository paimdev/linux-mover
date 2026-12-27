use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

/// One structured log line. Serialized as a single JSON object per line
/// (NDJSON) so both a human scrolling the log file and the GUI's live
/// progress view can consume the same stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEvent {
    pub timestamp: String,
    pub level: LogLevel,
    pub phase: String,
    pub step_index: usize,
    pub step_total: usize,
    pub percent: f64,
    pub message: String,
    /// The real argv(s) this step represents, rendered for display.
    /// Empty for pure informational log lines that aren't tied to a step.
    pub commands: Vec<String>,
    pub dry_run: bool,
}

impl LogEvent {
    pub fn for_step(
        phase: impl Into<String>,
        step_index: usize,
        step_total: usize,
        message: impl Into<String>,
        commands: Vec<String>,
        dry_run: bool,
    ) -> Self {
        let percent = if step_total == 0 {
            100.0
        } else {
            (step_index as f64 / step_total as f64) * 100.0
        };
        Self {
            timestamp: chrono::Utc::now().to_rfc3339(),
            level: LogLevel::Info,
            phase: phase.into(),
            step_index,
            step_total,
            percent,
            message: message.into(),
            commands,
            dry_run,
        }
    }
}

/// Writes every `LogEvent` as one NDJSON line to each configured sink,
/// flushing after every line. Flushing per line matters because stdout
/// becomes fully block-buffered once piped (e.g. through `pkexec` into the
/// GUI) rather than line-buffered as it is on a TTY — without an explicit
/// flush, a live progress view would see output arrive in large delayed
/// chunks instead of a smooth stream.
pub struct Logger {
    sinks: Vec<Box<dyn Write + Send>>,
}

impl Logger {
    /// Logs to stdout and appends to a persistent log file on disk.
    pub fn to_stdout_and_file(log_path: &Path) -> Result<Self> {
        if let Some(parent) = log_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create log directory {}", parent.display()))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
            .with_context(|| format!("failed to open log file {}", log_path.display()))?;
        Ok(Self {
            sinks: vec![Box::new(io::stdout()), Box::new(file)],
        })
    }

    #[cfg(test)]
    pub fn for_test(sinks: Vec<Box<dyn Write + Send>>) -> Self {
        Self { sinks }
    }

    pub fn log(&mut self, event: &LogEvent) -> Result<()> {
        let line = serde_json::to_string(event).context("failed to serialize log event")?;
        for sink in &mut self.sinks {
            writeln!(sink, "{line}").context("failed to write log line")?;
            sink.flush().context("failed to flush log sink")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.lock().unwrap().flush()
        }
    }

    #[test]
    fn writes_one_ndjson_line_per_event_to_every_sink() {
        let buf_a = SharedBuf::default();
        let buf_b = SharedBuf::default();
        let mut logger = Logger {
            sinks: vec![Box::new(buf_a.clone()), Box::new(buf_b.clone())],
        };

        let event = LogEvent::for_step(
            "partition",
            1,
            4,
            "Creating GPT partition table",
            vec!["parted -s /dev/nvme0n1 mklabel gpt".to_string()],
            true,
        );
        logger.log(&event).unwrap();

        for buf in [&buf_a, &buf_b] {
            let contents = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
            assert_eq!(contents.lines().count(), 1);
            let parsed: LogEvent = serde_json::from_str(contents.trim()).unwrap();
            assert_eq!(parsed.phase, "partition");
            assert_eq!(parsed.step_index, 1);
            assert_eq!(parsed.step_total, 4);
            assert_eq!(parsed.percent, 25.0);
            assert!(parsed.dry_run);
        }
    }

    #[test]
    fn multiple_events_append_multiple_lines() {
        let buf = SharedBuf::default();
        let mut logger = Logger {
            sinks: vec![Box::new(buf.clone())],
        };
        for i in 1..=3 {
            logger
                .log(&LogEvent::for_step("copy", i, 3, "copying", vec![], true))
                .unwrap();
        }
        let contents = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        assert_eq!(contents.lines().count(), 3);
    }

    #[test]
    fn percent_is_100_when_step_total_is_zero() {
        let event = LogEvent::for_step("noop", 0, 0, "nothing to do", vec![], true);
        assert_eq!(event.percent, 100.0);
    }
}
