//! The one way to unlock with a PIN. `history.rs` says what is promised about it.
use vstd::prelude::*;

use crate::history::History;
#[cfg(verus_keep_ghost)]
use crate::history::{Moment, pause};
#[cfg(verus_keep_ghost)]
use crate::proof::stays_the_longest;
use crate::words::{
    Answer, Event, FIRST_PAUSE, LONGEST_PAUSE, SCREENS, Saved, TICKET_LASTS, TRIES, Ticket, Unlock,
};

verus! {

/// Decides which PIN may be looked at, and which one unlocks. There is one for the whole house, so all screens share the tries.
///
/// It can't be copied: a copy would have tries of its own.
pub struct Guard {
    memory: Memory,
}

/// A ticket that was given out, and when.
#[derive(Clone, Copy)]
pub(crate) struct Given {
    pub(crate) ticket: Ticket,
    pub(crate) at: u64,
}

/// What a guard remembers. In the middle of a step it may not make sense yet, so it is apart.
#[derive(Clone, Copy)]
pub(crate) struct Memory {
    pub(crate) now: u64,
    pub(crate) saved: Saved,
    /// The one ticket that each screen can use.
    pub(crate) tickets: [Option<Given>; SCREENS],
    /// The ticket of the PIN that somebody is looking at. It may be too old by now.
    pub(crate) looking: Option<Given>,
    /// Everything that happened, for the proof. It isn't in the program.
    pub(crate) history: Ghost<History>,
}

impl Guard {
    /// Every guard there is: what it remembers agrees with its history, and that keeps every promise. The prover sees to it wherever
    /// one is made or changed.
    #[verifier::type_invariant]
    spec fn is_sound(self) -> bool {
        self.memory.agrees(self.history()) && self.history().keeps_every_promise()
    }

    /// Everything that happened to it.
    pub closed spec fn history(self) -> History {
        self.memory.history@
    }

    /// Goes on with what was saved before.
    pub fn start(saved: Saved, now: u64) -> (new: Self)
        ensures
            new.history() == (History {
                start: saved,
                moments: seq![Moment { now, event: Event::Forget, answer: Answer::Nothing }],
            }),
            new.history().keeps_every_promise(),
            forall|before: History| #[trigger] before.a_restart_wins_nothing(new.history()),
    {
        let memory = Memory {
            now,
            saved,
            tickets: [None; SCREENS],
            looking: None,
            history: Ghost(
                History { start: saved, moments: seq![Moment { now, event: Event::Forget, answer: Answer::Nothing }] },
            ),
        };
        proof {
            memory.starts_sound(saved);
        }
        Guard { memory }
    }

    /// What has to outlive a restart, as it is now. Save it before you look at a PIN. Any other time is a help and no duty: then less
    /// of a pause begins anew.
    pub fn to_save(&self) -> (saved: Saved)
        ensures
            self.history().is_to_save(saved),
    {
        proof {
            use_type_invariant(self);
        }
        self.memory.saved
    }

    /// For how much longer nobody looks at a PIN. 0: there is no pause.
    pub fn pause_left(&self) -> (left: u64)
        ensures
            left == self.history().pause_left_after(),
    {
        proof {
            use_type_invariant(self);
        }
        self.memory.left_now()
    }

    /// Takes one event and says what to do. Nothing else may change a guard.
    pub fn step(&mut self, now: u64, event: Event) -> (answer: Answer)
        ensures
            final(self).history() == (History {
                start: old(self).history().start,
                moments: old(self).history().moments.push(Moment { now, event, answer }),
            }),
            final(self).history().keeps_every_promise(),
    {
        proof {
            use_type_invariant(&*self);
        }
        let mut memory = self.memory;
        let answer = memory.step(now, event);
        self.memory = memory;
        answer
    }
}

impl Memory {
    fn step(&mut self, now: u64, event: Event) -> (answer: Answer)
        requires
            old(self).agrees(old(self).history@),
        ensures
            final(self).agrees(final(self).history@),
            final(self).history@ == (History {
                start: old(self).history@.start,
                moments: old(self).history@.moments.push(Moment { now, event, answer }),
            }),
            final(self).history@.keeps_every_promise(),
    {
        if now < self.now || matches!(event, Event::Forget) {
            // Nobody knows how old the tickets are, or how much of a pause is over.
            self.tickets = [None; SCREENS];
            self.looking = None;
        } else {
            self.saved.waited = self.saved.waited.saturating_add(now - self.now);
        }
        self.now = now;
        let ghost awake = *self;
        let answer = self.answer(event);
        self.history = Ghost(
            History {
                start: old(self).history@.start,
                moments: old(self).history@.moments.push(Moment { now, event, answer }),
            },
        );
        proof {
            old(self).stays_sound(now, event, awake, *self, answer);
        }
        answer
    }

    fn answer(&mut self, event: Event) -> (answer: Answer)
        ensures
            old(self).answers(event, *final(self), answer),
    {
        match event {
            Event::Tick | Event::Forget => Answer::Nothing,
            Event::Ask(ticket) => self.ask(ticket),
            Event::Try(ticket) => self.try_pin(ticket),
            Event::Looked { ticket, right } => self.looked(ticket, right),
        }
    }

    fn ask(&mut self, ticket: Ticket) -> (answer: Answer)
        ensures
            old(self).asks(ticket, *final(self), answer) && final(self).now == old(self).now,
    {
        let left = self.left_now();
        if left > 0 {
            return Answer::Paused { left };
        }
        if ticket.screen >= SCREENS {
            return Answer::NoTicket;
        }
        self.tickets[ticket.screen] = Some(Given { ticket, at: self.now });
        Answer::Good
    }

    /// First the pause, then everything else: in a pause, no answer says anything about a ticket either.
    fn try_pin(&mut self, ticket: Ticket) -> (answer: Answer)
        ensures
            old(self).tries(ticket, *final(self), answer) && final(self).now == old(self).now,
    {
        let left = self.left_now();
        if left > 0 {
            return Answer::Paused { left };
        }
        if let Some(given) = self.looking {
            if self.is_fresh(given) {
                return Answer::Busy;
            }
        }
        if ticket.screen >= SCREENS {
            return Answer::NoTicket;
        }
        if let Some(given) = self.tickets[ticket.screen] {
            if given.ticket.is(ticket) && self.is_fresh(given) {
                self.tickets[ticket.screen] = None;
                self.looking = Some(given);
                // It counts as wrong until somebody says that it is right.
                self.saved = Saved { wrong: self.saved.wrong + 1, waited: 0 };
                return Answer::Look;
            }
        }
        Answer::NoTicket
    }

    fn looked(&mut self, ticket: Ticket, right: bool) -> (answer: Answer)
        ensures
            old(self).hears(ticket, right, *final(self), answer) && final(self).now == old(self).now,
    {
        let Some(given) = self.looking else {
            return Answer::NoTicket;
        };
        if !given.ticket.is(ticket) || !self.is_fresh(given) {
            return Answer::NoTicket;
        }
        self.looking = None;
        if right {
            // Without this one.
            let wrong = self.saved.wrong.saturating_sub(1);
            self.saved.wrong = 0;
            Answer::Unlock(Unlock { ticket, wrong })
        } else {
            Answer::Wrong { tries_left: (TRIES - self.saved.wrong % TRIES) % TRIES }
        }
    }

    fn is_fresh(&self, given: Given) -> (is_fresh: bool)
        ensures
            is_fresh == self.is_fresh_now(given),
    {
        self.now.saturating_sub(given.at) <= TICKET_LASTS
    }

    /// For how much longer nobody looks at a PIN.
    fn left_now(&self) -> (left: u64)
        ensures
            left == self.left(),
    {
        let wrong = self.saved.wrong;
        if wrong == u32::MAX {
            // The count can't go on.
            LONGEST_PAUSE
        } else if wrong % TRIES == 0 {
            length(wrong / TRIES).saturating_sub(self.saved.waited)
        } else {
            0
        }
    }
}

/// How long this pause is: the first, the second and so on. 0: there was none.
fn length(number: u32) -> (length: u64)
    ensures
        length == pause(number as int),
{
    proof {
        reveal_with_fuel(pause, 8);
        if number >= 8 {
            stays_the_longest(number as int);
        }
    }
    match number {
        0 => 0,
        1 => FIRST_PAUSE,
        2 => 2 * FIRST_PAUSE,
        3 => 4 * FIRST_PAUSE,
        4 => 8 * FIRST_PAUSE,
        5 => 16 * FIRST_PAUSE,
        6 => 32 * FIRST_PAUSE,
        7 => 64 * FIRST_PAUSE,
        _ => LONGEST_PAUSE,
    }
}

} // verus!
