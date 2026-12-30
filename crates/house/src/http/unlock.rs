//! What a device does only with a parent's PIN, and what every other PIN needs too.

use std::time::Duration;

use hyper::StatusCode;
use rules::Kind;
use rules::pins::Want;
use serde::Deserialize;
use serde_json::json;

use super::{Problem, Reply, json_response, parse};
use crate::hub::{Front, PinError, RightPin, Ticket};
use crate::pins::Pin;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    state: To,
    ticket: String,
    pin: String,
}

/// Nobody locks a door or turns an alarm on with a PIN, and nobody closes a garage door at all.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum To {
    Unlocked,
    Open,
    Off,
}

/// Reads a PIN and its ticket, for this kind of device. What isn't six digits isn't a try.
pub(super) fn read(kind: Kind, body: &[u8]) -> Option<(Ticket, Pin)> {
    let Change { state, ticket, pin } = parse(body)?;
    match (kind, state) {
        (Kind::Lock, To::Unlocked) | (Kind::Garage, To::Open) | (Kind::Alarm, To::Off) => {
            entered(&ticket, &pin)
        }
        _ => None,
    }
}

pub(super) fn entered(ticket: &str, pin: &str) -> Option<(Ticket, Pin)> {
    Some((Ticket::parse(ticket)?, Pin::parse(pin)?))
}

pub(super) fn ticket(ticket: Result<Ticket, PinError>) -> Reply {
    match ticket {
        Ok(ticket) => {
            let ticket = ticket.to_string();
            let view = json!({ "ticket": ticket, "seconds": Ticket::LASTS.as_secs() });
            json_response(StatusCode::OK, &view)
        }
        Err(error) => refuse(error),
    }
}

pub(super) async fn with_pin(front: &Front, want: Want<'_>, (ticket, pin): (Ticket, Pin)) -> Reply {
    match front.order_with_pin(want, ticket, pin).await {
        // Also when the device then failed: the count has begun again, so nobody says it later.
        Ok(RightPin { wrong_tries, done }) => match done.map_err(Problem::from) {
            Ok(()) => json_response(StatusCode::OK, &json!({ "wrong_tries": wrong_tries })),
            Err(Problem(status, code, error)) => json_response(
                status,
                &json!({ "error": error, "code": code, "wrong_tries": wrong_tries }),
            ),
        },
        Err(error) => refuse(error),
    }
}

pub(super) fn refuse(error: PinError) -> Reply {
    let (status, view) = match error {
        PinError::Send(error) => return Problem::from(error).response(),
        PinError::Wrong { tries_left } => (
            StatusCode::FORBIDDEN,
            json!({ "error": "this PIN is wrong", "code": "wrong_pin", "tries_left": tries_left }),
        ),
        PinError::Paused { left } => (
            StatusCode::LOCKED,
            json!({
                "error": "too many PINs were wrong: wait",
                "code": "paused",
                "seconds": whole_seconds(left),
            }),
        ),
        PinError::Busy => (
            StatusCode::CONFLICT,
            json!({ "error": "the house is busy with another PIN or pass: try again", "code": "busy" }),
        ),
        PinError::NoTicket => (
            StatusCode::CONFLICT,
            json!({ "error": "this ticket isn't good any more: ask for a new one", "code": "ticket_gone" }),
        ),
        // Not 503: some programs then ask again by themselves.
        PinError::Off => (
            StatusCode::CONFLICT,
            json!({ "error": "no PIN works right now", "code": "pins_off" }),
        ),
        PinError::NoPass => (
            StatusCode::CONFLICT,
            json!({ "error": "this pass isn't good, or not any more", "code": "pass_gone" }),
        ),
    };
    json_response(status, &view)
}

/// Rounded up, so that it is over when the screen says so.
fn whole_seconds(time: Duration) -> u64 {
    time.as_secs() + u64::from(time.subsec_nanos() > 0)
}
