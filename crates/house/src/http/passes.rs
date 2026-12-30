//! Passes: what a parent's PIN opens that isn't a device.

use hyper::body::Incoming;
use hyper::{Method, StatusCode};
use rules::Permission;
use rules::passes::named;
use serde::Deserialize;
use serde_json::json;

use super::unlock::{entered, refuse, ticket};
use super::{NOT_FOUND, NOT_UNDERSTOOD, Problem, Reply, done, json_response, parse, read};
use crate::hub::{Front, NewPass};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entered {
    ticket: String,
    pin: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shown {
    pass: String,
    /// The one that shows it.
    screen: String,
}

/// The rights come before the body: whoever may not hears the same as about nothing, whatever they send.
pub(super) async fn answer(
    front: &Front,
    method: &Method,
    purpose: &str,
    rest: &[&str],
    body: Incoming,
) -> Result<Reply, Problem> {
    let purpose = named(purpose).ok_or(NOT_FOUND)?;
    let is_screen = front.may(Permission::PassWithPin(purpose));
    let is_agent = front.may(Permission::CheckPasses);
    Ok(match (method, rest) {
        (&Method::POST, ["ticket"]) if is_screen => ticket(front.pass_ticket(purpose).await),
        (&Method::POST, []) if is_screen => {
            let Entered { ticket, pin } = parse(&read(body).await?).ok_or(NOT_UNDERSTOOD)?;
            let (ticket, pin) = entered(&ticket, &pin).ok_or(NOT_UNDERSTOOD)?;
            match front.pass_with_pin(purpose, ticket, pin).await {
                Ok(NewPass {
                    pass,
                    lasts,
                    wrong_tries,
                }) => {
                    let seconds = lasts.as_secs();
                    let view =
                        json!({ "pass": pass, "seconds": seconds, "wrong_tries": wrong_tries });
                    json_response(StatusCode::OK, &view)
                }
                Err(error) => refuse(error),
            }
        }
        (&Method::DELETE, []) if is_screen => {
            front.give_back_pass(purpose)?;
            done()
        }
        (&Method::POST, ["check"]) if is_agent => {
            let Shown { pass, screen } = parse(&read(body).await?).ok_or(NOT_UNDERSTOOD)?;
            match front.check_pass(purpose, &screen, &pass).await {
                // Rounded down, so that nobody goes on for longer than it is good.
                Ok(left) => json_response(StatusCode::OK, &json!({ "seconds": left.as_secs() })),
                Err(error) => refuse(error),
            }
        }
        _ => return Err(NOT_FOUND),
    })
}
