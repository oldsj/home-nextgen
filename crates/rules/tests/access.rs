//! Who may do what, for every possible list of permissions.

use rules::access::Devices;
use rules::passes::Purpose;
use rules::{Allowed, Caller, Command, Denied, Goal, Kind, Level, Permission, Setting, Turn};

const PERMISSIONS: [Permission; 15] = [
    Permission::Read,
    Permission::Control,
    Permission::SeeLock,
    Permission::Lock,
    Permission::Unlock,
    Permission::UnlockWithPin,
    Permission::SeeGarage,
    Permission::OpenGarageWithPin,
    Permission::SeeAlarm,
    Permission::SetAlarm,
    Permission::Pretend,
    Permission::PassWithPin(Purpose::Cameras),
    Permission::PassWithPin(Purpose::Wall),
    Permission::PassWithPin(Purpose::Family),
    Permission::CheckPasses,
];
const KINDS: [Kind; 8] = [
    Kind::Fan,
    Kind::Light,
    Kind::Plug,
    Kind::Door,
    Kind::Leak,
    Kind::Lock,
    Kind::Garage,
    Kind::Alarm,
];

fn commands() -> [Command; 8] {
    [
        Command::Set(Setting::Fan {
            on: Some(true),
            speed: Level::new(40),
        }),
        Command::Set(Setting::Light {
            on: None,
            brightness: Level::new(1),
        }),
        Command::Set(Setting::Plug { on: false }),
        Command::Turn(Turn::Lock),
        Command::Turn(Turn::Unlock),
        Command::Reach(Goal::GarageOpen),
        Command::Reach(Goal::AlarmOn),
        Command::Reach(Goal::AlarmOff),
    ]
}

#[test]
fn every_list_of_permissions_allows_only_what_it_says() {
    for bits in 0..1_u32 << PERMISSIONS.len() {
        let may: Vec<Permission> = PERMISSIONS
            .into_iter()
            .enumerate()
            .filter_map(|(bit, permission)| (bits & (1 << bit) != 0).then_some(permission))
            .collect();
        let caller = Caller::new("somebody", &may, Devices::All);
        let has = |permission| may.contains(&permission);

        for kind in KINDS {
            let lock = kind == Kind::Lock;
            // The rights to see one of these, and to give it orders. The second includes the first.
            let own = match kind {
                Kind::Lock => Some((Permission::SeeLock, Permission::Lock)),
                Kind::Garage => Some((Permission::SeeGarage, Permission::OpenGarageWithPin)),
                Kind::Alarm => Some((Permission::SeeAlarm, Permission::SetAlarm)),
                _ => None,
            };
            assert_eq!(
                caller.sees(kind),
                has(Permission::Read) && own.is_none_or(|(see, order)| has(see) || has(order)),
                "{may:?} sees {kind:?}"
            );
            for command in commands() {
                let answer = caller.allow(kind, command);
                // Only when it is needed: there are very many of these.
                let context = std::fmt::from_fn(|f| {
                    write!(f, "{may:?}: {command:?} for {kind:?} gave {answer:?}")
                });
                match &answer {
                    Ok(Allowed::Set(setting)) => {
                        assert!(has(Permission::Control) && own.is_none(), "{context}");
                        assert_eq!(command, Command::Set(*setting), "{context}");
                        assert_eq!(setting.kind(), kind, "{context}");
                    }
                    Ok(Allowed::Bolt(order)) => {
                        assert!(lock && has(Permission::Lock), "{context}");
                        assert_eq!(command, Command::Turn(order.turn()), "{context}");
                        if order.turn() == Turn::Unlock {
                            assert!(has(Permission::Unlock), "{context}");
                        }
                    }
                    // Whatever the rights are, nothing else comes without a PIN.
                    Ok(Allowed::Goal(order)) => {
                        assert_eq!(order.goal(), Goal::AlarmOn, "{context}");
                        assert_eq!(command, Command::Reach(Goal::AlarmOn), "{context}");
                        assert!(
                            kind == Kind::Alarm && has(Permission::SetAlarm),
                            "{context}"
                        );
                    }
                    Err(Denied::Unseen) => assert!(!caller.reaches(kind), "{context}"),
                    // By itself, a right with a PIN never gives one of these orders.
                    Err(Denied::NeedsPin) => {
                        let may_with_pin = match (kind, command) {
                            (Kind::Lock, Command::Turn(Turn::Unlock)) => {
                                has(Permission::UnlockWithPin)
                                    && has(Permission::Lock)
                                    && !has(Permission::Unlock)
                            }
                            (Kind::Garage, Command::Reach(Goal::GarageOpen)) => {
                                has(Permission::OpenGarageWithPin)
                            }
                            (Kind::Alarm, Command::Reach(Goal::AlarmOff)) => {
                                has(Permission::SetAlarm)
                            }
                            _ => false,
                        };
                        assert!(may_with_pin && caller.takes_pins(), "{context}");
                    }
                    // Both of these tell the caller that the device exists.
                    Err(Denied::Forbidden | Denied::WrongKind) => {
                        assert!(caller.reaches(kind), "{context}");
                    }
                }
                if let Some((see, order)) = own
                    && !has(order)
                {
                    assert!(answer.is_err(), "{context}");
                    let sees = has(Permission::Read) && has(see);
                    assert_eq!(answer == Err(Denied::Unseen), !sees, "{context}");
                }
                // The last four are about passes, and no device is behind any of them.
                if may.iter().all(|it| PERMISSIONS[11..].contains(it)) {
                    assert_eq!(answer, Err(Denied::Unseen), "{context}");
                }
            }
        }
    }
}

#[test]
fn the_right_permissions_are_enough() {
    let everything = Caller::new("captain", &PERMISSIONS, Devices::All);
    for (kind, command) in [
        (Kind::Fan, commands()[0]),
        (Kind::Light, commands()[1]),
        (Kind::Plug, commands()[2]),
        (Kind::Lock, commands()[3]),
        (Kind::Lock, commands()[4]),
        (Kind::Alarm, commands()[6]),
    ] {
        assert!(everything.allow(kind, command).is_ok(), "{command:?}");
    }
    for (kind, command) in [(Kind::Garage, commands()[5]), (Kind::Alarm, commands()[7])] {
        assert_eq!(everything.allow(kind, command), Err(Denied::NeedsPin));
    }
}
