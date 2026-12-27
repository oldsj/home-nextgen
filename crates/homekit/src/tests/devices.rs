//! What a controller does all day, and what it hears when a device doesn't answer.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use super::{CODE, DOOR, FAN, LIGHT, LOCK, Mood, Rig, controller::Person};
use crate::{Contact, Leak, LockState, LockTarget, Property, Refusal, State, server::Limits};

const LIGHT_ON: (u64, u64) = (LIGHT, 11);
const LOCK_TARGET: (u64, u64) = (LOCK, 62);

fn value_of(list: &Value, aid: u64, iid: u64) -> Value {
    let find = |list: &Value, key: &str, id: u64| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|item| item[key] == id)
            .unwrap()
            .clone()
    };
    let accessory = find(&list["accessories"], "aid", aid);
    let all = accessory["services"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|it| it["characteristics"].as_array().unwrap());
    find(&all.cloned().collect(), "iid", iid)["value"].clone()
}

#[tokio::test]
async fn from_setup_to_control() {
    let rig = Rig::new().await;
    let owner = Person::new("owner");
    assert_eq!(
        rig.line()
            .await
            .json("POST", "/identify", &json!({}))
            .await
            .0,
        204
    );
    assert_eq!(*rig.toys.identified.lock().unwrap(), [1]);
    let mut line = rig.line().await;
    line.set_up(&owner, CODE).await.unwrap();
    line.verify(&owner).await.unwrap(); // on the same connection, or on a new one after a restart
    drop(line);
    let rig = rig.restart().await;
    let mut line = rig.session(&owner).await;

    let (status, list) = line.get("/accessories").await;
    assert_eq!(
        (status, list["accessories"].as_array().unwrap().len()),
        (200, 5)
    );
    assert_eq!(value_of(&list, 1, 9), "1.1.0");
    assert_eq!(value_of(&list, LIGHT, 12), 80);
    assert_eq!(value_of(&list, LOCK, 61), 1);

    let body = json!({ "characteristics": [
        { "aid": LIGHT, "iid": 11, "value": 1 }, { "aid": LIGHT, "iid": 12, "value": 42 },
        { "aid": FAN, "iid": 21, "value": true }, { "aid": FAN, "iid": 22, "value": 33.4 },
        { "aid": FAN, "iid": 2, "value": true },
    ] });
    assert_eq!(
        line.json("PUT", "/characteristics", &body).await,
        (204, Value::Null)
    );
    let mut writes = rig.toys.writes();
    writes.sort_by_key(|(id, _)| *id); // each accessory's own are in order
    let wanted = [
        State::On(true),
        State::Brightness(42),
        State::Active(true),
        State::Speed(33),
    ];
    assert_eq!(
        writes.iter().map(|(_, state)| *state).collect::<Vec<_>>(),
        wanted
    );
    // Each accessory gets its own at once: "off" and "speed 0" are one order, not two.
    let mut together = rig.toys.together.lock().unwrap().clone();
    together.sort_by_key(|(id, _)| *id);
    assert_eq!(
        together,
        [(LIGHT, wanted[..2].to_vec()), (FAN, wanted[2..].to_vec())]
    );
    assert_eq!(*rig.toys.identified.lock().unwrap(), [FAN]);
    let (status, body) = line.get("/characteristics?id=2.11,3.22,4.51").await;
    let wanted = json!({ "characteristics": [
        { "aid": 2, "iid": 11, "value": true }, { "aid": 3, "iid": 22, "value": 33 },
        { "aid": 4, "iid": 51, "value": 0 },
    ] });
    assert_eq!((status, body), (200, wanted));
}

#[tokio::test]
async fn the_same_property_twice_is_two_writes() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let mut line = rig.session(&owner).await;
    let body = json!({ "characteristics": [
        { "aid": FAN, "iid": 21, "value": true }, { "aid": FAN, "iid": 22, "value": 40 },
        { "aid": FAN, "iid": 21, "value": false },
    ] });
    assert_eq!(line.json("PUT", "/characteristics", &body).await.0, 204);
    let on = vec![State::Active(true), State::Speed(40)];
    assert_eq!(
        *rig.toys.together.lock().unwrap(),
        [(FAN, on), (FAN, vec![State::Active(false)])]
    );
}

#[tokio::test]
async fn changes_reach_those_who_follow_but_not_who_made_them() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let (mut one, mut two) = (rig.session(&owner).await, rig.session(&owner).await);
    for line in [&mut one, &mut two] {
        let body = json!({ "characteristics": [
            { "aid": LIGHT, "iid": 11, "ev": true }, { "aid": DOOR, "iid": 51, "ev": true },
        ] });
        assert_eq!(line.json("PUT", "/characteristics", &body).await.0, 204);
    }
    assert_eq!(one.write(LIGHT_ON, json!(true)).await, 0);
    rig.bridge.changed(LIGHT, State::On(true)).unwrap();
    let light = json!({ "characteristics": [{ "aid": LIGHT, "iid": 11, "value": true }] });
    assert_eq!(two.event().await, light);
    rig.bridge.changed(FAN, State::Speed(10)).unwrap(); // nobody follows it
    rig.bridge
        .changed(DOOR, State::Contact(Contact::Open))
        .unwrap();
    let door = json!({ "characteristics": [{ "aid": DOOR, "iid": 51, "value": 1 }] });
    assert_eq!(one.event().await, door); // and so nothing about its own change to the light
    assert_eq!(two.event().await, door);

    let stop = json!({ "characteristics": [{ "aid": DOOR, "iid": 51, "ev": false }] });
    assert_eq!(one.json("PUT", "/characteristics", &stop).await.0, 204);
    rig.bridge
        .changed(DOOR, State::Contact(Contact::Closed))
        .unwrap();
    rig.bridge.changed(LIGHT, State::On(false)).unwrap();
    assert_eq!(one.event().await["characteristics"][0]["value"], false);
    assert!(rig.bridge.changed(LIGHT, State::Speed(1)).is_err());
}

/// The lock takes a new target only in time, once, and with the number that was agreed on.
#[tokio::test]
async fn a_late_or_repeated_request_doesnt_open_the_lock() {
    // One that Apple's controller sent. It fits neither a signed 64-bit number nor a float.
    const PID: u64 = 17_648_419_804_431_800_014;
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let (mut line, mut other) = (rig.session(&owner).await, rig.session(&owner).await);
    let open = |pid: u64| json!({ "characteristics": [{ "aid": LOCK, "iid": 62, "value": 0 }], "pid": pid });
    let refused = json!({ "characteristics": [{ "aid": LOCK, "iid": 62, "status": -70410 }] });
    let refused = (207, refused);
    let prepare = |ttl: u64| json!({ "ttl": ttl, "pid": PID });

    assert_eq!(line.write(LOCK_TARGET, json!(0)).await, -70410);
    let not_prepared = line.json("PUT", "/characteristics", &open(PID)).await;
    assert_eq!(not_prepared, refused);

    let prepared = line.json("PUT", "/prepare", &prepare(5000)).await;
    assert_eq!(prepared, (200, json!({ "status": 0 })));
    let another_session = other.json("PUT", "/characteristics", &open(PID)).await;
    assert_eq!(another_session, refused);
    let another_number = line.json("PUT", "/characteristics", &open(PID + 1)).await;
    assert_eq!(another_number, refused);
    let used_up = line.json("PUT", "/characteristics", &open(PID)).await;
    assert_eq!(used_up, refused);

    line.json("PUT", "/prepare", &prepare(20)).await;
    sleep(Duration::from_millis(40)).await;
    let late = line.json("PUT", "/characteristics", &open(PID)).await;
    assert_eq!(late, refused);
    assert!(rig.toys.writes().is_empty());

    line.json("PUT", "/prepare", &prepare(5000)).await;
    let in_time = line.json("PUT", "/characteristics", &open(PID)).await;
    assert_eq!(in_time.0, 204);
    let again = line.json("PUT", "/characteristics", &open(PID)).await;
    assert_eq!(again, refused);
    assert_eq!(
        rig.toys.writes(),
        [(LOCK, State::LockTarget(LockTarget::Unlocked))]
    );
}

#[tokio::test]
async fn nobody_can_prepare_to_open_the_lock_much_later() {
    let rig = Rig::with(Limits {
        timed_write: Duration::from_millis(20),
        ..super::limits()
    })
    .await;
    let owner = rig.let_in("owner", true);
    let mut line = rig.session(&owner).await;
    for ttl in [5000, u64::MAX] {
        let prepared = line
            .json("PUT", "/prepare", &json!({ "ttl": ttl, "pid": 1 }))
            .await;
        assert_eq!(prepared.0, 200);
        sleep(Duration::from_millis(40)).await;
        let open = json!({ "characteristics": [{ "aid": LOCK, "iid": 62, "value": 0 }], "pid": 1 });
        assert_eq!(line.json("PUT", "/characteristics", &open).await.0, 207);
    }
    assert!(rig.toys.writes().is_empty());
}

/// The one that matters most: a lock nobody knows about must never look locked.
#[test]
fn every_state_has_its_own_number() {
    let numbers = [
        (State::Lock(LockState::Unlocked), 0),
        (State::Lock(LockState::Locked), 1),
        (State::Lock(LockState::Jammed), 2),
        (State::Lock(LockState::Unknown), 3),
        (State::LockTarget(LockTarget::Unlocked), 0),
        (State::LockTarget(LockTarget::Locked), 1),
        (State::Contact(Contact::Closed), 0),
        (State::Contact(Contact::Open), 1),
        (State::Leak(Leak::Dry), 0),
        (State::Leak(Leak::Wet), 1),
        (State::Fault(false), 0),
        (State::Fault(true), 1),
    ];
    for (state, number) in numbers {
        assert_eq!(state.to_json(), json!(number), "{state:?}");
    }
    for (value, target) in [
        (json!(0), LockTarget::Unlocked),
        (json!(1), LockTarget::Locked),
        (json!(false), LockTarget::Unlocked),
        (json!(true), LockTarget::Locked),
    ] {
        let state = State::from_json(Property::LockTarget, &value);
        assert_eq!(state, Some(State::LockTarget(target)));
    }
}

/// Controllers read everything first and then say what they follow. The door may open in between.
#[tokio::test]
async fn a_change_between_reading_and_following_isnt_lost() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let mut line = rig.session(&owner).await;
    rig.bridge.changed(LIGHT, State::On(true)).unwrap(); // old news by the time it reads
    line.get("/accessories").await;
    let open = State::Contact(Contact::Open);
    rig.bridge.changed(DOOR, open).unwrap();
    assert_eq!(line.get("/characteristics?id=3.21").await.0, 200);
    assert!(line.events.is_empty(), "it doesn't follow anything yet");
    let follow = json!({ "characteristics": [
        { "aid": LIGHT, "iid": 11, "ev": true }, { "aid": DOOR, "iid": 51, "ev": true },
    ] });
    assert_eq!(line.json("PUT", "/characteristics", &follow).await.0, 204);
    let door = json!({ "characteristics": [{ "aid": DOOR, "iid": 51, "value": 1 }] });
    assert_eq!(line.event().await, door);

    // Who never read anything isn't told old news either.
    let mut other = rig.session(&owner).await;
    assert_eq!(other.json("PUT", "/characteristics", &follow).await.0, 204);
    assert_eq!(other.get("/characteristics?id=3.21").await.0, 200);
    assert!(other.events.is_empty(), "{:?}", other.events);

    // It just heard that the lock doesn't answer. What the lock was before that isn't news.
    line.get("/characteristics?id=5.61").await;
    let locked = State::Lock(LockState::Locked);
    rig.bridge.changed(LOCK, locked).unwrap();
    let silent = Mood::Refuses(Refusal::Unreachable);
    rig.toys.moods.lock().unwrap().insert(LOCK, silent);
    assert_eq!(line.get("/characteristics?id=5.61").await.0, 207);
    let follow = json!({ "characteristics": [{ "aid": LOCK, "iid": 61, "ev": true }] });
    assert_eq!(line.json("PUT", "/characteristics", &follow).await.0, 204);
    for _ in 0..2 {
        assert_eq!(line.get("/characteristics?id=3.21").await.0, 200);
    }
    assert!(line.events.is_empty(), "{:?}", line.events);
}

/// A controller that was told "no answer" doesn't know the state any more, so it hears it again.
#[tokio::test]
async fn a_device_that_answers_again_is_heard_even_if_nothing_changed() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let mut line = rig.session(&owner).await;
    let follow = json!({ "characteristics": [{ "aid": LOCK, "iid": 61, "ev": true }] });
    line.json("PUT", "/characteristics", &follow).await;
    assert_eq!(line.get("/characteristics?id=5.61").await.0, 200);
    for mood in [Mood::Refuses(Refusal::Unreachable), Mood::Panics] {
        rig.toys.moods.lock().unwrap().insert(LOCK, mood);
        assert_eq!(line.get("/characteristics?id=5.61").await.0, 207);
        let locked = State::Lock(LockState::Locked);
        rig.bridge.changed(LOCK, locked).unwrap();
        assert_eq!(line.event().await["characteristics"][0]["value"], 1);
    }
}

/// Writes to one device wait for each other. Those that waited too long, or whose sender was removed, aren't
/// begun.
#[tokio::test]
async fn a_long_list_of_writes_ends_with_its_time_or_its_sender() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let mut line = rig.session(&owner).await;
    let slow = |id, millis| {
        let mood = Mood::Slow(Duration::from_millis(millis));
        rig.toys.moods.lock().unwrap().insert(id, mood);
    };
    let list = |place: (u64, u64)| {
        let write = |n| json!({ "aid": place.0, "iid": place.1, "value": n % 2 });
        json!({ "characteristics": (0..20).map(write).collect::<Vec<_>>(), "pid": 1 })
    };
    let last = |answer: &Value| answer["characteristics"][19]["status"].clone();

    slow(LOCK, 60);
    line.json("PUT", "/prepare", &json!({ "ttl": 100, "pid": 1 }))
        .await;
    let (_, answer) = line
        .json("PUT", "/characteristics", &list(LOCK_TARGET))
        .await;
    assert_eq!(last(&answer), -70410);
    let in_time = rig.toys.writes().len();
    assert!(in_time <= 2, "the lock moved after its time: {in_time}");

    slow(LIGHT, 100); // and a device has 300 ms
    line.json("PUT", "/prepare", &json!({ "ttl": 9000, "pid": 1 }))
        .await;
    let (_, answer) = line.json("PUT", "/characteristics", &list(LIGHT_ON)).await;
    assert_eq!(last(&answer), -70403);
    let so_far = rig.toys.writes().len();
    assert!(so_far < 8, "{so_far}");

    line.json("PUT", "/prepare", &json!({ "ttl": 9000, "pid": 1 }))
        .await;
    let body = list(LIGHT_ON).to_string();
    line.send("PUT", "/characteristics", body.as_bytes()).await;
    sleep(Duration::from_millis(50)).await;
    rig.bridge.shared.access.store().remove("owner").unwrap();
    assert!(line.hung_up().await);
    assert!(rig.toys.writes().len() < so_far + 3); // the one that had begun
}

/// Following ends with the connection, and whoever was refused hears what it still is.
#[tokio::test]
async fn a_new_connection_follows_nothing_and_a_refusal_can_be_put_right() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let mut line = rig.session(&owner).await;
    let follow = json!({ "characteristics": [{ "aid": LIGHT, "iid": 11, "ev": true }] });
    assert_eq!(line.json("PUT", "/characteristics", &follow).await.0, 204);
    assert_eq!(
        line.get("/characteristics?id=2.11").await.1["characteristics"][0]["value"],
        false
    );
    rig.toys
        .moods
        .lock()
        .unwrap()
        .insert(LIGHT, Mood::Refuses(Refusal::NotNow));
    assert_eq!(line.write(LIGHT_ON, json!(true)).await, -70412);
    rig.bridge.changed(LIGHT, State::On(false)).unwrap();
    assert_eq!(line.event().await["characteristics"][0]["value"], false);

    drop(line);
    let mut line = rig.session(&owner).await;
    rig.bridge.changed(LIGHT, State::On(true)).unwrap();
    for _ in 0..2 {
        assert_eq!(line.get("/characteristics?id=3.21").await.0, 200);
    }
    assert!(line.events.is_empty());
}

#[tokio::test]
async fn a_device_that_doesnt_answer_has_no_state_and_holds_up_nobody() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let mut line = rig.session(&owner).await;
    let moods = [
        (Mood::Refuses(Refusal::Unreachable), -70402),
        (Mood::Refuses(Refusal::Busy), -70403),
        (Mood::Refuses(Refusal::NotNow), -70412),
        (Mood::Hangs, -70408),
        (Mood::Panics, -70402),
    ];
    for (mood, status) in moods {
        rig.toys
            .moods
            .lock()
            .unwrap()
            .extend([(DOOR, mood), (LIGHT, mood)]);
        let read = timeout(
            Duration::from_secs(1),
            line.get("/characteristics?id=4.51,3.21"),
        )
        .await
        .unwrap();
        let wanted = json!({ "characteristics": [
            { "aid": DOOR, "iid": 51, "status": status }, { "aid": FAN, "iid": 21, "status": 0, "value": 0 },
        ] });
        assert_eq!(read, (207, wanted));
        // Not "closed", which is what 0 would say.
        let list = line.get("/accessories").await.1;
        assert_eq!(
            (value_of(&list, DOOR, 51), value_of(&list, FAN, 22)),
            (Value::Null, json!(50))
        );

        let body = json!({ "characteristics": [
            { "aid": LIGHT, "iid": 11, "value": true }, { "aid": FAN, "iid": 22, "value": 50 },
        ] });
        let wanted = json!({ "characteristics": [
            { "aid": LIGHT, "iid": 11, "status": status }, { "aid": FAN, "iid": 22, "status": 0 },
        ] });
        assert_eq!(
            line.json("PUT", "/characteristics", &body).await,
            (207, wanted)
        );
    }
    assert!(rig.toys.writes().iter().all(|(id, _)| *id == FAN));
    // An answer to another question isn't one.
    rig.toys.moods.lock().unwrap().clear();
    let property = State::Contact(Contact::Open).property();
    rig.toys
        .states
        .lock()
        .unwrap()
        .insert((DOOR, property), State::Lock(LockState::Locked));
    assert_eq!(
        line.get("/characteristics?id=4.51").await.1["characteristics"][0]["status"],
        -70402
    );
}

#[tokio::test]
async fn requests_that_make_no_sense_change_nothing() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let mut line = rig.session(&owner).await;
    let writes = [
        ((LIGHT, 12), json!(101), -70410),
        ((LIGHT, 12), json!(-1), -70410),
        ((LIGHT, 11), json!("on"), -70410),
        ((LIGHT, 11), json!(2), -70410),
        ((LIGHT, 11), json!(null), -70410),
        ((LOCK, 62), json!(null), -70410),
        ((LOCK, 61), json!(0), -70404),
        ((DOOR, 51), json!(0), -70404),
        ((LIGHT, 5), json!("a name"), -70404),
        ((LIGHT, 99), json!(true), -70409),
        ((99, 11), json!(true), -70409),
    ];
    for (place, value, status) in writes {
        assert_eq!(
            line.write(place, value.clone()).await,
            status,
            "{place:?} {value}"
        );
    }
    let follow = json!({ "characteristics": [{ "aid": LIGHT, "iid": 5, "ev": true }] });
    assert_eq!(
        line.json("PUT", "/characteristics", &follow).await.1["characteristics"][0]["status"],
        -70406
    );
    assert_eq!(
        line.get("/characteristics?id=2.2,2.99").await.1["characteristics"][0]["status"],
        -70405
    );
    let bodies = [
        "",
        "{",
        "[]",
        "null",
        "{\"characteristics\":7}",
        "{\"characteristics\":[{\"aid\":-1,\"iid\":1}]}",
    ];
    for body in bodies {
        for path in ["/characteristics", "/prepare"] {
            line.send("PUT", path, body.as_bytes()).await;
            assert_eq!(line.reply().await.unwrap().0, 400, "{path} {body}");
        }
    }
    for path in [
        "/characteristics",
        "/characteristics?id=",
        "/characteristics?id=2",
        "/characteristics?id=2.x",
    ] {
        assert_eq!(line.get(path).await.0, 400, "{path}");
    }
    assert_eq!(line.get("/other").await.0, 404);
    assert!(rig.toys.writes().is_empty());
}
