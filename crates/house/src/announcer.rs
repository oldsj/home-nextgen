//! Tells the network that the bridge is here, in a process of its own.
//!
//! It is the only part that listens to everybody on the network, before anyone has shown who they are.
//! So it knows nothing but the announcement, which is public, and gets little memory. Whatever happens
//! to it, the rules go on, and it is started again.
//!
//! The service starts itself once more, as `house announce NETWORK`, and writes each announcement to
//! it as a line of JSON. When the line of input ends, it says goodbye and ends too.

use std::io::{self, BufRead as _};
use std::net::IpAddr;
use std::process::Stdio;
use std::time::Duration;

use homekit::{Announce, Announcement, Mdns};
use rustix::process::{Resource, Rlimit, nice, setrlimit};
use tokio::io::AsyncWriteExt as _;
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

use crate::log;

/// It needs a tenth of this.
const MEMORY: u64 = 32 * 1024 * 1024;
const START_AGAIN: Duration = Duration::from_secs(10);
const GOODBYE: Duration = Duration::from_secs(3);

/// The service's end. It says goodbye when this is dropped.
pub(crate) struct Announcer(watch::Sender<Option<Announcement>>);

impl Announce for Announcer {
    fn announce(&self, bridge: &Announcement) {
        self.0.send_replace(Some(bridge.clone()));
    }
}

/// Starts it. An error means that the network isn't there now, or that this program can't be found.
pub(crate) fn start(network: &str, address: IpAddr) -> io::Result<Announcer> {
    Mdns::check(network, address)?;
    let (program, network) = (std::env::current_exe()?, network.to_owned());
    let command = move || {
        let mut command = Command::new(&program);
        command.args(["announce", &network]);
        command
    };
    let (to, latest) = watch::channel(None);
    tokio::spawn(keep(command, latest, START_AGAIN));
    Ok(Announcer(to))
}

/// Keeps one running until nobody announces anything any more.
async fn keep(
    command: impl Fn() -> Command,
    mut latest: watch::Receiver<Option<Announcement>>,
    start_again: Duration,
) {
    loop {
        let child = command().stdin(Stdio::piped()).kill_on_drop(true).spawn();
        let why = match child {
            Ok(child) => match feed(child, &mut latest).await {
                Some(why) => why,
                None => return,
            },
            Err(error) => error.to_string(),
        };
        log(format_args!("homekit: the announcer ended: {why}"));
        tokio::select! {
            () = sleep(start_again) => {}
            () = gone(&mut latest) => return,
        }
    }
}

/// Tells it everything that there is to announce. Returns why it ended, or `None` when it should.
async fn feed(
    mut child: Child,
    latest: &mut watch::Receiver<Option<Announcement>>,
) -> Option<String> {
    let mut to = child.stdin.take()?;
    latest.mark_changed(); // a new one knows nothing yet
    loop {
        tokio::select! {
            ended = child.wait() => {
                return Some(ended.map_or_else(|error| error.to_string(), |how| how.to_string()));
            }
            changed = latest.changed() => {
                if changed.is_err() {
                    drop(to);
                    let _ = timeout(GOODBYE, child.wait()).await;
                    return None;
                }
                let now = latest.borrow_and_update().clone();
                let Some(Ok(mut line)) = now.map(|now| serde_json::to_vec(&now)) else { continue };
                line.push(b'\n');
                // When it can't be written, it has ended, and the next turn says how.
                let _ = to.write_all(&line).await;
            }
        }
    }
}

async fn gone(latest: &mut watch::Receiver<Option<Announcement>>) {
    while latest.changed().await.is_ok() {}
}

/// The other process: announces what it reads, until there is no more to read.
///
/// # Errors
/// When the network isn't there, or what it reads isn't an announcement.
pub fn announce(network: &str) -> io::Result<()> {
    // A Mac, which only runs this for a try, doesn't take such a limit.
    if cfg!(target_os = "linux") {
        let (current, maximum) = (Some(MEMORY), Some(MEMORY));
        setrlimit(Resource::Data, Rlimit { current, maximum })?;
    }
    nice(10)?; // the rules go first
    let mut announcer = None;
    for line in io::stdin().lock().lines() {
        let bridge: Announcement = serde_json::from_str(&line?)?;
        let announcer = match &mut announcer {
            Some(announcer) => announcer,
            none => none.insert(Mdns::interface(network, bridge.address)?),
        };
        announcer.announce(&bridge);
    }
    if let Some(announcer) = announcer {
        announcer.end();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn bridge(config_number: u16) -> Option<Announcement> {
        Some(Announcement {
            name: "Tide Cottage".into(),
            address: [192, 0, 2, 7].into(),
            port: 7118,
            device_id: "02:00:00:00:00:07".into(),
            config_number,
            paired: false,
        })
    }

    /// One that ends after each line, as if something had gone wrong.
    #[tokio::test]
    async fn one_that_ends_is_started_again_and_told_again() {
        let file = std::env::temp_dir().join(format!("house-announcer-{}", std::process::id()));
        let _ = fs::remove_file(&file);
        let to = file.clone();
        let command = move || {
            let mut command = Command::new("sh");
            command.args(["-c", "head -n 1 >> \"$0\""]).arg(&to);
            command
        };
        let (say, latest) = watch::channel(bridge(1));
        let running = tokio::spawn(keep(command, latest, Duration::from_millis(20)));
        let heard = |count: usize| {
            let file = file.clone();
            timeout(Duration::from_secs(10), async move {
                loop {
                    let text = fs::read_to_string(&file).unwrap_or_default();
                    if text.lines().count() >= count {
                        return text;
                    }
                    sleep(Duration::from_millis(10)).await;
                }
            })
        };
        let text = heard(3).await.unwrap();
        for line in text.lines() {
            assert_eq!(serde_json::from_str(line).ok(), bridge(1));
        }
        say.send_replace(bridge(2));
        let so_far = text.lines().count();
        let text = heard(so_far + 3).await.unwrap();
        assert_eq!(
            serde_json::from_str(text.lines().last().unwrap()).ok(),
            bridge(2)
        );

        // It ends with the bridge.
        drop(say);
        timeout(Duration::from_secs(5), running)
            .await
            .unwrap()
            .unwrap();
        fs::remove_file(&file).unwrap();
    }
}
