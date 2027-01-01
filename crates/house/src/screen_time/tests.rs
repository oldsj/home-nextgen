//! What the app hears about a TV, and what happens when it doesn't.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use tokio::time::timeout;

use super::*;
use pretend_app::{Mood, PretendApp};

#[path = "../../examples/pretend-screen-time.rs"]
mod pretend_app;

const KEY: &str = "made-up-key";
const ON: Option<bool> = Some(true);
const OFF: Option<bool> = Some(false);
const FAST: Pace = Pace {
    answer_within: Duration::from_millis(200),
    rest: Duration::from_millis(50),
    first_pause: Duration::from_millis(10),
    longest_pause: Duration::from_millis(40),
    refused_pause: Duration::from_millis(80),
    once_more: Duration::from_millis(400),
    silent_after: Duration::from_millis(600),
    stuck_after: Duration::from_millis(500),
};

// Tokio runs each of these tests and its tasks on one thread.
thread_local! {
    static LOG: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn log(line: std::fmt::Arguments<'_>) {
    LOG.with_borrow_mut(|lines| lines.push(line.to_string()));
}

fn secret(text: &str) -> PathBuf {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let name = format!("house-screen-time-{}-{count}", std::process::id());
    let file = std::env::temp_dir().join(name);
    fs::write(&file, format!("{text}\n")).unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    file
}

/// TVs with these names, which the app calls the same. The test says how they are.
struct House {
    tvs: Vec<Arc<Tv>>,
    unread: Arc<Unread>,
    running: Vec<tokio::task::JoinHandle<()>>,
}

impl House {
    fn new(to: &PretendApp, names: &[&str]) -> Self {
        let settings = settings::ScreenTime {
            send_to: Address::parse(&format!("http://{}/tv", to.address)).unwrap(),
            key_file: secret(KEY),
            tvs: Vec::new(),
        };
        let app = Arc::new(App::open(&settings, FAST).unwrap());
        fs::remove_file(settings.key_file).unwrap();
        let unread = Arc::new(Unread::default());
        let alarm = Arc::new(Alarm::new(Some(Arc::clone(&unread))));
        let tvs: Vec<_> = names
            .iter()
            .map(|it| Arc::new(Tv::new((*it).into())))
            .collect();
        let running = tvs.iter().map(|tv| {
            let id = tv.name.to_string();
            tokio::spawn(run(
                Arc::clone(&app),
                id,
                Arc::clone(tv),
                Arc::clone(&alarm),
            ))
        });
        Self {
            running: running.collect(),
            tvs,
            unread,
        }
    }

    fn warnings(&self) -> Vec<bool> {
        let news = self.unread.take().into_iter();
        news.map(|it| {
            assert_eq!((it.what, &*it.device), (What::ScreenTime, "screen-time"));
            it.over
        })
        .collect()
    }
}

impl Drop for House {
    fn drop(&mut self) {
        for task in &self.running {
            task.abort();
        }
    }
}

async fn soon<T>(what: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(5), what).await.unwrap()
}

/// Waits until the app has taken so many reports, and a while longer.
async fn taken(app: &PretendApp, count: usize) -> Vec<String> {
    soon(app.until(|heard| heard.taken.len() >= count)).await;
    sleep(FAST.rest * 3).await;
    app.heard().taken
}

#[tokio::test]
async fn only_the_app_hears_whether_either_tv_is_on() {
    use cast::pretend::State;
    use tv::pretend::{Attention, PretendTv};

    let to = PretendApp::start(0, KEY).await;
    let apple = PretendTv::start(0, "1234").await.unwrap();
    let google = cast::pretend::PretendTv::start(0).await.unwrap();
    let keys = apple.introduce("pearl").unwrap().to_text();
    let file = secret(&keys);
    let key = secret(KEY);
    let path = secret(&format!(
        r#"
        listen = "127.0.0.1:0"
        devices = []
        [screen_time]
        send_to = "http://{}/tv"
        key_file = {key:?}
        [[screen_time.tvs]]
        name = "lagoon-tv"
        id = "lagoon"
        apple_tv = "192.0.2.20"
        keys_file = {:?}
        [[screen_time.tvs]]
        name = "grotto-tv"
        id = "grotto"
        google_tv = "192.0.2.21"
        "#,
        to.address,
        file.file_name().unwrap()
    ));
    let settings = || settings::Settings::read(&path).unwrap();
    let check = || crate::Hub::check(settings());
    fs::set_permissions(&file, Permissions::from_mode(0o644)).unwrap();
    assert!(check().is_err());
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    fs::write(&file, "wrong-pearl").unwrap();
    assert!(!check().unwrap_err().to_string().contains("pearl"));
    fs::write(&file, keys.as_bytes()).unwrap();
    check().unwrap();
    let settings = settings().screen_time.unwrap();
    let mut app = App::open(&settings, FAST).unwrap();
    for file in [path, file, key] {
        fs::remove_file(file).unwrap();
    }

    // Only this test can substitute the ports. Keep the keys read at startup.
    let [Reader::Apple(place, _), google_reader @ Reader::Google(_)] = app.readers.as_mut_slice()
    else {
        panic!()
    };
    *place = apple.place();
    *google_reader = Reader::LocalGoogle(google.port);
    start(app, settings.tvs, None);
    let mut first = taken(&to, 2).await;
    first.sort();
    assert_eq!(first, ["grotto on", "lagoon on"]);
    apple.set(Attention::Asleep, true);
    google.set(State::Standby);
    let mut next = taken(&to, 4).await;
    next[2..].sort();
    assert_eq!(&next[2..], ["grotto off", "lagoon off"]);
    google.set(State::On);
    assert_eq!(taken(&to, 5).await.last().unwrap(), "grotto on");
    let lost = Instant::now();
    google.set(State::Cut);
    soon(to.until(|heard| heard.taken.len() >= 6)).await;
    assert!(lost.elapsed() >= FAST.silent_after);
    assert_eq!(to.heard().taken[5], "grotto off");

    let log = LOG.take().join("\n");
    assert_eq!(log.matches("can't reach the TV").count(), 1);
    for word in log.split(|c: char| !c.is_ascii_alphabetic()) {
        assert!(!matches!(
            word.to_ascii_lowercase().as_str(),
            "on" | "off" | "true" | "false"
        ));
    }
    for private in ["192.0.2.", "127.0.0.", "pearl", KEY, "tv1 "] {
        assert!(!log.contains(private));
    }
}

#[test]
fn only_what_is_known_waits_and_only_the_newest() {
    let tv = Tv::new("lagoon-tv".into());
    let waits = || tv.waiting().map(|report| report.on);
    tv.is(None);
    assert_eq!(waits(), None);
    tv.is(ON);
    assert_eq!(waits(), ON);
    let first = tv.waiting().unwrap();
    tv.is(ON);
    assert_eq!(tv.waiting(), Some(first));
    tv.is(OFF);
    assert_eq!(waits(), OFF);
    // The first one was on its way, and arrives now.
    tv.arrived(first);
    assert_eq!(waits(), OFF);
    // An "off" was true, whatever comes after it. An "on" doesn't start anything any more.
    tv.is(None);
    assert_eq!(waits(), OFF);
    tv.is(ON);
    tv.is(None);
    assert_eq!(waits(), None);

    // Once more, but only the newest, and an "on" only while it holds.
    tv.is(ON);
    let on = tv.waiting().unwrap();
    tv.arrived(on);
    tv.once_more(first);
    assert_eq!(waits(), None);
    tv.is(None);
    tv.once_more(on);
    assert_eq!(waits(), None);
    tv.is(OFF);
    let off = tv.waiting().unwrap();
    tv.arrived(off);
    tv.is(None);
    tv.once_more(off);
    assert_eq!(waits(), OFF);
}

#[tokio::test]
async fn the_newest_state_arrives_after_any_trouble() {
    let app = PretendApp::start(0, KEY).await;
    let house = House::new(&app, &["lagoon-tv"]);
    let [tv] = house.tvs.as_slice() else { panic!() };
    tv.is(ON);
    let mut all = vec!["lagoon-tv on"];
    assert_eq!(taken(&app, 1).await, all);
    for mood in [
        Mood::Busy,
        Mood::Refuses,
        Mood::Unknown,
        Mood::Moved,
        Mood::Stuck,
    ] {
        app.mood(mood);
        let before = app.heard().turned_away.len();
        // The "on" in the middle is old before it can arrive.
        for on in [OFF, ON, OFF] {
            tv.is(on);
            sleep(FAST.answer_within / 4).await;
        }
        if mood == Mood::Stuck {
            sleep(FAST.answer_within * 2).await;
        } else {
            soon(app.until(|heard| heard.turned_away.len() >= before + 2)).await;
        }
        assert_eq!(app.heard().taken, all, "{mood:?}");
        app.mood(Mood::Fine);
        all.push("lagoon-tv off");
        assert_eq!(taken(&app, all.len()).await, all, "{mood:?}");
        // After an answer that never came, it is said once more.
        if mood == Mood::Stuck {
            all.push("lagoon-tv off");
            assert_eq!(taken(&app, all.len()).await, all);
        }
        tv.is(ON);
        all.push("lagoon-tv on");
        assert_eq!(taken(&app, all.len()).await, all);
    }
    // The key went nowhere else.
    assert_eq!(app.heard().elsewhere, 0);
}

#[tokio::test]
async fn an_old_on_that_arrives_late_is_not_the_last_word() {
    let app = PretendApp::start(0, KEY).await;
    let house = House::new(&app, &["lagoon-tv"]);
    app.mood(Mood::Late(FAST.answer_within * 2));
    house.tvs[0].is(ON);
    sleep(FAST.answer_within / 2).await;
    house.tvs[0].is(OFF);
    app.mood(Mood::Fine);
    let all = ["lagoon-tv off", "lagoon-tv on", "lagoon-tv off"];
    assert_eq!(taken(&app, 3).await, all);
    sleep(FAST.once_more * 2).await;
    assert_eq!(app.heard().taken, all);
}

#[tokio::test]
async fn the_first_state_after_a_start_or_a_gap_is_always_said() {
    let app = PretendApp::start(0, KEY).await;
    let house = House::new(&app, &["lagoon-tv"]);
    house.tvs[0].is(ON);
    assert_eq!(taken(&app, 1).await.len(), 1);
    house.tvs[0].is(None);
    sleep(FAST.rest * 3).await;
    assert_eq!(app.heard().taken.len(), 1);
    house.tvs[0].is(ON);
    assert_eq!(taken(&app, 2).await, ["lagoon-tv on"; 2]);
    // It is gone before the TV goes off.
    drop(house);
    let house = House::new(&app, &["lagoon-tv"]);
    house.tvs[0].is(None);
    house.tvs[0].is(OFF);
    let all = ["lagoon-tv on", "lagoon-tv on", "lagoon-tv off"];
    assert_eq!(taken(&app, 3).await, all);
}

#[tokio::test]
async fn a_silent_tv_is_off_after_a_while_and_once() {
    let app = PretendApp::start(0, KEY).await;
    // The second one is never known. The app may still have an "on" from before the start.
    let house = House::new(&app, &["lagoon-tv", "grotto-tv"]);
    let [lagoon, _] = house.tvs.as_slice() else {
        panic!()
    };
    lagoon.is(ON);
    sleep(FAST.silent_after / 2).await;
    // A short gap sends nothing, and the time starts over after it.
    lagoon.is(None);
    sleep(FAST.silent_after / 3).await;
    assert_eq!(app.heard().taken, ["lagoon-tv on"]);
    lagoon.is(ON);
    let all = ["lagoon-tv on", "lagoon-tv on", "grotto-tv off"];
    assert_eq!(taken(&app, 3).await, all);
    let silent = Instant::now();
    lagoon.is(None);
    soon(app.until(|heard| heard.taken.len() > 3)).await;
    assert!(silent.elapsed() >= FAST.silent_after);
    // Once is enough, for both.
    sleep(FAST.silent_after * 2).await;
    let mut all = [&all[..], &["lagoon-tv off"]].concat();
    assert_eq!(app.heard().taken, all);
    lagoon.is(ON);
    all.push("lagoon-tv on");
    assert_eq!(taken(&app, 5).await, all);

    // "Off" has arrived already, so there is nothing to say.
    lagoon.is(OFF);
    all.push("lagoon-tv off");
    assert_eq!(taken(&app, 6).await, all);
    lagoon.is(None);
    sleep(FAST.silent_after * 2).await;
    assert_eq!(app.heard().taken, all);
}

#[tokio::test]
async fn a_tv_that_goes_silent_while_the_app_is_away_is_off() {
    let app = PretendApp::start(0, KEY).await;
    let house = House::new(&app, &["lagoon-tv"]);
    let [tv] = house.tvs.as_slice() else { panic!() };
    tv.is(ON);
    assert_eq!(taken(&app, 1).await, ["lagoon-tv on"]);
    app.mood(Mood::Busy);
    // The "off" is replaced, and the "on" is dropped. What the app has is still the first "on".
    for on in [OFF, ON, None] {
        tv.is(on);
        sleep(FAST.rest).await;
    }
    let off = |heard: &pretend_app::Heard| {
        let last = heard.turned_away.last();
        last.is_some_and(|it| it == "lagoon-tv off")
    };
    sleep(FAST.silent_after).await;
    soon(app.until(off)).await;
    app.mood(Mood::Fine);
    let all = ["lagoon-tv on", "lagoon-tv off"];
    assert_eq!(taken(&app, 2).await, all);
    sleep(FAST.silent_after * 2).await;
    assert_eq!(app.heard().taken, all);
}

#[tokio::test]
async fn after_an_on_without_an_answer_a_silent_tv_ends_as_off() {
    let app = PretendApp::start(0, KEY).await;
    let house = House::new(&app, &["lagoon-tv"]);
    let [tv] = house.tvs.as_slice() else { panic!() };
    tv.is(OFF);
    assert_eq!(taken(&app, 1).await, ["lagoon-tv off"]);
    // This "on" arrives only after the "off" of the silence.
    app.mood(Mood::Late(FAST.silent_after + FAST.answer_within * 3 / 2));
    tv.is(ON);
    sleep(FAST.answer_within / 2).await;
    tv.is(None);
    app.mood(Mood::Fine);
    let all = [
        "lagoon-tv off",
        "lagoon-tv off",
        "lagoon-tv on",
        "lagoon-tv off",
    ];
    assert_eq!(taken(&app, 4).await, all);
    sleep(FAST.silent_after * 2).await;
    assert_eq!(app.heard().taken, all);
}

#[tokio::test]
async fn a_tv_that_changes_all_the_time_gets_a_rest_and_its_last_state_out() {
    let app = PretendApp::start(0, KEY).await;
    let house = House::new(&app, &["lagoon-tv"]);
    let start = Instant::now();
    for change in 0..200 {
        house.tvs[0].is(Some(change % 2 == 0));
        sleep(Duration::from_millis(2)).await;
    }
    let rests = start.elapsed().as_millis() / FAST.rest.as_millis();
    sleep(FAST.rest * 4).await;
    let taken = app.heard().taken;
    assert_eq!(taken.last().unwrap(), "lagoon-tv off");
    assert!(taken.len() > 2, "{taken:?}");
    assert!(taken.len() as u128 <= rests + 2, "{rests} {taken:?}");
}

#[tokio::test]
async fn a_stuck_tv_holds_up_no_other_and_is_one_warning() {
    let app = PretendApp::start(0, KEY).await;
    let house = House::new(&app, &["lagoon-tv", "grotto-tv", "reef-tv"]);
    let [lagoon, grotto, reef] = house.tvs.as_slice() else {
        panic!()
    };
    app.mood_for("lagoon-tv", Mood::Stuck);
    app.mood_for("grotto-tv", Mood::Unknown);
    let start = Instant::now();
    for tv in [lagoon, grotto, reef] {
        tv.is(OFF);
    }
    soon(app.until(|heard| heard.taken == ["reef-tv off"])).await;
    assert!(start.elapsed() < FAST.answer_within);
    assert_eq!(house.warnings(), [false; 0]);
    sleep(FAST.stuck_after * 2).await;
    assert_eq!(house.warnings(), [false]);
    // It says so once, and not that it is over while one still waits.
    app.mood_for("lagoon-tv", Mood::Fine);
    soon(app.until(|heard| heard.taken.len() > 1)).await;
    sleep(FAST.stuck_after).await;
    assert_eq!(house.warnings(), [false; 0]);
    app.mood_for("grotto-tv", Mood::Fine);
    soon(app.until(|heard| heard.taken.iter().any(|it| it == "grotto-tv off"))).await;
    sleep(FAST.rest).await;
    assert_eq!(house.warnings(), [true]);
}

#[test]
fn a_pretend_tv_is_only_what_its_file_says() {
    let file = secret("on");
    assert_eq!(read(&file), ON);
    for (text, on) in [("off\n", OFF), ("", None), ("offline", None), ("On", None)] {
        fs::write(&file, text).unwrap();
        assert_eq!(read(&file), on, "{text}");
    }
    fs::remove_file(&file).unwrap();
    assert_eq!(read(&file), None);
    assert_eq!(read(&std::env::temp_dir()), None);
}

#[test]
fn a_key_that_others_may_read_is_refused_and_no_error_quotes_it() {
    let public = secret(KEY);
    fs::set_permissions(&public, Permissions::from_mode(0o644)).unwrap();
    let two = secret("pearl-7 pearl-8");
    for file in [public, two] {
        let settings = settings::ScreenTime {
            send_to: Address::parse("https://app.example/tv").unwrap(),
            key_file: file.clone(),
            tvs: Vec::new(),
        };
        let error = App::open(&settings, FAST).err().unwrap().to_string();
        assert!(!error.contains("pearl") && !error.contains(KEY), "{error}");
        fs::remove_file(file).unwrap();
    }
}
