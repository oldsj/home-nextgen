//! Why the guard keeps the promises. Nobody has to read this to trust them: the prover does. Nothing here is in the program.
//!
//! First what a step does to the guard's memory, as the code says it too. Then what the memory says about the history (`agrees`),
//! and why a step keeps that so.
use vstd::prelude::*;

use crate::guard::{Given, Memory};
use crate::history::{History, Moment, fewer, left, longer, pause, tries_left};
use crate::words::{
    Answer, Event, LONGEST_PAUSE, SCREENS, Saved, TICKET_LASTS, Ticket, Tries, Unlock,
};

verus! {

// ---------------------------------------------------------------------------------------------------------------------------
// The code again
// ---------------------------------------------------------------------------------------------------------------------------
pub(crate) open spec fn capped(time: int) -> u64 {
    if time <= u64::MAX {
        time as u64
    } else {
        u64::MAX
    }
}

/// So much time passed after `saved`, and nothing else.
pub(crate) open spec fn later(saved: Saved, time: int, new: Saved) -> bool {
    &&& new.wrong == saved.wrong && new.waited == capped(saved.waited + time)
    &&& forall|screen: int| 0 <= screen < SCREENS ==> later_for(saved.screens[screen], time, #[trigger] new.screens[screen])
}

pub(crate) open spec fn later_for(own: Tries, time: int, new: Tries) -> bool {
    new.wrong == own.wrong && new.waited == capped(own.waited + time)
}

impl Memory {
    pub(crate) open spec fn is_fresh_now(self, given: Given) -> bool {
        self.now - given.at <= TICKET_LASTS
    }

    pub(crate) open spec fn left(self, screen: usize) -> int {
        let own = self.saved.screens[screen as int];
        longer(screen, left(self.saved.wrong as int, self.saved.waited as int), left(own.wrong as int, own.waited as int))
    }

    /// The first part of a step: time passed, and nothing else.
    pub(crate) open spec fn wakes(self, now: u64, event: Event, new: Self) -> bool {
        &&& new.now == now
        &&& if now < self.now || event is Forget {
            &&& new.saved == self.saved && new.looking is None
            &&& forall|screen: int| 0 <= screen < SCREENS ==> #[trigger] new.tickets[screen] is None
        } else {
            later(self.saved, now - self.now, new.saved) && new.looking == self.looking && new.tickets == self.tickets
        }
    }

    /// Whoever looks at a PIN, it came from a screen.
    pub(crate) open spec fn looks_from_a_screen(self) -> bool {
        self.looking matches Some(given) ==> given.ticket.screen < SCREENS
    }

    /// Only this screen's own count changed, to this.
    pub(crate) open spec fn has_own(self, screen: usize, own: Tries, new: Self) -> bool {
        new.saved.screens@ == self.saved.screens@.update(screen as int, own)
    }

    /// The second part: the answer, and what it changes.
    pub(crate) open spec fn answers(self, event: Event, new: Self, answer: Answer) -> bool {
        &&& new.now == self.now
        &&& match event {
            Event::Tick | Event::Forget => answer is Nothing && self.stays(new),
            Event::Ask(ticket) => self.asks(ticket, new, answer),
            Event::Try(ticket) => self.tries(ticket, new, answer),
            Event::Looked { ticket, right } => self.hears(ticket, right, new, answer),
        }
    }

    pub(crate) open spec fn stays(self, new: Self) -> bool {
        new.saved == self.saved && new.looking == self.looking && new.tickets == self.tickets
    }

    pub(crate) open spec fn asks(self, ticket: Ticket, new: Self, answer: Answer) -> bool {
        if self.left(ticket.screen) > 0 {
            answer == (Answer::Paused { left: self.left(ticket.screen) as u64 }) && self.stays(new)
        } else if ticket.screen >= SCREENS {
            answer is NoTicket && self.stays(new)
        } else {
            &&& answer is Good && new.saved == self.saved && new.looking == self.looking
            &&& new.tickets@ == self.tickets@.update(ticket.screen as int, Some(Given { ticket, at: self.now }))
        }
    }

    pub(crate) open spec fn has(self, ticket: Ticket) -> bool {
        ticket.screen < SCREENS && (self.tickets[ticket.screen as int] matches Some(given) && given.ticket == ticket
            && self.is_fresh_now(given))
    }

    pub(crate) open spec fn is_busy(self) -> bool {
        self.looking matches Some(given) && self.is_fresh_now(given)
    }

    pub(crate) open spec fn tries(self, ticket: Ticket, new: Self, answer: Answer) -> bool {
        if self.left(ticket.screen) > 0 {
            answer == (Answer::Paused { left: self.left(ticket.screen) as u64 }) && self.stays(new)
        } else if self.is_busy() {
            answer is Busy && self.stays(new)
        } else if !self.has(ticket) {
            answer is NoTicket && self.stays(new)
        } else {
            let own = self.saved.screens[ticket.screen as int];
            &&& answer is Look && new.saved.wrong == self.saved.wrong + 1 && new.saved.waited == 0
            &&& own.wrong < u32::MAX && self.has_own(ticket.screen, Tries { wrong: (own.wrong + 1) as u32, waited: 0 }, new)
            &&& new.looking == self.tickets[ticket.screen as int]
            &&& new.tickets@ == self.tickets@.update(ticket.screen as int, None)
        }
    }

    pub(crate) open spec fn hears(self, ticket: Ticket, right: bool, new: Self, answer: Answer) -> bool {
        if self.is_busy() && self.looking->0.ticket == ticket {
            let own = self.saved.screens[ticket.screen as int];
            &&& new.looking is None && new.tickets == self.tickets && new.saved.waited == self.saved.waited
            &&& if right {
                &&& match answer {
                    Answer::Unlock(unlock) => unlock.was_for() == ticket && (self.saved.wrong > 0 ==> unlock.wrong
                        == self.saved.wrong - 1),
                    Answer::OpenGarage(open) => open.was_for() == ticket && (self.saved.wrong > 0 ==> open.wrong
                        == self.saved.wrong - 1),
                    Answer::AlarmOff(off) => off.was_for() == ticket && (self.saved.wrong > 0 ==> off.wrong
                        == self.saved.wrong - 1),
                    Answer::Pass(pass) => pass.was_for() == ticket && (self.saved.wrong > 0 ==> pass.wrong
                        == self.saved.wrong - 1),
                    _ => false,
                }
                &&& new.saved.wrong == 0 && self.has_own(ticket.screen, Tries { wrong: 0, waited: own.waited }, new)
            } else {
                &&& answer == (Answer::Wrong {
                    tries_left: fewer(tries_left(self.saved.wrong as int), tries_left(own.wrong as int)) as u32,
                })
                &&& new.saved == self.saved
            }
        } else {
            answer is NoTicket && self.stays(new)
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// What is remembered agrees with the history
// ---------------------------------------------------------------------------------------------------------------------------
impl History {
    pub(crate) open spec fn plus(self, moment: Moment) -> History {
        History { start: self.start, moments: self.moments.push(moment) }
    }

    pub(crate) open spec fn is_unbroken_since(self, g: int) -> bool {
        forall|k: int| g < k <= self.end() ==> !#[trigger] self.breaks(k)
    }

    /// The screen still has this ticket after the last moment. It may be too old.
    pub(crate) open spec fn holds(self, g: int, ticket: Ticket) -> bool {
        &&& self.gave(g, ticket) && self.is_unbroken_since(g)
        &&& forall|n: int| g < n <= self.end() ==> !#[trigger] self.ends_ticket(n, ticket.screen)
    }

    /// Somebody still looks at this PIN after the last moment. Its ticket may be too old.
    pub(crate) open spec fn looks_on(self, g: int, l: int, ticket: Ticket) -> bool {
        &&& g < l <= self.end() && self.looked(l, ticket) && self.until(l).is_good(g, ticket)
        &&& self.is_unbroken_since(g)
        &&& forall|n: int| l < n <= self.end() ==> !#[trigger] self.ends_look(n)
    }

    pub(crate) open spec fn has_ticket(self, screen: int, given: Option<Given>) -> bool {
        match given {
            Some(given) => given.ticket.screen == screen && exists|g: int| #[trigger]
                self.holds(g, given.ticket) && self.moments[g].now == given.at,
            None => forall|g: int, ticket: Ticket| ticket.screen == screen ==> !#[trigger] self.holds(g, ticket),
        }
    }

    pub(crate) open spec fn has_look(self, given: Option<Given>) -> bool {
        match given {
            Some(given) => exists|g: int, l: int| #[trigger]
                self.looks_on(g, l, given.ticket) && self.moments[g].now == given.at,
            None => forall|g: int, l: int, ticket: Ticket| !#[trigger] self.looks_on(g, l, ticket),
        }
    }
}

impl Memory {
    pub(crate) open spec fn agrees(self, history: History) -> bool {
        &&& history.moments.len() > 0 && history.now() == self.now
        &&& self.counts(history.wrong(), history.waited())
        &&& forall|screen: usize| screen < SCREENS ==> #[trigger] self.counts_own(screen, history.own_wrong(screen), history.own_waited(screen))
        &&& forall|screen: int| 0 <= screen < SCREENS ==> #[trigger] history.has_ticket(screen, self.tickets[screen])
        &&& forall|g: int, ticket: Ticket| #[trigger] history.holds(g, ticket) ==> ticket.screen < SCREENS
        &&& history.has_look(self.looking) && (self.looking is Some ==> history.wrong() > 0) && self.looks_from_a_screen()
    }

    pub(crate) open spec fn counts(self, wrong: int, waited: int) -> bool {
        self.saved.wrong == wrong && 0 <= waited && self.saved.waited == capped(waited)
    }

    pub(crate) open spec fn counts_own(self, screen: usize, wrong: int, waited: int) -> bool {
        let own = self.saved.screens[screen as int];
        own.wrong == wrong && 0 <= waited && own.waited == capped(waited)
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// One more moment
// ---------------------------------------------------------------------------------------------------------------------------
proof fn earlier_moments_stay(history: History, moment: Moment)
    requires
        history.moments.len() > 0,
    ensures
        ({
            let next = history.plus(moment);
            &&& next.before() == history && next.end() == history.end() + 1 && next.last() == moment
            &&& next.until(next.end()) == next && history.until(history.end()) == history
            &&& forall|n: int| 0 <= n <= history.end() ==> #[trigger] next.until(n) == history.until(n)
            &&& forall|n: int| 0 <= n <= history.end() ==> #[trigger] next.moments[n] == history.moments[n]
            &&& forall|n: int| 0 <= n <= history.end() ==> #[trigger] next.breaks(n) == history.breaks(n)
            &&& forall|n: int| 0 <= n <= history.end() ==> #[trigger] next.ends_look(n) == history.ends_look(n)
            &&& forall|n: int, ticket: Ticket| n <= history.end() ==> #[trigger] next.gave(n, ticket) == history.gave(n, ticket)
            &&& forall|n: int, ticket: Ticket| n <= history.end() ==> #[trigger] next.looked(n, ticket) == history.looked(n, ticket)
            &&& forall|n: int, screen: usize|
                0 <= n <= history.end() ==> #[trigger] next.ends_ticket(n, screen) == history.ends_ticket(n, screen)
        }),
{
    let next = history.plus(moment);
    assert(next.before().moments =~= history.moments);
    assert(next.moments.take(next.end() + 1) =~= next.moments);
    assert(history.moments.take(history.end() + 1) =~= history.moments);
    assert forall|n: int| 0 <= n <= history.end() implies #[trigger] next.until(n) == history.until(n) by {
        assert(next.moments.take(n + 1) =~= history.moments.take(n + 1));
    }
}

/// What a moment makes of the ticket that a screen holds.
proof fn tickets_next(history: History, moment: Moment)
    requires
        history.moments.len() > 0,
    ensures
        ({
            let next = history.plus(moment);
            let end = next.end();
            &&& forall|g: int, ticket: Ticket| #[trigger]
                next.is_good(g, ticket) <==> history.holds(g, ticket) && !next.breaks(end) && moment.now - history.moments[g].now
                    <= TICKET_LASTS
            &&& forall|g: int, ticket: Ticket| #[trigger]
                next.holds(g, ticket) <==> if g == end {
                    next.gave(end, ticket)
                } else {
                    history.holds(g, ticket) && !next.breaks(end) && !next.ends_ticket(end, ticket.screen)
                }
        }),
{
    let next = history.plus(moment);
    let end = next.end();
    earlier_moments_stay(history, moment);
    assert forall|g: int, ticket: Ticket| #[trigger]
        next.is_good(g, ticket) <==> history.holds(g, ticket) && !next.breaks(end) && moment.now - history.moments[g].now
            <= TICKET_LASTS by {
        if next.is_good(g, ticket) {
            assert(history.gave(g, ticket));
            assert forall|k: int| g < k <= history.end() implies !#[trigger] history.breaks(k) by {
                assert(!next.breaks(k));
            }
            assert forall|n: int| g < n <= history.end() implies !#[trigger] history.ends_ticket(n, ticket.screen) by {
                assert(!next.ends_ticket(n, ticket.screen));
            }
        }
        if history.holds(g, ticket) && !next.breaks(end) && moment.now - history.moments[g].now <= TICKET_LASTS {
            assert(next.gave(g, ticket));
            assert forall|k: int| g < k <= next.end() implies !#[trigger] next.breaks(k) by {
                if k < end {
                    assert(!history.breaks(k));
                }
            }
            assert forall|n: int| g < n < next.end() implies !#[trigger] next.ends_ticket(n, ticket.screen) by {
                assert(!history.ends_ticket(n, ticket.screen));
            }
        }
    }
    assert forall|g: int, ticket: Ticket| #[trigger]
        next.holds(g, ticket) <==> if g == end {
            next.gave(end, ticket)
        } else {
            history.holds(g, ticket) && !next.breaks(end) && !next.ends_ticket(end, ticket.screen)
        } by {
        if g < end && next.holds(g, ticket) {
            assert(history.gave(g, ticket));
            assert forall|k: int| g < k <= history.end() implies !#[trigger] history.breaks(k) by {
                assert(!next.breaks(k));
            }
            assert forall|n: int| g < n <= history.end() implies !#[trigger] history.ends_ticket(n, ticket.screen) by {
                assert(!next.ends_ticket(n, ticket.screen));
            }
        }
        if g < end && history.holds(g, ticket) && !next.breaks(end) && !next.ends_ticket(end, ticket.screen) {
            assert(next.gave(g, ticket));
            assert forall|k: int| g < k <= next.end() implies !#[trigger] next.breaks(k) by {
                if k < end {
                    assert(!history.breaks(k));
                }
            }
            assert forall|n: int| g < n <= next.end() implies !#[trigger] next.ends_ticket(n, ticket.screen) by {
                if n < end {
                    assert(!history.ends_ticket(n, ticket.screen));
                }
            }
        }
    }
}

/// The same for the PIN that somebody is looking at.
proof fn looks_next(history: History, moment: Moment)
    requires
        history.moments.len() > 0,
    ensures
        ({
            let next = history.plus(moment);
            let end = next.end();
            &&& forall|g: int, l: int, ticket: Ticket| #[trigger]
                next.is_looking(g, l, ticket) <==> history.looks_on(g, l, ticket) && !next.breaks(end) && moment.now
                    - history.moments[g].now <= TICKET_LASTS
            &&& forall|g: int, l: int, ticket: Ticket| #[trigger]
                next.looks_on(g, l, ticket) <==> if l == end {
                    next.looked(end, ticket) && next.is_good(g, ticket)
                } else {
                    history.looks_on(g, l, ticket) && !next.breaks(end) && !next.ends_look(end)
                }
        }),
{
    let next = history.plus(moment);
    let end = next.end();
    earlier_moments_stay(history, moment);
    assert forall|g: int, l: int, ticket: Ticket| #[trigger]
        next.is_looking(g, l, ticket) <==> history.looks_on(g, l, ticket) && !next.breaks(end) && moment.now
            - history.moments[g].now <= TICKET_LASTS by {
        if next.is_looking(g, l, ticket) {
            assert(next.until(l) == history.until(l));
            assert(history.until(l).gave(g, ticket));
            assert(history.looked(l, ticket));
            assert forall|k: int| g < k <= history.end() implies !#[trigger] history.breaks(k) by {
                assert(!next.breaks(k));
            }
            assert forall|n: int| l < n <= history.end() implies !#[trigger] history.ends_look(n) by {
                assert(!next.ends_look(n));
            }
        }
        if history.looks_on(g, l, ticket) && !next.breaks(end) && moment.now - history.moments[g].now <= TICKET_LASTS {
            assert(next.until(l) == history.until(l));
            assert(history.until(l).gave(g, ticket));
            assert(next.looked(l, ticket));
            assert forall|k: int| g < k <= next.end() implies !#[trigger] next.breaks(k) by {
                if k < end {
                    assert(!history.breaks(k));
                }
            }
            assert forall|n: int| l < n < next.end() implies !#[trigger] next.ends_look(n) by {
                assert(!history.ends_look(n));
            }
        }
    }
    assert forall|g: int, l: int, ticket: Ticket| #[trigger]
        next.looks_on(g, l, ticket) <==> if l == end {
            next.looked(end, ticket) && next.is_good(g, ticket)
        } else {
            history.looks_on(g, l, ticket) && !next.breaks(end) && !next.ends_look(end)
        } by {
        if l == end {
            assert(next.until(l) == next);
        } else {
            if next.looks_on(g, l, ticket) {
                assert(next.until(l) == history.until(l));
                assert(history.until(l).gave(g, ticket));
                assert(history.looked(l, ticket));
                assert forall|k: int| g < k <= history.end() implies !#[trigger] history.breaks(k) by {
                    assert(!next.breaks(k));
                }
                assert forall|n: int| l < n <= history.end() implies !#[trigger] history.ends_look(n) by {
                    assert(!next.ends_look(n));
                }
            }
            if history.looks_on(g, l, ticket) && !next.breaks(end) && !next.ends_look(end) {
                assert(next.until(l) == history.until(l));
                assert(history.until(l).gave(g, ticket));
                assert(next.looked(l, ticket));
                assert forall|k: int| g < k <= next.end() implies !#[trigger] next.breaks(k) by {
                    if k < end {
                        assert(!history.breaks(k));
                    }
                }
                assert forall|n: int| l < n <= next.end() implies !#[trigger] next.ends_look(n) by {
                    if n < end {
                        assert(!history.ends_look(n));
                    }
                }
            }
        }
    }
}

/// A screen holds one ticket at most.
proof fn one_ticket(history: History, g: int, ticket: Ticket, h: int, other: Ticket)
    requires
        history.holds(g, ticket),
        history.holds(h, other),
        ticket.screen == other.screen,
    ensures
        g == h && ticket == other,
{
    if g < h {
        assert(history.gave(h, other));
        assert(history.ends_ticket(h, ticket.screen));
    }
    if h < g {
        assert(history.gave(g, ticket));
        assert(history.ends_ticket(g, other.screen));
    }
}

/// Somebody looks at one PIN at most, and its ticket was given out once.
proof fn one_look(history: History, g: int, l: int, ticket: Ticket, h: int, m: int, other: Ticket)
    requires
        history.looks_on(g, l, ticket),
        history.looks_on(h, m, other),
    ensures
        g == h && l == m && ticket == other,
{
    if l < m {
        assert(history.ends_look(m));
    }
    if m < l {
        assert(history.ends_look(l));
    }
    let then = history.until(l);
    assert(then.gave(g, ticket) && then.gave(h, ticket));
    if g < h {
        assert(then.ends_ticket(h, ticket.screen));
    }
    if h < g {
        assert(then.ends_ticket(g, ticket.screen));
    }
}

impl Memory {
    pub(crate) proof fn starts_sound(self, saved: Saved)
        requires
            self.history@ == (History {
                start: saved,
                moments: seq![Moment { now: self.now, event: Event::Forget, answer: Answer::Nothing }],
            }),
            self.saved == saved && self.looking is None,
            forall|screen: int| 0 <= screen < SCREENS ==> #[trigger] self.tickets[screen] is None,
        ensures
            self.agrees(self.history@) && self.history@.keeps_every_promise(),
            forall|before: History| #[trigger] before.a_restart_wins_nothing(self.history@),
    {
        let history = self.history@;
        assert(history.before().moments.len() == 0);
        assert(history.before().wrong() == saved.wrong && history.before().waited() == saved.waited);
        assert(history.wrong() == saved.wrong && history.waited() == saved.waited);
        assert forall|screen: usize| screen < SCREENS implies #[trigger] self.counts_own(
            screen,
            history.own_wrong(screen),
            history.own_waited(screen),
        ) by {
            assert(history.before().own_wrong(screen) == saved.screens[screen as int].wrong);
            assert(history.before().own_waited(screen) == saved.screens[screen as int].waited);
        }
        assert forall|before: History| #[trigger] before.a_restart_wins_nothing(history) by {
            assert forall|n: int| #[trigger] before.may_be_followed_by(history, n) implies {
                let start = history.until(0);
                &&& start.wrong() >= before.wrong()
                &&& start.wrong() == before.wrong() ==> start.pause_left_after() >= before.pause_left_after()
            } by {
                assert(history.until(0).moments =~= history.moments);
                without_a_look(before, n);
            }
            assert forall|n: int, screen: usize, number: usize| #[trigger] before.goes_on_as(history, n, screen, number) implies {
                let start = history.until(0);
                &&& start.own_wrong(number) >= before.own_wrong(screen)
                &&& start.own_wrong(number) == before.own_wrong(screen) ==> start.own_pause_left_after(number)
                    >= before.own_pause_left_after(screen)
            } by {
                assert(history.until(0).moments =~= history.moments);
                assert(self.counts_own(number, history.own_wrong(number), history.own_waited(number)));
                without_an_own_look(before, n, screen);
            }
        }
    }

    /// `awake` is what the first part of the step made, and `new` what the second part made of that.
    pub(crate) proof fn stays_sound(self, now: u64, event: Event, awake: Memory, new: Memory, answer: Answer)
        requires
            self.agrees(self.history@),
            self.wakes(now, event, awake),
            awake.answers(event, new, answer),
            new.history@ == self.history@.plus(Moment { now, event, answer }),
        ensures
            new.agrees(new.history@),
            new.history@.keeps_every_promise(),
    {
        let history = self.history@;
        let moment = Moment { now, event, answer };
        let next = new.history@;
        let end = next.end();
        earlier_moments_stay(history, moment);
        tickets_next(history, moment);
        looks_next(history, moment);
        assert(next.breaks(end) == (now < self.now || event is Forget));
        assert(awake.counts(history.wrong(), history.waited() + next.just_passed()));
        assert(new.counts(next.wrong(), next.waited()));
        self.keeps_own_counts(awake, new, next);
        self.finds_tickets(now, event, awake, next);
        self.finds_look(now, event, awake, next);
        new.keeps_tickets(self, awake, next);
        new.keeps_look(self, awake, next);
        assert(next.gives_only_what_the_ticket_was_for()) by {
            if next.was_right(end) {
                let ticket = event->ticket;
                let (g, l) = choose|g: int, l: int| #[trigger] next.is_looking(g, l, ticket);
                assert(next.is_looking(g, l, ticket));
                gives_once(next, g, l, ticket);
            }
        }
        assert(next.five_and_then_a_pause());
        assert(next.a_pause_tells_nothing());
        assert(next.a_sleep_wins_nothing());
        assert(next.a_try_counts_first());
        assert(next.every_answer_is_true()) by {
            if let Event::Looked { ticket, right } = event {
                if answer is Wrong {
                    assert(new.counts_own(ticket.screen, next.own_wrong(ticket.screen), next.own_waited(ticket.screen)));
                }
            }
        }
    }

    /// What there is to save about each screen is true, and so is how long nobody looks at a PIN from it.
    pub(crate) proof fn says_own_counts(self, history: History)
        requires
            self.agrees(history),
        ensures
            forall|screen: usize| screen < SCREENS ==> history.is_to_save_for(screen, #[trigger] self.saved.screens[screen as int]),
            forall|screen: usize| #[trigger] self.left(screen) == history.pause_left_for_after(screen),
    {
        assert forall|screen: usize| screen < SCREENS implies history.is_to_save_for(
            screen,
            #[trigger] self.saved.screens[screen as int],
        ) by {
            assert(self.counts_own(screen, history.own_wrong(screen), history.own_waited(screen)));
        }
        assert forall|screen: usize| #[trigger] self.left(screen) == history.pause_left_for_after(screen) by {
            if screen < SCREENS {
                assert(self.counts_own(screen, history.own_wrong(screen), history.own_waited(screen)));
            }
        }
    }

    /// What the memory says about each screen's own count is true, before the answer and after it.
    proof fn keeps_own_counts(self, awake: Memory, new: Memory, next: History)
        requires
            self.agrees(self.history@),
            next == self.history@.plus(next.last()),
            self.wakes(next.last().now, next.last().event, awake),
            awake.answers(next.last().event, new, next.last().answer),
        ensures
            forall|screen: usize| screen < SCREENS ==> #[trigger] new.counts_own(screen, next.own_wrong(screen), next.own_waited(screen)),
            forall|screen: usize| #[trigger] awake.left(screen) == next.pause_left_for(screen),
    {
        let history = self.history@;
        earlier_moments_stay(history, next.last());
        assert(awake.counts(history.wrong(), history.waited() + next.just_passed()));
        assert forall|screen: usize| screen < SCREENS implies #[trigger] awake.counts_own(
            screen,
            history.own_wrong(screen),
            history.own_waited(screen) + next.just_passed(),
        ) by {
            assert(self.counts_own(screen, history.own_wrong(screen), history.own_waited(screen)));
            assert(later_for(self.saved.screens[screen as int], next.just_passed(), awake.saved.screens[screen as int]));
        }
        assert forall|screen: usize| #[trigger] awake.left(screen) == next.pause_left_for(screen) by {
            if screen < SCREENS {
                assert(awake.counts_own(screen, history.own_wrong(screen), history.own_waited(screen) + next.just_passed()));
            }
        }
        assert forall|screen: usize| screen < SCREENS implies #[trigger] new.counts_own(
            screen,
            next.own_wrong(screen),
            next.own_waited(screen),
        ) by {
            assert(awake.counts_own(screen, history.own_wrong(screen), history.own_waited(screen) + next.just_passed()));
            assert(new.saved.screens[screen as int] == new.saved.screens@[screen as int]);
            assert(awake.saved.screens[screen as int] == awake.saved.screens@[screen as int]);
        }
    }

    /// What the memory says about tickets when the last moment comes is true.
    proof fn finds_tickets(self, now: u64, event: Event, awake: Memory, next: History)
        requires
            self.agrees(self.history@),
            self.wakes(now, event, awake),
            next.last().now == now && next.last().event == event && next == self.history@.plus(next.last()),
        ensures
            forall|ticket: Ticket| #[trigger] awake.has(ticket) <==> exists|g: int| #[trigger] next.is_good(g, ticket),
    {
        let history = self.history@;
        earlier_moments_stay(history, next.last());
        tickets_next(history, next.last());
        assert forall|ticket: Ticket| #[trigger] awake.has(ticket) <==> exists|g: int| #[trigger] next.is_good(g, ticket) by {
            let screen = ticket.screen as int;
            if awake.has(ticket) {
                assert(history.has_ticket(screen, self.tickets[screen]));
                let given = self.tickets[screen]->0;
                let g = choose|g: int| #[trigger] history.holds(g, given.ticket) && history.moments[g].now == given.at;
                assert(next.is_good(g, ticket));
            }
            if exists|g: int| #[trigger] next.is_good(g, ticket) {
                let g = choose|g: int| #[trigger] next.is_good(g, ticket);
                assert(history.holds(g, ticket));
                assert(history.has_ticket(screen, self.tickets[screen]));
                let given = self.tickets[screen]->0;
                let h = choose|h: int| #[trigger] history.holds(h, given.ticket) && history.moments[h].now == given.at;
                one_ticket(history, g, ticket, h, given.ticket);
            }
        }
    }

    /// The same for the PIN that somebody is looking at.
    proof fn finds_look(self, now: u64, event: Event, awake: Memory, next: History)
        requires
            self.agrees(self.history@),
            self.wakes(now, event, awake),
            next.last().now == now && next.last().event == event && next == self.history@.plus(next.last()),
        ensures
            awake.is_busy() <==> next.is_busy(),
            forall|g: int, l: int, ticket: Ticket| #[trigger]
                next.is_looking(g, l, ticket) ==> awake.is_busy() && awake.looking->0.ticket == ticket,
            awake.is_busy() ==> exists|g: int, l: int| #[trigger] next.is_looking(g, l, awake.looking->0.ticket),
    {
        let history = self.history@;
        earlier_moments_stay(history, next.last());
        looks_next(history, next.last());
        if awake.is_busy() {
            let given = self.looking->0;
            let (g, l) = choose|g: int, l: int| #[trigger]
                history.looks_on(g, l, given.ticket) && history.moments[g].now == given.at;
            assert(next.is_looking(g, l, given.ticket));
        }
        assert forall|g: int, l: int, ticket: Ticket| #[trigger] next.is_looking(g, l, ticket) implies awake.is_busy()
            && awake.looking->0.ticket == ticket by {
            assert(history.looks_on(g, l, ticket));
            let given = self.looking->0;
            let (h, m) = choose|h: int, m: int| #[trigger]
                history.looks_on(h, m, given.ticket) && history.moments[h].now == given.at;
            one_look(history, g, l, ticket, h, m, given.ticket);
        }
    }

    proof fn keeps_tickets(self, old: Memory, awake: Memory, next: History)
        requires
            old.agrees(old.history@),
            next == old.history@.plus(next.last()),
            old.wakes(next.last().now, next.last().event, awake),
            awake.answers(next.last().event, self, next.last().answer),
        ensures
            forall|screen: int| 0 <= screen < SCREENS ==> #[trigger] next.has_ticket(screen, self.tickets[screen]),
            forall|g: int, ticket: Ticket| #[trigger] next.holds(g, ticket) ==> ticket.screen < SCREENS,
    {
        let (history, end, event, answer) = (old.history@, next.end(), next.last().event, next.last().answer);
        earlier_moments_stay(history, next.last());
        tickets_next(history, next.last());
        assert forall|screen: int| 0 <= screen < SCREENS implies #[trigger] next.has_ticket(screen, self.tickets[screen]) by {
            assert(history.has_ticket(screen, old.tickets[screen]));
            assert(self.tickets[screen] == self.tickets@[screen] && awake.tickets[screen] == awake.tickets@[screen]);
            assert forall|g: int, ticket: Ticket| ticket.screen == screen && #[trigger] next.holds(g, ticket) implies
                self.tickets[screen] is Some by {
                assert(ticket.screen == screen as usize);
                if g == end {
                    assert(next.gave(end, ticket));
                }
            }
            if next.ends_ticket(end, screen as usize) {
                if let Event::Ask(ticket) = event {
                    assert(next.gave(end, ticket) && next.holds(end, ticket) && next.moments[end].now == self.now);
                    assert(self.tickets[screen] == Some(Given { ticket, at: self.now }));
                }
            } else {
                if let Some(given) = self.tickets[screen] {
                    let g = choose|g: int| #[trigger]
                        history.holds(g, given.ticket) && history.moments[g].now == given.at;
                    assert(next.holds(g, given.ticket) && next.moments[g].now == given.at);
                }
            }
        }
    }

    proof fn keeps_look(self, old: Memory, awake: Memory, next: History)
        requires
            old.agrees(old.history@),
            next == old.history@.plus(next.last()),
            old.wakes(next.last().now, next.last().event, awake),
            awake.answers(next.last().event, self, next.last().answer),
            forall|ticket: Ticket| #[trigger] awake.has(ticket) <==> exists|g: int| #[trigger] next.is_good(g, ticket),
        ensures
            next.has_look(self.looking),
    {
        let (history, end, answer) = (old.history@, next.end(), next.last().answer);
        earlier_moments_stay(history, next.last());
        tickets_next(history, next.last());
        looks_next(history, next.last());
        if let Event::Try(ticket) = next.last().event {
            if answer is Look {
                let given = awake.tickets[ticket.screen as int]->0;
                assert(awake.has(ticket));
                assert(history.has_ticket(ticket.screen as int, old.tickets[ticket.screen as int]));
                let g = choose|g: int| #[trigger] history.holds(g, ticket) && history.moments[g].now == given.at;
                assert(next.is_good(g, ticket));
                assert(next.looked(end, ticket));
                assert(next.looks_on(g, end, ticket) && next.moments[g].now == given.at);
            }
        }
        if self.looking is Some && !(answer is Look) {
            let given = self.looking->0;
            let (g, l) = choose|g: int, l: int| #[trigger]
                history.looks_on(g, l, given.ticket) && history.moments[g].now == given.at;
            assert(next.looks_on(g, l, given.ticket) && next.moments[g].now == given.at);
        }
    }
}

/// Whoever looked at a PIN for the ticket from moment `g` before, it is the same look, and it isn't over yet.
proof fn gives_once(history: History, g: int, l: int, ticket: Ticket)
    requires
        history.is_looking(g, l, ticket),
    ensures
        history.gave_nothing_yet(g),
{
    assert forall|n: int, m: int, other: Ticket|
        0 <= n < history.end() && #[trigger] history.until(n).is_looking(g, m, other) implies !history.was_right(n) by {
        let then = history.until(n);
        assert(then.until(m).gave(g, other) && history.until(l).gave(g, ticket));
        assert(then.looked(m, other));
        if m < l {
            assert(history.until(l).looked(m, ticket));
            assert(history.until(l).ends_ticket(m, ticket.screen));
        }
        if l < m {
            assert(history.ends_look(m));
        }
        assert(!history.ends_look(n));
    }
}

/// When nobody began to look at a PIN after moment `n`, the count was at least as high then, and less time had passed.
proof fn without_a_look(history: History, n: int)
    requires
        0 <= n <= history.end(),
        forall|l: int| n < l <= history.end() ==> !(#[trigger] history.moments[l].answer is Look),
    ensures
        history.until(n).wrong() >= history.wrong() >= 0,
        0 <= history.until(n).waited() <= history.waited(),
    decreases history.end() - n,
{
    are_never_negative(history);
    if n == history.end() {
        assert(history.until(n).moments =~= history.moments);
    } else {
        let before = history.before();
        assert(before.until(n).moments =~= history.until(n).moments);
        assert forall|l: int| n < l <= before.end() implies !(#[trigger] before.moments[l].answer is Look) by {
            assert(before.moments[l] == history.moments[l]);
        }
        without_a_look(before, n);
    }
}

/// The same for one screen.
proof fn without_an_own_look(history: History, n: int, screen: usize)
    requires
        0 <= n <= history.end(),
        forall|l: int| n < l <= history.end() ==> !(#[trigger] history.moments[l].answer is Look && history.until(l).is_about(screen)),
    ensures
        history.until(n).own_wrong(screen) >= history.own_wrong(screen) >= 0,
        0 <= history.until(n).own_waited(screen) <= history.own_waited(screen),
    decreases history.end() - n,
{
    are_never_negative_either(history, screen);
    if n == history.end() {
        assert(history.until(n).moments =~= history.moments);
    } else {
        let before = history.before();
        assert(before.until(n).moments =~= history.until(n).moments);
        assert(history.until(history.end()).moments =~= history.moments);
        assert forall|l: int| n < l <= before.end() implies !(#[trigger] before.moments[l].answer is Look && before.until(l).is_about(
            screen,
        )) by {
            assert(before.moments[l] == history.moments[l]);
            assert(before.until(l).moments =~= history.until(l).moments);
        }
        assert(!(history.moments[history.end()].answer is Look && history.until(history.end()).is_about(screen)));
        without_an_own_look(before, n, screen);
    }
}

proof fn are_never_negative_either(history: History, screen: usize)
    ensures
        history.own_wrong(screen) >= 0 && history.own_waited(screen) >= 0,
    decreases history.moments.len(),
{
    if history.moments.len() > 0 {
        are_never_negative_either(history.before(), screen);
    }
}

proof fn are_never_negative(history: History)
    ensures
        history.wrong() >= 0 && history.waited() >= 0,
    decreases history.moments.len(),
{
    if history.moments.len() > 0 {
        are_never_negative(history.before());
    }
}

/// From the eighth pause on, all are the longest.
pub(crate) proof fn stays_the_longest(number: int)
    requires
        number >= 8,
    ensures
        pause(number) == LONGEST_PAUSE,
    decreases number,
{
    if number == 8 {
        reveal_with_fuel(pause, 9);
    } else {
        stays_the_longest(number - 1);
    }
}

} // verus!
