//! The whole way, with a pretend TV on this computer.

mod attacks;

use std::time::{Duration, Instant};

use tokio::time::timeout;

use crate::{
    Error, Keys, Pace, Pairing, Power, Report, Watch, Why,
    pretend::{Attention, PretendTv, Trouble},
};

const CODE: &str = "2580";

/// Everything a hundred times faster.
fn pace() -> Pace {
    Pace {
        answer: Duration::from_millis(200),
        ask_when_on: Duration::from_millis(40),
        ask_when_off: Duration::from_millis(40),
        settle: Duration::from_millis(10),
        first_pause: Duration::from_millis(20),
        longest_pause: Duration::from_millis(40),
        steady: Duration::from_secs(1),
    }
}

/// The next report, which has to be this one.
async fn expect(tv: &mut Watch, power: Power) -> Report {
    let report = timeout(Duration::from_secs(5), tv.changed()).await;
    let report = report.expect("no news").expect("it ended");
    assert_eq!(report.power, power);
    report
}

#[tokio::test]
async fn pairs_only_with_the_code_on_the_screen() {
    let tv = PretendTv::start(0, CODE).await.unwrap();
    let pairing = Pairing::start(tv.place(), "Tide Cottage").await.unwrap();
    assert_eq!(pairing.finish("2581").await.err(), Some(Error::WrongCode));
    assert_eq!(tv.paired(), 0);

    let pairing = Pairing::start(tv.place(), "Tide Cottage").await.unwrap();
    let keys = pairing.finish(CODE).await.unwrap();
    assert_eq!(tv.paired(), 1);

    let text = keys.to_text();
    for odd in [
        "",
        "tv1",
        &text[..text.len() - 1],
        &text.replace("tv1", "tv2"),
        &format!("{} x", *text),
    ] {
        assert!(Keys::from_text(odd).is_none());
    }
    let keys = Keys::from_text(&text).unwrap();
    let mut watch = Watch::start(tv.place(), keys, pace());
    assert_eq!(watch.now().power, Power::Unknown(Why::Starting));
    expect(&mut watch, Power::On).await;
    tv.set(Attention::Asleep, true);
    expect(&mut watch, Power::Off).await;
}

#[tokio::test]
async fn says_what_the_tv_says_and_gives_it_no_orders() {
    let tv = PretendTv::start(0, CODE).await.unwrap();
    // First it always tells, and nobody ever asks again, which is more than a clock can hold. Then it never tells, so
    // we have to ask.
    let never = Pace {
        ask_when_on: Duration::MAX,
        ask_when_off: Duration::MAX,
        settle: Duration::MAX,
        ..pace()
    };
    for (tells, pace) in [(true, never), (false, pace())] {
        let mut watch = Watch::start(tv.place(), tv.introduce("us").unwrap(), pace);
        expect(&mut watch, Power::On).await;
        tv.set(Attention::Asleep, tells);
        expect(&mut watch, Power::Off).await;
        tv.set(Attention::ScreenSaver, tells);
        expect(&mut watch, Power::On).await;
        tv.set(Attention::New, tells);
        expect(&mut watch, Power::Unknown(Why::Odd)).await;
        tv.set(Attention::Idle, tells);
        expect(&mut watch, Power::On).await;
    }

    // The whole list of what it may say after pairing and showing who it is. A longer one is a way to control a TV: don't.
    let mut heard = tv.heard();
    heard.sort();
    heard.dedup();
    let allowed = [
        "FetchAttentionState",
        "TVRCSessionStart",
        "_interest",
        "_sessionStart",
        "_systemInfo",
    ];
    assert_eq!(heard, allowed);
}

/// Whatever goes wrong, it is unknown, and never "off".
#[tokio::test]
async fn without_an_answer_nothing_is_known() {
    let tv = PretendTv::start(0, CODE).await.unwrap();
    let mut watch = Watch::start(tv.place(), tv.introduce("us").unwrap(), pace());
    let mut on = expect(&mut watch, Power::On).await;
    for (trouble, why) in [
        (Trouble::CutOff, Why::Unreachable),
        (Trouble::Frozen, Why::Silent),
        (Trouble::Refuses, Why::Refused),
    ] {
        let began = Instant::now();
        tv.trouble(trouble);
        let unknown = expect(&mut watch, Power::Unknown(why)).await;
        // Since the TV last said something, and not since we noticed.
        assert!(unknown.since >= on.since && unknown.since <= began + Duration::from_millis(100));
        tv.trouble(Trouble::None);
        // On the way back it may say another reason first.
        while matches!(watch.now().power, Power::Unknown(_)) {
            let next = timeout(Duration::from_secs(5), watch.changed()).await;
            on = next.unwrap().unwrap();
        }
        assert_eq!(on.power, Power::On);
        assert!(on.since > unknown.since);
    }

    // A new connection to a TV that shows who it is, and then nothing. That isn't a "no".
    tv.trouble(Trouble::Speechless);
    let mut new = Watch::start(tv.place(), tv.introduce("we").unwrap(), pace());
    expect(&mut new, Power::Unknown(Why::Silent)).await;
    drop(new);
    expect(&mut watch, Power::Unknown(Why::Silent)).await;
    tv.trouble(Trouble::None);
    expect(&mut watch, Power::On).await;

    // Somebody removed us in the TV's settings.
    tv.forget();
    tv.trouble(Trouble::CutOff);
    expect(&mut watch, Power::Unknown(Why::Unreachable)).await;
    tv.trouble(Trouble::None);
    expect(&mut watch, Power::Unknown(Why::NotPaired)).await;
}

#[tokio::test]
async fn another_tv_at_the_same_address_is_refused() {
    let tv = PretendTv::start(0, CODE).await.unwrap();
    let another = PretendTv::start(0, CODE).await.unwrap();
    let keys = tv.introduce("us").unwrap();
    // It even knows us, and has the same name.
    another.introduce("us").unwrap();
    let mut watch = Watch::start(another.place(), keys, pace());
    expect(&mut watch, Power::Unknown(Why::AnotherTv)).await;
    assert!(another.heard().is_empty());
}
