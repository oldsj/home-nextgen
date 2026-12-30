//! The log: lines on standard error, where a service manager picks them up.
//!
//! A thread of its own writes them. When nobody reads them, only that thread waits, and the house
//! goes on. Then lines are lost, and the log says how many.
//!
//! The same line again and again is left out, so that nobody can fill the disk with it. The log says
//! so, and later how often. That is counted for each line by itself: whatever one device does, it can't
//! hide a line about anything else. What is said about a lock or an order with a PIN is never left out, and has
//! room of its own.

use std::collections::HashMap;
use std::fmt;
use std::io::Write;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// More than this many lines that nobody has read yet are lost.
const WAITING: usize = 500;
/// So many more may wait when they are about a lock. A burst of other lines can't take that room.
const ABOUT_LOCKS: usize = 500;
/// The same line comes at most this often in `A_WHILE`. A rule at a set time needs ten when a
/// device doesn't turn off.
const SAME: u64 = 20;
const A_WHILE: Duration = Duration::from_secs(10 * 60);
/// So many different lines are counted. The words are ours and the names are from the settings, so
/// there are never as many.
const DIFFERENT: usize = 5000;

pub(crate) struct Lines {
    waiting: SyncSender<String>,
    /// How many wait. The channel doesn't tell.
    many: Arc<AtomicUsize>,
    lost: Arc<AtomicU64>,
    said: Mutex<Said>,
}

/// How often each line was said since then.
struct Said {
    since: Instant,
    times: HashMap<String, u64>,
}

impl Lines {
    pub fn start(mut to: impl Write + Send + 'static) -> Self {
        let (waiting, lines) = sync_channel::<String>(WAITING + ABOUT_LOCKS);
        let (many, lost) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicU64::new(0)));
        let (unread, counted) = (Arc::clone(&many), Arc::clone(&lost));
        // Without the thread every line is lost, and the house still runs.
        let _ = thread::Builder::new().name("log".into()).spawn(move || {
            for line in lines {
                unread.fetch_sub(1, Ordering::Relaxed);
                let _ = writeln!(to, "{line}");
                let lost = counted.swap(0, Ordering::Relaxed);
                if lost > 0 {
                    let _ = writeln!(to, "log: nobody read it, and {lost} lines were lost");
                }
            }
        });
        let said = Mutex::new(Said {
            since: Instant::now(),
            times: HashMap::new(),
        });
        Self {
            waiting,
            many,
            lost,
            said,
        }
    }

    /// Never waits for whoever reads it.
    pub fn say(&self, line: fmt::Arguments<'_>) {
        self.say_at(Instant::now(), line.to_string());
    }

    /// The same, and never left out.
    pub fn record(&self, line: fmt::Arguments<'_>) {
        self.send(line.to_string(), WAITING + ABOUT_LOCKS);
    }

    fn say_at(&self, now: Instant, line: String) {
        let mut said = self.said.lock().unwrap_or_else(PoisonError::into_inner);
        let age = now.saturating_duration_since(said.since);
        if age >= A_WHILE || said.times.len() >= DIFFERENT {
            said.since = now;
            for (line, times) in said.times.drain().filter(|(_, times)| *times > SAME) {
                let left_out = format!("log: left out {} times: {line}", times - SAME);
                self.send(left_out, WAITING);
            }
        }
        let times = said.times.entry(line.clone()).or_default();
        *times += 1;
        if *times < SAME {
            self.send(line, WAITING);
        } else if *times == SAME {
            let last = format!("{line} (often now, so it is left out for a while)");
            self.send(last, WAITING);
        }
    }

    /// `room`: it is lost when as many wait already.
    fn send(&self, line: String, room: usize) {
        let before = self.many.fetch_add(1, Ordering::Relaxed);
        if before >= room || self.waiting.try_send(line).is_err() {
            self.many.fetch_sub(1, Ordering::Relaxed);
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

    #[test]
    fn a_burst_of_other_lines_pushes_out_nothing_about_a_lock() {
        let (open, gate) = channel();
        let (read, text) = channel();
        let lines = Lines::start(Stuck { gate, read });
        for number in 0..3 * WAITING {
            lines.say(format_args!("line {number}"));
        }
        for _ in 0..ABOUT_LOCKS {
            lines.say(format_args!("another line"));
            lines.record(format_args!("captain: unlock sea-bolt"));
        }
        drop(open);
        drop(lines);
        let text = String::from_utf8(text.iter().flatten().collect()).unwrap();
        let orders = text.lines().filter(|it| *it == "captain: unlock sea-bolt");
        assert_eq!(orders.count(), ABOUT_LOCKS);
    }

    #[test]
    fn a_line_again_and_again_is_counted_and_hides_no_other() {
        let (open, gate) = channel();
        let (read, text) = channel();
        let lines = Lines::start(Stuck { gate, read });
        let start = Instant::now();
        // Nobody reads yet, so a flood that isn't stopped before it waits would push the others out.
        for _ in 0..10 * WAITING {
            lines.say_at(start, "sea-window: the state is known".into());
            lines.say_at(start, "sea-window: the state isn't known any more".into());
        }
        lines.say_at(start, "ALERT sea-sink: there is water".into());
        lines.say_at(start + A_WHILE, "sea-plug: the state is known".into());
        drop(open);
        drop(lines);
        let text = String::from_utf8(text.iter().flatten().collect()).unwrap();
        let count = |what: &str| text.lines().filter(|line| line.contains(what)).count();
        assert_eq!(count("ALERT sea-sink: there is water"), 1, "{text}");
        assert_eq!(count("sea-plug: the state is known"), 1, "{text}");
        assert_eq!(count("log: left out 4980 times: sea-window: "), 2, "{text}");
        assert_eq!(text.lines().count(), 44, "{text}");
    }
}
