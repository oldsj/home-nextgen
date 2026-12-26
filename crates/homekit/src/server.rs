//! What all connections share, and the loop that lets them in.

use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use tokio::{
    net::TcpListener,
    sync::{Semaphore, watch},
    task::{AbortHandle, JoinSet},
    time::sleep,
};

use crate::{
    Devices, State,
    accessory::{Database, Place},
    announce::{Announce, Announcement},
    connection::Connection,
    pairing::Access,
};

/// What a stranger on the network can't exceed.
#[derive(Clone)]
pub(crate) struct Limits {
    /// To send a whole request, or to take in a whole answer.
    pub(crate) request: Duration,
    /// To pass pair-verify.
    pub(crate) verify: Duration,
    /// To finish pair-setup, where someone may be typing the code.
    pub(crate) setup: Duration,
    /// Between two steps of pair-setup, whose arithmetic is heavy for a small computer.
    pub(crate) pace: Duration,
    /// Before a request of a stranger, and only one of them waits at a time. So all of them together get at most
    /// 100 answers a second, each of which can cost the arithmetic of pair-verify.
    pub(crate) turn: Duration,
    /// For a device to answer. Apple Home gives up after about 10 seconds.
    pub(crate) device: Duration,
    /// From the promise of a timed write to the write, however long the controller asks for. They ask for
    /// a few seconds.
    pub(crate) timed_write: Duration,
    /// Connections that didn't pass pair-verify yet. One more pushes out the oldest.
    pub(crate) strangers: usize,
    pub(crate) sessions: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            request: Duration::from_secs(10),
            verify: Duration::from_secs(30),
            setup: Duration::from_secs(180),
            pace: Duration::from_millis(500),
            turn: Duration::from_millis(10),
            device: Duration::from_secs(5),
            timed_write: Duration::from_secs(60),
            strangers: 16,
            sessions: 64,
        }
    }
}

pub(crate) struct Shared<D> {
    pub(crate) devices: D,
    pub(crate) database: Database,
    pub(crate) access: Access,
    pub(crate) news: News,
    pub(crate) limits: Limits,
    pub(crate) seats: Arc<Semaphore>,
    pub(crate) announcement: Announcement,
    pub(crate) announcer: Option<Box<dyn Announce>>,
    strangers: Mutex<VecDeque<Stranger>>,
    turn: Semaphore,
}

/// A connection that didn't pass pair-verify yet.
struct Stranger {
    id: u64,
    from: IpAddr,
    /// It has the turn to set the bridge up, so it isn't pushed out.
    setting_up: bool,
    task: AbortHandle,
}

impl<D> Shared<D> {
    pub(crate) fn new(
        devices: D,
        database: Database,
        access: Access,
        limits: Limits,
        announcement: Announcement,
        announcer: Option<Box<dyn Announce>>,
    ) -> Self {
        let seats = Arc::new(Semaphore::new(limits.sessions));
        let (news, strangers) = (News::default(), Mutex::default());
        Self {
            devices,
            database,
            access,
            news,
            limits,
            seats,
            announcement,
            announcer,
            strangers,
            turn: Semaphore::new(1),
        }
    }

    /// Strangers take turns, first come, first served, so a flood of requests costs little and holds up a real
    /// controller for a fraction of a second.
    pub(crate) async fn wait_for_turn(&self) {
        let _turn = self.turn.acquire().await;
        sleep(self.limits.turn).await;
    }

    fn strangers(&self) -> MutexGuard<'_, VecDeque<Stranger>> {
        self.strangers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// It has a session, or it ended.
    pub(crate) fn no_stranger(&self, connection: u64) {
        self.strangers()
            .retain(|stranger| stranger.id != connection);
    }

    pub(crate) fn setting_up(&self, connection: u64, now: bool) {
        let mut strangers = self.strangers();
        if let Some(stranger) = strangers
            .iter_mut()
            .find(|stranger| stranger.id == connection)
        {
            stranger.setting_up = now;
        }
    }

    /// Starts a new connection, and makes room for it first. Whoever really wants something is done in a
    /// moment, so the oldest goes. It is one of the address that has the most, or a single computer that
    /// connects again and again would push out everyone else.
    pub(crate) fn welcome(&self, id: u64, from: IpAddr, start: impl FnOnce() -> AbortHandle) {
        let mut strangers = self.strangers();
        strangers.retain(|stranger| !stranger.task.is_finished());
        if strangers.len() >= self.limits.strangers {
            let may_go = || strangers.iter().filter(|stranger| !stranger.setting_up);
            let same = |stranger: &Stranger| may_go().filter(|it| it.from == stranger.from).count();
            // Of several with the most, this gives the last one, so the oldest must come last.
            let oldest = may_go().rev().max_by_key(|stranger| same(stranger));
            if let Some(id) = oldest.map(|stranger| stranger.id)
                && let Some(at) = strangers.iter().position(|stranger| stranger.id == id)
                && let Some(oldest) = strangers.remove(at)
            {
                oldest.task.abort();
            }
        }
        let task = start();
        strangers.push_back(Stranger {
            id,
            from,
            setting_up: false,
            task,
        });
    }

    pub(crate) fn announce(&self) {
        if let Some(announcer) = &self.announcer {
            let paired = self.access.store().paired(); // and let go of it: the announcer may ask too
            announcer.announce(&Announcement {
                paired,
                ..self.announcement.clone()
            });
        }
    }

    /// Every connection checks whether its controller is still one.
    pub(crate) fn pairings_changed(&self) {
        self.news.wake();
        self.announce();
    }
}

/// The last change of everything that changed. A slow connection gets the newest value, never a long queue.
#[derive(Default)]
pub(crate) struct News {
    latest: Mutex<HashMap<Place, (u64, State)>>,
    count: watch::Sender<u64>,
}

impl News {
    pub(crate) fn tell(&self, place: Place, state: State) {
        self.count.send_modify(|count| {
            *count += 1;
            self.latest().insert(place, (*count, state));
        });
    }

    fn wake(&self) {
        self.count.send_modify(|count| *count += 1);
    }

    pub(crate) fn latest(&self) -> MutexGuard<'_, HashMap<Place, (u64, State)>> {
        self.latest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn follow(&self) -> watch::Receiver<u64> {
        self.count.subscribe()
    }

    pub(crate) fn count(&self) -> u64 {
        *self.count.borrow()
    }
}

/// Runs until it is aborted, and takes every connection with it.
pub(crate) async fn accept<D: Devices>(shared: Arc<Shared<D>>, listener: TcpListener) {
    let mut connections = JoinSet::new();
    let mut last = 0;
    loop {
        let (stream, from) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    // Out of file handles, for example. It passes, so don't spin and don't stop.
                    log::warn!("can't accept a HomeKit connection: {error}");
                    sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            Some(ended) = connections.join_next() => {
                if ended.is_err_and(|error| error.is_panic()) {
                    log::error!("a bug ended a HomeKit connection");
                }
                continue;
            }
        };
        last += 1;
        let connection = Connection::new(Arc::clone(&shared), stream, last);
        shared.welcome(last, from.ip(), || connections.spawn(connection.run()));
    }
}
