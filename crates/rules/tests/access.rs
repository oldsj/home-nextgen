//! Who may do what, for every possible list of permissions.

use rules::access::Devices;
use rules::passes::Purpose;
use rules::{Allowed, Caller, Command, Denied, Kind, Level, Permission, Setting, Turn};

const PERMISSIONS: [Permission; 11] = [
    Permission::Read,
    Permission::Control,
    Permission::SeeLock,
    Permission::Lock,
    Permission::Unlock,
    Permission::UnlockWithPin,
    Permission::Pretend,
    Permission::PassWithPin(Purpose::Cameras),
    Permission::PassWithPin(Purpose::Wall),
    Permission::PassWithPin(Purpose::Family),
    Permission::CheckPasses,
];
const KINDS: [Kind; 6] = [
    Kind::Fan,
    Kind::Light,
    Kind::Plug,
    Kind::Door,
    Kind::Leak,
    Kind::Lock,
];

fn commands() -> [Command; 5] {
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
    ]
}

#[test]
fn every_list_of_permissions_allows_only_what_it_says() {
    for bits in 0..1_u16 << PERMISSIONS.len() {
        let may: Vec<Permission> = PERMISSIONS
            .into_iter()
            .enumerate()
            .filter_map(|(bit, permission)| (bits & (1 << bit) != 0).then_some(permission))
            .collect();
        let caller = Caller::new("somebody", &may, Devices::All);
        let has = |permission| may.contains(&permission);

        for kind in KINDS {
            let lock = kind == Kind::Lock;
            assert_eq!(
                caller.sees(kind),
                has(Permission::Read)
                    && (!lock || has(Permission::Lock) || has(Permission::SeeLock)),
                "{may:?} sees {kind:?}"
            );
            for command in commands() {
                let answer = caller.allow(kind, command);
                let context = format!("{may:?}: {command:?} for {kind:?} gave {answer:?}");
                match &answer {
                    Ok(Allowed::Set(setting)) => {
                        assert!(has(Permission::Control) && !lock, "{context}");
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
                    Err(Denied::Unseen) => assert!(!caller.reaches(kind), "{context}"),
                    // By itself, the right to unlock with a PIN never gives an order.
                    Err(Denied::NeedsPin) => {
                        assert!(lock && command == Command::Turn(Turn::Unlock), "{context}");
                        assert!(has(Permission::UnlockWithPin), "{context}");
                        assert!(
                            has(Permission::Lock) && !has(Permission::Unlock),
                            "{context}"
                        );
                    }
                    // Both of these tell the caller that the device exists.
                    Err(Denied::Forbidden | Denied::WrongKind) => {
                        assert!(caller.reaches(kind), "{context}");
                    }
                }
                if lock && !has(Permission::Lock) {
                    assert!(answer.is_err(), "{context}");
                    let sees = has(Permission::Read) && has(Permission::SeeLock);
                    assert_eq!(answer == Err(Denied::Unseen), !sees, "{context}");
                }
                // The last four are about passes, and no device is behind any of them.
                if may.iter().all(|it| PERMISSIONS[7..].contains(it)) {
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
    ] {
        assert!(everything.allow(kind, command).is_ok(), "{command:?}");
    }
}
