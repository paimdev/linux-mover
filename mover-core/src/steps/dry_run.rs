use anyhow::Result;

use crate::logging::{LogEvent, Logger};
use crate::steps::model::Step;

/// Walks a step list and logs exactly what each step would do, without
/// executing anything. This is the only way real-execution logic (M5) gets
/// exercised before it's ever run against real hardware — every new Step
/// variant must produce a sensible dry-run log line before it's allowed to
/// do anything destructive.
pub fn dry_run(steps: &[Step], logger: &mut Logger) -> Result<()> {
    let total = steps.len();
    for (i, step) in steps.iter().enumerate() {
        let event = LogEvent::for_step(step.phase(), i + 1, total, step.description(), step.commands(), true);
        logger.log(&event)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Write};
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
    fn logs_one_event_per_step_with_no_side_effects() {
        let buf = SharedBuf::default();
        let mut logger = Logger::for_test(vec![Box::new(buf.clone())]);

        let steps = vec![
            Step::CreatePartitionTable {
                disk: "/dev/nvme0n1".to_string(),
            },
            Step::Unmount {
                mountpoint: "/mnt/linux-mover/new".to_string(),
            },
        ];
        dry_run(&steps, &mut logger).unwrap();

        let contents = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(lines.len(), 2);

        let first: LogEvent = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first.phase, "partition");
        assert_eq!(first.step_index, 1);
        assert_eq!(first.step_total, 2);
        assert!(first.dry_run);
        assert_eq!(first.commands, vec!["parted -s /dev/nvme0n1 mklabel gpt"]);

        let second: LogEvent = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(second.phase, "mount");
        assert_eq!(second.step_index, 2);
    }
}
