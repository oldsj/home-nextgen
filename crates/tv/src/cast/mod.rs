//! Read a Google TV over Cast. No pairing. Anyone at the address can claim to be the TV.

#[cfg(feature = "pretend")]
pub mod pretend;
mod tls;
mod wire;

use std::{
    fmt,
    net::{IpAddr, SocketAddr},
    time::Instant,
};

use tokio::{
    io::split,
    select,
    sync::watch,
    time::{Instant as Time, sleep_until},
};

use crate::watch::{Known, after};
pub use crate::{Pace, Power, Report, Why};
use wire::{CONNECTION, HEARTBEAT, RECEIVER, Request, TV, US};

/// All we keep from a status. None means the TV didn't say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    pub standby: Option<bool>,
    pub active_input: Option<bool>,
    pub app: Option<bool>,
    /// True only when every app says it is the idle screen.
    pub idle_screen: Option<bool>,
}

impl fmt::Display for Facts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn word(value: Option<bool>) -> &'static str {
            match value {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unknown",
            }
        }
        write!(
            f,
            "isStandBy={}, isActiveInput={}, app running={}, idle screen={}",
            word(self.standby),
            word(self.active_input),
            word(self.app),
            word(self.idle_screen)
        )
    }
}

fn power(facts: Facts) -> Power {
    match facts.standby {
        Some(true) => Power::Off,
        Some(false) => Power::On,
        None => Power::Unknown(Why::Odd),
    }
}

/// Watches one Google TV until dropped. Must start in a Tokio runtime.
pub struct Watch {
    watch: crate::Watch,
    facts: watch::Receiver<Option<Facts>>,
}

impl Watch {
    /// Connects only to this address on TCP port 8009. There is no check of the TV's identity.
    #[must_use]
    pub fn start(address: IpAddr, pace: Pace) -> Self {
        Self::at((address, 8009).into(), pace)
    }

    /// For a pretend receiver on this computer.
    #[must_use]
    pub fn local(port: u16, pace: Pace) -> Self {
        Self::at(([127, 0, 0, 1], port).into(), pace)
    }

    fn at(address: SocketAddr, pace: Pace) -> Self {
        let (sender, facts) = watch::channel(None);
        let watch = crate::Watch::spawn(move |mut known| async move {
            let mut pause = None;
            loop {
                let began = Instant::now();
                let Err(why) = follow(address, pace, &mut known, &sender).await;
                sender.send_replace(None);
                known.set(Power::Unknown(why));
                let next = pace.pause(pause, began.elapsed());
                pause = Some(next);
                sleep_until(after(next)).await;
            }
        });
        Self { watch, facts }
    }

    #[must_use]
    pub fn now(&self) -> Report {
        self.watch.now()
    }

    /// The latest status on this connection, even when it didn't say whether the TV was asleep.
    #[must_use]
    pub fn facts(&self) -> Option<Facts> {
        *self.facts.borrow()
    }

    /// Like [`crate::Watch::changed`]. Only a change of power or reason counts.
    pub async fn changed(&mut self) -> Option<Report> {
        self.watch.changed().await
    }
}

/// Questions about power and heartbeats have separate deadlines. Neither can keep the other alive.
async fn follow(
    address: SocketAddr,
    pace: Pace,
    known: &mut Known,
    facts: &watch::Sender<Option<Facts>>,
) -> Result<std::convert::Infallible, Why> {
    let stream = tls::connect(address, pace.answer).await?;
    let (mut reader, mut writer) = split(stream);
    Request::Connect.send(&mut writer, pace.answer).await?;
    let mut ping = Time::now();
    let mut ask = ping;
    let mut pings = 0;
    let mut questions = 0;
    let mut id = 0_u32;
    loop {
        // Keep a partial frame across a timer firing. Dropping read_exact would lose its first bytes.
        let mut read = std::pin::pin!(wire::read(&mut reader, pace.answer));
        let bytes = loop {
            select! {
                biased;
                () = sleep_until(ping) => {
                    if pings == 3 {
                        return Err(Why::Silent);
                    }
                    pings += 1;
                    ping = after(pace.answer);
                    Request::Ping.send(&mut writer, pace.answer).await?;
                }
                () = sleep_until(ask) => {
                    if questions == 3 {
                        return Err(Why::Silent);
                    }
                    questions += 1;
                    id = id.checked_add(1).ok_or(Why::Odd)?;
                    ask = after(pace.answer);
                    Request::Status(id).send(&mut writer, pace.answer).await?;
                }
                bytes = &mut read => break bytes?,
            }
        };
        let message = wire::decode(&bytes)?;
        if message.from != TV
            || !matches!(message.to, US | "*")
            || !matches!(message.namespace, CONNECTION | HEARTBEAT | RECEIVER)
        {
            continue;
        }
        let Some(json) = message.json else { continue };
        let body = wire::body(json)?;
        match (message.namespace, body.kind.as_str()) {
            (CONNECTION, "CLOSE") => return Err(Why::Unreachable),
            (HEARTBEAT, "PING") => Request::Pong.send(&mut writer, pace.answer).await?,
            (HEARTBEAT, "PONG") => pings = 0,
            (RECEIVER, "RECEIVER_STATUS") => {
                let number = body.request_id.ok_or(Why::Odd)?;
                if number != 0 && (questions == 0 || number != id) {
                    continue;
                }
                let status = body.facts()?;
                let power = power(status);
                facts.send_replace(Some(status));
                known.set(power);
                // A push also retires the open question. Its answer could be older than the push.
                questions = 0;
                ask = if number == 0 {
                    ask.min(after(pace.settle))
                } else {
                    after(pace.ask_after(power))
                };
            }
            _ => (),
        }
    }
}

#[cfg(test)]
mod tests;
