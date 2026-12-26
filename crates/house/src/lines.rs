//! The log: lines on standard error, where a service manager picks them up.
//!
//! A thread of its own writes them. When nobody reads them, only that thread waits, and the house
//! goes on. Then lines are lost, and the log says how many.

use std::fmt;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread;

/// More than this many lines that nobody has read yet are lost.
const WAITING: usize = 500;

pub(crate) struct Lines {
    waiting: SyncSender<String>,
    lost: Arc<AtomicU64>,
}

impl Lines {
    pub fn start(mut to: impl Write + Send + 'static) -> Self {
        let (waiting, lines) = sync_channel::<String>(WAITING);
        let lost = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&lost);
        // Without the thread every line is lost, and the house still runs.
        let _ = thread::Builder::new().name("log".into()).spawn(move || {
            for line in lines {
                let _ = writeln!(to, "{line}");
                let lost = counted.swap(0, Ordering::Relaxed);
                if lost > 0 {
                    let _ = writeln!(to, "log: nobody read it, and {lost} lines were lost");
                }
            }
        });
        Self { waiting, lost }
    }

    /// Never waits.
    pub fn say(&self, line: fmt::Arguments<'_>) {
        if self.waiting.try_send(line.to_string()).is_err() {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::mpsc::{Receiver, Sender, channel};

    use super::*;

    /// Takes nothing until the gate opens.
    struct Stuck {
        gate: Receiver<()>,
        read: Sender<Vec<u8>>,
    }

    impl Write for Stuck {
        fn write(&mut self, text: &[u8]) -> io::Result<usize> {
            // An error: the gate is open for good.
            let _ = self.gate.recv();
            let _ = self.read.send(text.to_vec());
            Ok(text.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_log_that_nobody_reads_holds_nothing_up() {
        let (open, gate) = channel();
        let (read, text) = channel();
        let lines = Lines::start(Stuck { gate, read });
        // This would hang if it waited.
        for number in 0..3 * WAITING {
            lines.say(format_args!("line {number}"));
        }
        drop(open);
        drop(lines);
        let text = String::from_utf8(text.iter().flatten().collect()).unwrap();
        assert!(text.starts_with("line 0\n"), "{text}");
        assert!(text.contains("lines were lost"), "{text}");
        assert!(text.lines().count() <= WAITING + 3);
    }
}
