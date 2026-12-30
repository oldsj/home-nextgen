//! Passes: what a parent's PIN opens that isn't a device. A screen gets one, and the agent asks whether it is good.
//!
//! How long one is good is decided in [`rules::passes`]. Here they are only in memory, and only their hashes.

use std::mem::replace;
use std::sync::Arc;
use std::time::Duration;

use rules::Permission;
use rules::passes::Purpose;
use rules::pins::{Answer, Want};
use tokio::sync::Semaphore;

use super::{PinError, Pins, Ticket, away, off};
use crate::hub::{Front, SendError};
use crate::keys::{KeyHash, new_pass};
use crate::log;
use crate::pins::{Parent, Pin};

/// So many checks may wait for the file at a time. A program asks for them, and when another one keeps the file
/// locked, they must not take every connection of the API.
const CHECKS_WAIT: usize = 4;

/// What the house keeps of a pass.
pub(super) struct Kept {
    hash: KeyHash,
    /// Whose PIN gave it. Nobody who asks hears that.
    parent: Parent,
}

/// The checks that go on.
pub(super) struct Checks {
    places: Arc<Semaphore>,
    /// The file isn't right, and the log has said so.
    off: bool,
}

impl Default for Checks {
    fn default() -> Self {
        Self {
            places: Arc::new(Semaphore::new(CHECKS_WAIT)),
            off: false,
        }
    }
}

/// The PIN was right. It has no `Debug`, so that the pass can't get into a log by mistake.
pub struct NewPass {
    /// For the screen, which shows it to the agent. Nobody can guess it, and the house doesn't keep it.
    pub pass: String,
    /// How long it is good, when nobody asks about it.
    pub lasts: Duration,
    /// How many PINs were wrong since the last right one, from all screens together.
    pub wrong_tries: u32,
}

impl Front {
    /// A ticket for one PIN for a pass for this.
    ///
    /// # Errors
    /// When the caller may not have one, or nobody can now.
    pub async fn pass_ticket(&self, purpose: Purpose) -> Result<Ticket, PinError> {
        self.ticket_for(Want::Pass(purpose)).await
    }

    /// Looks at a PIN, and gives this screen a pass when it is a parent's. That ends the one that it had for the
    /// same.
    ///
    /// Whoever drops the future before anybody has looked has made a wrong try.
    ///
    /// # Errors
    /// When the PIN isn't right, or nobody looked at it.
    pub async fn pass_with_pin(
        &self,
        purpose: Purpose,
        ticket: Ticket,
        pin: Pin,
    ) -> Result<NewPass, PinError> {
        let want = Want::Pass(purpose);
        // Before it counts as a try.
        let pass = new_pass().map_err(|why| off(&why.to_string()))?;
        let hash = KeyHash::of(&pass);
        let (look, ()) = self.begin(want, ticket, |_, _| ())?;
        let gives = look.end(pin, |core, now, said, parent| {
            match (said, &mut core.pins) {
                (Answer::Pass { earned, wrong }, Some(pins)) => {
                    self.is_right(format_args!("{want}"), &parent, wrong);
                    Ok((pins.passes.give(now, earned, Kept { hash, parent }), wrong))
                }
                (other, _) => Err(other),
            }
        });
        let (lasts, wrong_tries) = gives.await?;
        Ok(NewPass {
            pass,
            lasts,
            wrong_tries,
        })
    }

    /// Whether this pass, which this screen shows, is good for this, and for how much longer. When it isn't, nobody hears
    /// why, and nothing happens to it.
    ///
    /// # Errors
    /// When it isn't, the caller may not ask, too many ask at the same time, or the file with the PINs isn't right.
    pub async fn check_pass(
        &self,
        purpose: Purpose,
        screen: &str,
        pass: &str,
    ) -> Result<Duration, PinError> {
        self.may_or_nothing(Permission::CheckPasses)?;
        let hash = KeyHash::of(pass);
        let (file, places) = self
            .with_pins(|pins, _| (Arc::clone(&pins.file), Arc::clone(&pins.checks.places)))
            .ok_or(PinError::Off)?;
        let place = places.try_acquire_owned().map_err(|_| PinError::Busy)?;
        let parents = away(move || {
            // Until this thread is done, also when nobody waits for it any more.
            let _place = place;
            file.parents()
        });
        let parents = match parents.await {
            Ok(parents) => parents,
            Err(why) => {
                // Checks come all the time, so only the first one tells.
                if self.with_pins(|pins, _| replace(&mut pins.checks.off, true)) == Some(false) {
                    log(format_args!("pins: no pass is good: {why}"));
                }
                return Err(PinError::Off);
            }
        };
        let left = self.with_pins(|pins, now| {
            pins.checks.off = false;
            pins.passes.end_unless(|kept| parents.have(&kept.parent));
            let is_it = |kept: &Kept| kept.hash.matches(&hash).into();
            pins.passes.ask(now, screen, purpose, is_it)
        });
        // Until here, nobody could take a PIN away and hear that it is done.
        drop(parents);
        left.flatten().ok_or(PinError::NoPass)
    }

    /// This screen doesn't need its pass for this any more. Fine too when it has none.
    ///
    /// # Errors
    /// When the caller can't have one.
    pub fn give_back_pass(&self, purpose: Purpose) -> Result<(), SendError> {
        self.may_or_nothing(Permission::PassWithPin(purpose))?;
        self.with_pins(|pins, _| pins.passes.end(self.caller.name(), purpose));
        Ok(())
    }

    fn with_pins<T>(&self, change: impl FnOnce(&mut Pins, Duration) -> T) -> Option<T> {
        self.hub
            .with(|core, now| core.pins.as_mut().map(|pins| change(pins, now)))
    }
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Instant;

    use rules::passes::PURPOSES;
    use tokio::runtime::Builder;

    use super::super::tests::{House, NOTHING_THERE, RIGHT, WRONG, settings};
    use super::*;
    use crate::pins;
    use crate::pins::tests::Folder;

    const CAMERAS: Purpose = Purpose::Cameras;
    const WALL: Purpose = Purpose::Wall;
    const FAMILY: Purpose = Purpose::Family;

    impl House {
        async fn enter_for(
            &self,
            name: &str,
            purpose: Purpose,
            pin: &str,
        ) -> Result<NewPass, PinError> {
            let front = self.front(name);
            let ticket = front.pass_ticket(purpose).await?;
            front
                .pass_with_pin(purpose, ticket, Pin::parse(pin).unwrap())
                .await
        }

        async fn pass(&self, name: &str, purpose: Purpose) -> String {
            self.enter_for(name, purpose, RIGHT)
                .await
                .ok()
                .unwrap()
                .pass
        }

        /// How many checks wait for the file.
        fn waiting(&self) -> usize {
            let core = self.hub.core();
            let places = &core.pins.as_ref().unwrap().checks.places;
            CHECKS_WAIT - places.available_permits()
        }

        /// For how many seconds more it is good, when this screen shows it.
        async fn check(&self, screen: &str, purpose: Purpose, pass: &str) -> Result<u64, PinError> {
            let checked = self.front("agent").check_pass(purpose, screen, pass).await;
            checked.map(|left| left.as_secs())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_pass_is_for_one_thing_and_never_for_a_door() {
        let folder = Folder::new("pass");
        let mut house = House::with_pin(&folder);
        // They have the same tries as a door, and hear of the same wrong ones.
        let wrong = house.enter_for("porch", WALL, WRONG).await.err();
        assert_eq!(wrong, Some(PinError::Wrong { tries_left: 4 }));
        assert_eq!(house.wrong("hall").await, PinError::Wrong { tries_left: 3 });
        let new = house.enter_for("porch", CAMERAS, RIGHT).await.ok().unwrap();
        assert_eq!((new.lasts.as_secs(), new.wrong_tries), (300, 2));
        assert_eq!(house.wrong_so_far(), 0);

        for purpose in [WALL, FAMILY] {
            let checked = house.check("porch", purpose, &new.pass).await;
            assert_eq!(checked, Err(PinError::NoPass));
        }
        assert_eq!(house.check("porch", CAMERAS, &new.pass).await, Ok(300));
        // As a ticket, as a key, and one that nobody gave.
        assert!(Ticket::parse(&new.pass).is_none());
        assert!(house.hub.front_with_key(&new.pass).is_none());
        for pass in ["", "pass_0000", KeyHash::of(&new.pass).to_hex().as_str()] {
            let checked = house.check("porch", CAMERAS, pass).await;
            assert_eq!(checked, Err(PinError::NoPass));
        }

        // A ticket for the one is no ticket for the other, and stays good.
        let hall = house.front("hall");
        let right = || Pin::parse(RIGHT).unwrap();
        let ticket = hall.pass_ticket(FAMILY).await.ok().unwrap();
        let unlocks = house.enter("hall", ticket, RIGHT).await.unwrap();
        assert_eq!(unlocks, Err(PinError::NoTicket));
        let other = hall.pass_with_pin(CAMERAS, ticket, right()).await.err();
        assert_eq!(other, Some(PinError::NoTicket));
        let pass = hall.pass_with_pin(FAMILY, ticket, right()).await;
        let pass = pass.ok().unwrap().pass;
        let ticket = house.ticket("hall").await;
        for purpose in [CAMERAS, FAMILY] {
            let pass = hall.pass_with_pin(purpose, ticket, right()).await.err();
            assert_eq!(pass, Some(PinError::NoTicket));
        }
        assert_eq!((house.wrong_so_far(), house.turned()), (0, None));

        // One for the family is used up by the first good answer, and by no other.
        for screen in ["porch", "no-such-screen", ""] {
            let checked = house.check(screen, FAMILY, &pass).await;
            assert_eq!(checked, Err(PinError::NoPass), "{screen}");
        }
        assert_eq!(house.check("hall", FAMILY, &pass).await, Ok(0));
        let again = house.check("hall", FAMILY, &pass).await;
        assert_eq!(again, Err(PinError::NoPass));
    }

    #[tokio::test(start_paused = true)]
    async fn who_may_not_hears_nothing_about_passes() {
        let folder = Folder::new("pass-rights");
        let house = House::with_pin(&folder);
        let pass = house.pass("hall", FAMILY).await;
        let ticket = house.front("hall").pass_ticket(FAMILY).await.ok().unwrap();
        for (name, may) in [
            ("hall", &[CAMERAS, FAMILY][..]),
            ("porch", &[CAMERAS, WALL]),
            // It may unlock with a PIN, and no more.
            ("wall", &[]),
            ("captain", &[]),
            ("agent", &[]),
            ("guest", &[]),
        ] {
            let front = house.front(name);
            for purpose in PURPOSES.into_iter().filter(|it| !may.contains(it)) {
                let nothing = Some(NOTHING_THERE);
                assert_eq!(front.pass_ticket(purpose).await.err(), nothing, "{name}");
                let pin = Pin::parse(RIGHT).unwrap();
                let entered = front.pass_with_pin(purpose, ticket, pin).await;
                assert_eq!(entered.err(), nothing, "{name}");
                let back = front.give_back_pass(purpose);
                assert_eq!(back, Err(SendError::NoSuchDevice), "{name}");
            }
            if name != "agent" {
                let checked = front.check_pass(FAMILY, "hall", &pass).await;
                assert_eq!(checked.err(), Some(NOTHING_THERE), "{name}");
            }
        }
        assert_eq!(house.wrong_so_far(), 0);
        // And nobody has used it up.
        house.check("hall", FAMILY, &pass).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_pass_ends_early_with_its_screen_its_pin_a_sleep_and_a_restart() {
        let folder = Folder::new("pass-ends");
        let house = House::with_pin(&folder);
        let is_good = async |house: &House, pass: &str| {
            let mut good = false;
            for screen in ["hall", "porch"] {
                match house.check(screen, CAMERAS, pass).await {
                    Ok(_) => good = true,
                    Err(error) => assert_eq!(error, PinError::NoPass),
                }
            }
            good
        };
        // The screen gives it back, and its next one ends the one before.
        let (hall, first) = (
            house.pass("hall", CAMERAS).await,
            house.pass("porch", CAMERAS).await,
        );
        let porch = house.pass("porch", CAMERAS).await;
        assert!(!is_good(&house, &first).await && is_good(&house, &porch).await);
        house.front("porch").give_back_pass(CAMERAS).unwrap();
        assert!(!is_good(&house, &porch).await && is_good(&house, &hall).await);

        // Somebody else's PIN changes nothing. The same one set again is a new one.
        let set = |name: &str, pin: &str| {
            pins::set_with(&settings(&folder), name, pin, 8, 1).unwrap();
        };
        set("noor", "918304");
        assert!(is_good(&house, &hall).await);
        let noor = house.enter_for("porch", CAMERAS, "918304").await;
        let noor = noor.ok().unwrap().pass;
        set("ezra", RIGHT);
        assert!(!is_good(&house, &hall).await && is_good(&house, &noor).await);
        let ezra = house.pass("hall", CAMERAS).await;
        pins::forget(&settings(&folder), "noor").unwrap();
        assert!(!is_good(&house, &noor).await && is_good(&house, &ezra).await);
        // While nobody can tell whose PINs are still good, no pass is.
        folder.allow(0o640);
        assert_eq!(
            house.check("hall", CAMERAS, &ezra).await,
            Err(PinError::Off)
        );
        folder.allow(0o600);
        assert!(is_good(&house, &ezra).await);

        house.hub.core().last.1 -= Duration::from_secs(3600);
        assert!(!is_good(&house, &ezra).await);
        house.seconds(3).await;
        let last = house.pass("hall", CAMERAS).await;
        assert!(is_good(&house, &last).await);
        house.seconds(5 * 60).await;
        assert!(!is_good(&house, &last).await);
        let last = house.pass("hall", CAMERAS).await;
        drop(house);
        let house = House::new(&folder);
        // The old one may still be saving its counts.
        while house.check("hall", CAMERAS, &last).await == Err(PinError::Off) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!is_good(&house, &last).await);
    }

    /// As with an unlock. Otherwise somebody hears that a PIN is gone, and after that the agent hears "good".
    #[tokio::test]
    async fn nobody_can_take_a_pin_away_until_a_check_has_its_answer() {
        let folder = Folder::new("pass-taken");
        let house = House::with_pin(&folder);
        pins::set_with(&settings(&folder), "noor", "918304", 8, 1).unwrap();
        let pass = house.pass("hall", CAMERAS).await;
        let file = pins::tests::hold(&folder);
        let (agent, shown) = (house.front("agent"), pass.clone());
        // On a thread of its own, because it will wait for the house.
        let checks = thread::spawn(move || {
            let runtime = Builder::new_current_thread().enable_time().build();
            let checked = agent.check_pass(CAMERAS, "hall", &shown);
            runtime.unwrap().block_on(checked).is_ok()
        });
        while house.waiting() == 0 {
            thread::sleep(Duration::from_millis(1));
        }
        // Now it gets the file, but not the house.
        let forgets = {
            let _busy = house.hub.core();
            drop(file);
            let began = Instant::now();
            while folder.is_free() {
                assert!(began.elapsed() < Duration::from_secs(2), "it isn't locked");
                thread::sleep(Duration::from_millis(1));
            }
            let settings = settings(&folder);
            let forgets = thread::spawn(move || pins::forget(&settings, "ezra").unwrap());
            thread::sleep(Duration::from_millis(50));
            assert!(!forgets.is_finished());
            forgets
        };
        assert!(checks.join().unwrap());
        forgets.join().unwrap();
        let checked = house.check("hall", CAMERAS, &pass).await;
        assert_eq!(checked, Err(PinError::NoPass));
    }
}
