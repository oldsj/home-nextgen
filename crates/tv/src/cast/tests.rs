//! Both ends of a TLS connection on this computer.

use std::time::Duration;

use tokio::time::timeout;

use super::{
    pretend::{PretendTv, State},
    *,
};

#[test]
fn only_standby_decides() {
    for (standby, expected) in [
        (None, Power::Unknown(Why::Odd)),
        (Some(false), Power::On),
        (Some(true), Power::Off),
    ] {
        for hint in [Some(true), Some(false), None] {
            assert_eq!(
                power(Facts {
                    standby,
                    active_input: hint,
                    app: hint,
                    idle_screen: hint
                }),
                expected
            );
        }
    }
}

#[tokio::test]
async fn follows_a_receiver_and_comes_back_after_silence_and_a_cut() {
    let tv = PretendTv::start(0).await.unwrap();
    let pace = Pace {
        answer: Duration::from_millis(250),
        first_pause: Duration::from_millis(100),
        ask_when_on: Duration::from_secs(60),
        ask_when_off: Duration::from_secs(60),
        ..Pace::default()
    };
    let mut watch = Watch::local(tv.port, pace);
    assert_eq!(watch.now().power, Power::Unknown(Why::Starting));
    let mut since = watch.now().since;
    for (state, expected) in [
        (State::On, Power::On),
        (State::Standby, Power::Off),
        (State::Missing, Power::Unknown(Why::Odd)),
        (State::On, Power::On),
        (State::Silent, Power::Unknown(Why::Silent)),
        (State::On, Power::On),
        (State::Cut, Power::Unknown(Why::Unreachable)),
        (State::Standby, Power::Off),
    ] {
        tv.set(state);
        let report = timeout(Duration::from_secs(4), watch.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(report.power, expected);
        assert_eq!(report, watch.now());
        assert!(report.since >= since);
        if state == State::Missing {
            assert_eq!(report.since, since);
            assert_eq!(watch.facts().unwrap().standby, None);
        }
        if matches!(state, State::Silent | State::Cut) {
            assert_eq!(watch.facts(), None);
        }
        since = report.since;
    }
}
