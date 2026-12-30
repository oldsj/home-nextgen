//! What is promised about a PIN that somebody types, for people to read. First what the words mean, then the promises, one
//! `spec fn` each.
//!
//! Everything here looks only at the history: what happened, when, and what the guard said to it. Nothing looks into the guard.
//! So the promises would mean the same for one that is written in another way. Nothing here is in the program.
//!
//! Each promise but the last is about the last moment of a history. [`Guard::step`](crate::Guard::step) keeps them all at every
//! step, so they hold for every moment. `docs/design.md` has them in plain words, with the same numbers.
use vstd::prelude::*;

use crate::words::{Answer, Event, Saved};
#[cfg(verus_keep_ghost)]
use crate::words::{FIRST_PAUSE, LONGEST_PAUSE, SCREENS, TICKET_LASTS, TRIES, Ticket, Tries, Want};

verus! {

/// One event, when the guard heard of it, and what it said.
pub ghost struct Moment {
    pub now: u64,
    pub event: Event,
    pub answer: Answer,
}

/// Everything that happened since the service started. Moment 0 is the start itself: a `Forget`.
pub ghost struct History {
    /// What was saved before.
    pub start: Saved,
    pub moments: Seq<Moment>,
}

// ---------------------------------------------------------------------------------------------------------------------------
// The words: time
// ---------------------------------------------------------------------------------------------------------------------------
impl History {
    /// The number of the last moment.
    pub open spec fn end(self) -> int {
        self.moments.len() - 1
    }

    pub open spec fn last(self) -> Moment {
        self.moments[self.end()]
    }

    pub open spec fn now(self) -> int {
        self.last().now as int
    }

    /// The history as it was right after moment `n`.
    pub open spec fn until(self, n: int) -> History {
        History { start: self.start, moments: self.moments.take(n + 1) }
    }

    /// The history without its last moment.
    pub open spec fn before(self) -> History {
        self.until(self.end() - 1)
    }

    /// At moment `n`, nobody knows how much time has passed since the one before: a sleep, a clock that was set back, or the
    /// start.
    pub open spec fn breaks(self, n: int) -> bool {
        self.moments[n].event is Forget || 0 < n && self.moments[n].now < self.moments[n - 1].now
    }

    /// The time from the moment before the last to the last. When nobody knows it, it counts as none.
    pub open spec fn just_passed(self) -> int {
        if self.end() <= 0 || self.breaks(self.end()) {
            0
        } else {
            self.now() - self.before().now()
        }
    }

    /// Moment `n` was before the last one, and nothing broke since, so it is known how long ago it was: this long at most.
    pub open spec fn was_within(self, n: int, time: u64) -> bool {
        &&& 0 <= n < self.end() && self.now() - self.moments[n].now <= time
        &&& forall|k: int| n < k <= self.end() ==> !#[trigger] self.breaks(k)
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// The words: wrong PINs and pauses, first for the whole house, then for one screen
// ---------------------------------------------------------------------------------------------------------------------------
impl History {
    /// How many PINs in a row were wrong, from all screens together, and before the start too. Each counts as wrong from the moment
    /// that somebody may look at it. Only a right one starts the count over, whatever it was for.
    pub open spec fn wrong(self) -> int
        decreases self.moments.len(),
    {
        if self.moments.len() == 0 {
            self.start.wrong as int
        } else {
            match self.last().answer {
                Answer::Look => self.before().wrong() + 1,
                Answer::Unlock(_) | Answer::OpenGarage(_) | Answer::AlarmOff(_) | Answer::Pass(_) => 0,
                _ => self.before().wrong(),
            }
        }
    }

    /// How much time has passed since the last one. A sleep, a clock that was set back and a restart add nothing to it.
    pub open spec fn waited(self) -> int
        decreases self.moments.len(),
    {
        if self.moments.len() == 0 {
            self.start.waited as int
        } else if self.last().answer is Look {
            0
        } else {
            self.before().waited() + self.just_passed()
        }
    }

    /// When the last moment comes, and the guard hasn't said anything yet: for how much longer nobody looks at a PIN. 0: there is no
    /// pause.
    pub open spec fn pause_left(self) -> int {
        left(self.before().wrong(), self.before().waited() + self.just_passed())
    }

    /// The same right after the guard said it.
    pub open spec fn pause_left_after(self) -> int {
        left(self.wrong(), self.waited())
    }

    /// The last moment is about this screen: it asked for a ticket, a PIN came in from it, or somebody has looked at that PIN.
    pub open spec fn is_about(self, screen: usize) -> bool {
        match self.last().event {
            Event::Ask(ticket) => ticket.screen == screen,
            Event::Try(ticket) => ticket.screen == screen,
            Event::Looked { ticket, right } => ticket.screen == screen,
            Event::Tick | Event::Forget => false,
        }
    }

    /// How many PINs in a row from this screen were wrong, and before the start too. Only a right one from this same screen starts
    /// the count over. Whatever comes from another screen changes nothing.
    pub open spec fn own_wrong(self, screen: usize) -> int
        decreases self.moments.len(),
    {
        if self.moments.len() == 0 {
            self.start.screens[screen as int].wrong as int
        } else if !self.is_about(screen) {
            self.before().own_wrong(screen)
        } else {
            match self.last().answer {
                Answer::Look => self.before().own_wrong(screen) + 1,
                Answer::Unlock(_) | Answer::OpenGarage(_) | Answer::AlarmOff(_) | Answer::Pass(_) => 0,
                _ => self.before().own_wrong(screen),
            }
        }
    }

    /// How much time has passed since the last one from this screen. A sleep, a clock that was set back and a restart add nothing to
    /// it.
    pub open spec fn own_waited(self, screen: usize) -> int
        decreases self.moments.len(),
    {
        if self.moments.len() == 0 {
            self.start.screens[screen as int].waited as int
        } else if self.is_about(screen) && self.last().answer is Look {
            0
        } else {
            self.before().own_waited(screen) + self.just_passed()
        }
    }

    /// When the last moment comes: how much is left of this screen's own pause.
    pub open spec fn own_pause_left(self, screen: usize) -> int {
        left(self.before().own_wrong(screen), self.before().own_waited(screen) + self.just_passed())
    }

    /// The same right after the guard said something.
    pub open spec fn own_pause_left_after(self, screen: usize) -> int {
        left(self.own_wrong(screen), self.own_waited(screen))
    }

    /// When the last moment comes: for how much longer nobody looks at a PIN from this screen. That is the longer one of the house's
    /// pause and its own.
    pub open spec fn pause_left_for(self, screen: usize) -> int {
        longer(screen, self.pause_left(), self.own_pause_left(screen))
    }

    /// The same right after the guard said something.
    pub open spec fn pause_left_for_after(self, screen: usize) -> int {
        longer(screen, self.pause_left_after(), self.own_pause_left_after(screen))
    }
}

/// The longer one of the house's pause and this screen's own. A number that is no screen's has only the house's.
pub open spec fn longer(screen: usize, house: int, own: int) -> int {
    if screen < SCREENS && own > house {
        own
    } else {
        house
    }
}

/// How much is left of the pause after this many wrong ones in a row, when so much time has passed since the last.
///
/// The count ends at `u32::MAX`. After those four billion there is a pause for good.
pub open spec fn left(wrong: int, waited: int) -> int {
    if wrong >= u32::MAX {
        LONGEST_PAUSE as int
    } else if wrong % TRIES as int == 0 && waited < pause(wrong / TRIES as int) {
        pause(wrong / TRIES as int) - waited
    } else {
        0
    }
}

/// How long the pause is after the first five wrong ones in a row, after the second five, and so on. Each is twice as long as the
/// one before, but never longer than the longest. After none there is none.
pub open spec fn pause(number: int) -> int
    decreases number,
{
    if number <= 0 {
        0
    } else if number == 1 {
        FIRST_PAUSE as int
    } else if 2 * pause(number - 1) <= LONGEST_PAUSE {
        2 * pause(number - 1)
    } else {
        LONGEST_PAUSE as int
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// The words: tickets
// ---------------------------------------------------------------------------------------------------------------------------
impl History {
    /// Moment `n` gave out this ticket, to its screen and for what it wants.
    pub open spec fn gave(self, n: int, ticket: Ticket) -> bool {
        0 <= n <= self.end() && self.moments[n].event == Event::Ask(ticket) && self.moments[n].answer is Good
    }

    /// At moment `n`, a PIN came in with this ticket, and somebody may look at it.
    pub open spec fn looked(self, n: int, ticket: Ticket) -> bool {
        0 <= n <= self.end() && self.moments[n].event == Event::Try(ticket) && self.moments[n].answer is Look
    }

    /// Moment `n` used up the ticket that this screen had, or gave it a newer one.
    pub open spec fn ends_ticket(self, n: int, screen: usize) -> bool {
        match self.moments[n].event {
            Event::Ask(ticket) => ticket.screen == screen && self.moments[n].answer is Good,
            Event::Try(ticket) => ticket.screen == screen && self.moments[n].answer is Look,
            _ => false,
        }
    }

    /// When the last moment comes, this ticket is good. It was given out at moment `g`, not too long ago, and since then it wasn't
    /// used, and its screen got no newer one.
    pub open spec fn is_good(self, g: int, ticket: Ticket) -> bool {
        &&& self.gave(g, ticket) && self.was_within(g, TICKET_LASTS)
        &&& forall|n: int| g < n < self.end() ==> !#[trigger] self.ends_ticket(n, ticket.screen)
    }

    /// When the last moment comes, somebody is looking at the PIN that came with this ticket at moment `l`. The ticket was good
    /// then, and it would still be now. Since then nobody began to look at another one, and nobody said how this one is.
    pub open spec fn is_looking(self, g: int, l: int, ticket: Ticket) -> bool {
        &&& g < l < self.end() && self.looked(l, ticket) && self.until(l).is_good(g, ticket)
        &&& self.was_within(g, TICKET_LASTS)
        &&& forall|n: int| l < n < self.end() ==> !#[trigger] self.ends_look(n)
    }

    /// Moment `n` is the end of looking at a PIN, whichever that was: somebody said how it is, or began to look at another one.
    pub open spec fn ends_look(self, n: int) -> bool {
        self.moments[n].answer is Look || self.moments[n].answer is Wrong || self.was_right(n)
    }

    /// At moment `n`, a PIN turned out to be right, and gave what its ticket was for.
    pub open spec fn was_right(self, n: int) -> bool {
        ||| self.moments[n].answer is Unlock
        ||| self.moments[n].answer is OpenGarage
        ||| self.moments[n].answer is AlarmOff
        ||| self.moments[n].answer is Pass
    }

    /// When the last moment comes, somebody is looking at some PIN.
    pub open spec fn is_busy(self) -> bool {
        exists|g: int, l: int, ticket: Ticket| #[trigger] self.is_looking(g, l, ticket)
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// The promises
// ---------------------------------------------------------------------------------------------------------------------------
impl History {
    /// 1. An unlock comes only from a right PIN, with a ticket that was given out to this screen and for this device not more than
    /// 30 seconds ago. And once for each time that a ticket is given out.
    ///
    /// The same goes for opening a garage door, for turning an alarm off, and for a pass: only with a ticket for that, and for this
    /// same device or purpose. So no ticket for one of the four ever gives another.
    pub open spec fn gives_only_what_the_ticket_was_for(self) -> bool {
        &&& self.last().answer matches Answer::Unlock(unlock) ==> {
            &&& unlock.was_for().want is Unlock
            &&& self.last().event == Event::Looked { ticket: unlock.was_for(), right: true }
            &&& exists|g: int, l: int| #[trigger] self.is_looking(g, l, unlock.was_for()) && self.gave_nothing_yet(g)
        }
        &&& self.last().answer matches Answer::OpenGarage(open) ==> {
            &&& open.was_for().want is OpenGarage
            &&& self.last().event == Event::Looked { ticket: open.was_for(), right: true }
            &&& exists|g: int, l: int| #[trigger] self.is_looking(g, l, open.was_for()) && self.gave_nothing_yet(g)
        }
        &&& self.last().answer matches Answer::AlarmOff(off) ==> {
            &&& off.was_for().want is AlarmOff
            &&& self.last().event == Event::Looked { ticket: off.was_for(), right: true }
            &&& exists|g: int, l: int| #[trigger] self.is_looking(g, l, off.was_for()) && self.gave_nothing_yet(g)
        }
        &&& self.last().answer matches Answer::Pass(pass) ==> {
            &&& pass.was_for().want is Pass
            &&& self.last().event == Event::Looked { ticket: pass.was_for(), right: true }
            &&& exists|g: int, l: int| #[trigger] self.is_looking(g, l, pass.was_for()) && self.gave_nothing_yet(g)
        }
    }

    /// Nothing before this came from the ticket that moment `g` gave out: whatever it was for, it gives that once.
    pub open spec fn gave_nothing_yet(self, g: int) -> bool {
        forall|n: int, l: int, ticket: Ticket|
            0 <= n < self.end() && #[trigger] self.until(n).is_looking(g, l, ticket) ==> !self.was_right(n)
    }

    /// 2. After every fifth wrong PIN in a row, all screens together, there is a pause before anybody looks at the next. It is at
    /// least 15 minutes, then twice as long each time, up to a day. Only a right PIN starts the count over.
    ///
    /// And after every fifth in a row from one screen, there is such a pause before anybody looks at the next from that screen. Only
    /// a right PIN from that same screen starts its own count over.
    pub open spec fn five_and_then_a_pause(self) -> bool {
        self.last().answer is Look ==> {
            &&& self.pause_left() == 0
            &&& self.last().event matches Event::Try(ticket) && ticket.screen < SCREENS && self.own_pause_left(ticket.screen) == 0
        }
    }

    /// 3. In a pause, nobody gets a ticket and no PIN is looked at, not even a right one. In the house's pause that goes for all
    /// screens, and in a screen's own pause for that screen. The answer only says how long the longer one of the two still is. It
    /// can't say whether the PIN was right: [`Event::Try`] doesn't tell the guard, because nobody knows. When there is no pause,
    /// nobody hears of one.
    pub open spec fn a_pause_tells_nothing(self) -> bool {
        match self.last().event {
            Event::Ask(ticket) => self.only_says_how_long(ticket.screen),
            Event::Try(ticket) => self.only_says_how_long(ticket.screen),
            _ => !(self.last().answer is Paused),
        }
    }

    /// If there is a pause for this screen, the last answer says how long it still is, and otherwise it doesn't speak of one.
    pub open spec fn only_says_how_long(self, screen: usize) -> bool {
        if self.pause_left_for(screen) > 0 {
            self.last().answer matches Answer::Paused { left } && left == self.pause_left_for(screen)
        } else {
            !(self.last().answer is Paused)
        }
    }

    /// 4. A sleep, or a clock that was set back, gives no new tries and makes no pause shorter, for the house and for each screen. No
    /// ticket from before it is good any more, and a PIN that somebody was looking at gives nothing.
    pub open spec fn a_sleep_wins_nothing(self) -> bool {
        self.breaks(self.end()) ==> {
            &&& self.wrong() == self.before().wrong()
            &&& 0 < self.end() ==> self.pause_left_after() == self.before().pause_left_after()
            &&& forall|screen: usize| screen < SCREENS ==> #[trigger] self.own_wrong(screen) == self.before().own_wrong(screen)
            &&& 0 < self.end() ==> forall|screen: usize|
                screen < SCREENS ==> #[trigger] self.own_pause_left_after(screen) == self.before().own_pause_left_after(screen)
            &&& forall|g: int, ticket: Ticket| !#[trigger] self.is_good(g, ticket)
            &&& !self.is_busy()
        }
    }

    /// 5. Before anybody looks at a PIN, what has to be saved already counts it as a wrong one, for the house and for its screen. And
    /// nothing of the next pause is over.
    pub open spec fn a_try_counts_first(self) -> bool {
        self.last().answer is Look ==> forall|saved: Saved| #[trigger]
            self.is_to_save(saved) ==> {
                &&& saved.wrong == self.before().wrong() + 1 && saved.waited == 0
                &&& self.last().event matches Event::Try(ticket) && ticket.screen < SCREENS && {
                    let own = saved.screens[ticket.screen as int];
                    own.wrong == self.before().own_wrong(ticket.screen) + 1 && own.waited == 0
                }
            }
    }

    /// This is what has to be saved now. [`Guard::to_save`](crate::Guard::to_save) always gives it. (The time stops at `u64::MAX`,
    /// after 584 years.)
    pub open spec fn is_to_save(self, saved: Saved) -> bool {
        &&& self.is_to_save_for_the_house(saved)
        &&& forall|screen: usize| screen < SCREENS ==> self.is_to_save_for(screen, #[trigger] saved.screens[screen as int])
    }

    /// Of that, the part about all screens together.
    pub open spec fn is_to_save_for_the_house(self, saved: Saved) -> bool {
        saved.wrong == self.wrong() && (saved.waited == self.waited() || self.waited() > saved.waited && saved.waited == u64::MAX)
    }

    /// And the part about this screen alone.
    pub open spec fn is_to_save_for(self, screen: usize, own: Tries) -> bool {
        &&& own.wrong == self.own_wrong(screen)
        &&& own.waited == self.own_waited(screen) || self.own_waited(screen) > own.waited && own.waited == u64::MAX
    }

    /// 6. Every answer is true, and nobody is refused without a reason. When there is no pause, neither the house's nor its own, a
    /// screen gets its ticket. When nobody is looking at another PIN either, one with a good ticket is looked at. And when that is
    /// done in time, a right one does give what its ticket was for. Doing nothing would keep the promises before this one.
    pub open spec fn every_answer_is_true(self) -> bool {
        let answer = self.last().answer;
        match self.last().event {
            Event::Tick | Event::Forget => answer is Nothing,
            Event::Ask(ticket) => self.pause_left_for(ticket.screen) == 0 ==> if ticket.screen < SCREENS {
                answer is Good
            } else {
                answer is NoTicket
            },
            Event::Try(ticket) => self.pause_left_for(ticket.screen) == 0 ==> if self.is_busy() {
                answer is Busy
            } else if exists|g: int| #[trigger] self.is_good(g, ticket) {
                answer is Look
            } else {
                answer is NoTicket
            },
            Event::Looked { ticket, right } => if exists|g: int, l: int| #[trigger] self.is_looking(g, l, ticket) {
                if right {
                    // It says how many wrong ones came before it. The count has this one in it already.
                    match ticket.want {
                        Want::Unlock { device } => answer matches Answer::Unlock(unlock) && unlock.was_for() == ticket
                            && unlock.came_after() == self.before().wrong() - 1,
                        Want::OpenGarage { device } => answer matches Answer::OpenGarage(open) && open.was_for() == ticket
                            && open.came_after() == self.before().wrong() - 1,
                        Want::AlarmOff { device } => answer matches Answer::AlarmOff(off) && off.was_for() == ticket
                            && off.came_after() == self.before().wrong() - 1,
                        Want::Pass(purpose) => answer matches Answer::Pass(pass) && pass.was_for() == ticket
                            && pass.came_after() == self.before().wrong() - 1,
                    }
                } else {
                    // Until the next pause, whichever of the two comes first.
                    answer matches Answer::Wrong { tries_left } && tries_left == fewer(
                        crate::history::tries_left(self.wrong()),
                        crate::history::tries_left(self.own_wrong(ticket.screen)),
                    )
                }
            } else {
                answer is NoTicket
            },
        }
    }

    pub open spec fn keeps_every_promise(self) -> bool {
        &&& self.gives_only_what_the_ticket_was_for()
        &&& self.five_and_then_a_pause()
        &&& self.a_pause_tells_nothing()
        &&& self.a_sleep_wins_nothing()
        &&& self.a_try_counts_first()
        &&& self.every_answer_is_true()
    }

    /// 7. A restart gives no new tries and makes no pause shorter either. This one is about two histories: the service ended at any
    /// moment of this one, `next` is what happened after the restart, and [`Guard::start`](crate::Guard::start) keeps it. It asks one
    /// thing of whoever saves: see `may_be_followed_by`.
    ///
    /// The same goes for each screen, also when it has another number after the restart. That asks one more thing of whoever saves:
    /// see `goes_on_as`.
    pub open spec fn a_restart_wins_nothing(self, next: History) -> bool {
        &&& forall|n: int| #[trigger]
            self.may_be_followed_by(next, n) ==> {
                let start = next.until(0);
                &&& start.wrong() >= self.wrong()
                &&& start.wrong() == self.wrong() ==> start.pause_left_after() >= self.pause_left_after()
            }
        &&& forall|n: int, screen: usize, number: usize| #[trigger]
            self.goes_on_as(next, n, screen, number) ==> {
                let start = next.until(0);
                &&& start.own_wrong(number) >= self.own_wrong(screen)
                &&& start.own_wrong(number) == self.own_wrong(screen) ==> start.own_pause_left_after(number)
                    >= self.own_pause_left_after(screen)
            }
    }

    /// The next start gets what was to be saved at moment `n`. That can be a while ago, but nobody looked at a PIN after it. And the
    /// time in it may be shorter, such as in whole seconds.
    ///
    /// When the service ends before it saved what a `Look` asks for, nobody looked. Then its history ends before that moment.
    pub open spec fn may_be_followed_by(self, next: History, n: int) -> bool {
        &&& 0 <= n <= self.end() && next.end() >= 0
        &&& exists|saved: Saved| #[trigger]
            self.until(n).is_to_save_for_the_house(saved) && next.start.wrong == saved.wrong && next.start.waited <= saved.waited
        &&& forall|l: int| n < l <= self.end() ==> !(#[trigger] self.moments[l].answer is Look)
    }

    /// The same for one screen. After the restart it has this `number`, and gets what was to be saved about it at moment `n`. Nobody
    /// looked at a PIN after that, or at least at none from this screen.
    pub open spec fn goes_on_as(self, next: History, n: int, screen: usize, number: usize) -> bool {
        &&& 0 <= n <= self.end() && next.end() >= 0 && screen < SCREENS && number < SCREENS
        &&& exists|own: Tries| #[trigger]
            self.until(n).is_to_save_for(screen, own) && next.start.screens[number as int].wrong == own.wrong
                && next.start.screens[number as int].waited <= own.waited
        &&& forall|l: int| n < l <= self.end() ==> !(#[trigger] self.moments[l].answer is Look && self.until(l).is_about(screen))
    }
}

pub open spec fn fewer(a: int, b: int) -> int {
    if a < b {
        a
    } else {
        b
    }
}

/// How many more wrong ones there can be before the next pause. 0: it begins now.
pub open spec fn tries_left(wrong: int) -> int {
    if wrong % TRIES as int == 0 {
        0
    } else {
        TRIES - wrong % TRIES as int
    }
}

} // verus!
