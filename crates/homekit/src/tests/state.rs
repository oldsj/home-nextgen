//! What must stay the same between two runs.

use std::{fs, os::unix::fs::PermissionsExt, sync::Arc};

use sha2::{Digest, Sha256};

use super::{CODE, Folder, Rig, accessories, controller::Person, create_state, info};
use crate::{
    Bridge, Config, Error, SetupCode,
    accessory::Database,
    forget_controllers,
    store::{Store, hex::encode},
};

#[test]
fn a_state_file_that_isnt_right_is_refused_and_left_alone() {
    let folder = Folder::new();
    let path = folder.state_file();
    assert!(Store::open(&path).is_err()); // no file: no silent new identity
    create_state(&path).unwrap();
    assert!(create_state(&path).is_err());
    let good = fs::read(&path).unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(Store::open(&path).is_ok());

    let mut damaged: Vec<Vec<u8>> = (0..good.len() - 1)
        .step_by(7)
        .map(|size| good[..size].to_vec())
        .collect();
    for at in 0..good.len() - 1 {
        let mut bytes = good.clone();
        bytes[at] ^= 1;
        damaged.push(bytes);
    }
    for bytes in damaged {
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(Store::open(&path), Err(Error::State(_))));
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    // Whole, but from another version, or with something in it that this one doesn't know.
    let json = str::from_utf8(good.split(|byte| *byte == b'\n').next().unwrap()).unwrap();
    for (old, new) in [("\"version\":1", "\"version\":2"), ("{", "{\"more\":1,")] {
        let other = json.replacen(old, new, 1);
        assert_ne!(other, json);
        let checksum = encode(&Sha256::digest(&other));
        fs::write(&path, format!("{other}\n{checksum}\n")).unwrap();
        assert!(matches!(Store::open(&path), Err(Error::State(_))), "{new}");
    }

    fs::write(&path, &good).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(matches!(Store::open(&path), Err(Error::State(_))));
}

#[tokio::test]
async fn what_cant_be_saved_doesnt_happen() {
    let rig = Rig::new().await;
    rig.let_in("owner", true);
    let folder =
        |mode| fs::set_permissions(&rig.folder.0, fs::Permissions::from_mode(mode)).unwrap();
    let guest = Person::new("guest");
    let pairing = crate::store::Pairing {
        id: guest.id.clone(),
        key: guest.public(),
        admin: false,
    };
    // Nothing can be made in it, or it can't be opened to make the change last.
    for mode in [0o500, 0o300] {
        let changes: [&dyn Fn(&mut Store) -> bool; 3] = [
            &|store| store.add(pairing.clone()).is_err(),
            &|store| store.remove("owner").is_err(),
            &|store| store.count_setup().is_err(),
        ];
        for change in changes {
            let before = fs::read(rig.folder.state_file()).unwrap();
            folder(mode);
            let refused = change(&mut rig.bridge.shared.access.store());
            folder(0o700);
            assert!(refused);
            assert_eq!(rig.ids(), ["owner"]);
            let after = fs::read(rig.folder.state_file()).unwrap();
            assert!(after == before, "a refused change was saved");
        }
    }
    assert_eq!(rig.restart().await.ids(), ["owner"]);
}

/// The power went off just before the new file took the place of the old one.
#[tokio::test]
async fn a_save_that_was_cut_short_doesnt_stop_the_next() {
    let rig = Rig::new().await;
    rig.let_in("owner", true);
    rig.let_in("guest", false);
    fs::write(rig.folder.0.join("homekit.json.new"), "half of i").unwrap();
    rig.bridge.shared.access.store().remove("guest").unwrap();
    assert_eq!(rig.restart().await.ids(), ["owner"]);
}

/// Otherwise the one that saves last brings back whom the other one removed.
#[tokio::test]
async fn a_state_file_belongs_to_one_program_at_a_time() {
    let rig = Rig::new().await;
    rig.let_in("owner", true);
    let file = rig.folder.state_file();
    assert!(matches!(forget_controllers(&file), Err(Error::State(_))));
    let code = SetupCode::new(CODE).unwrap();
    let config = Config::new(info("Bridge"), code, ([127, 0, 0, 1], 0).into(), &file);
    let second = Bridge::start(config, &accessories(), Arc::clone(&rig.toys)).await;
    assert!(matches!(second, Err(Error::State(_))));
    assert_eq!(rig.ids(), ["owner"]);

    let super::Rig { bridge, folder, .. } = rig;
    drop(bridge);
    forget_controllers(&folder.state_file()).unwrap();
    let store = Store::open(&folder.state_file()).unwrap();
    assert!(!store.paired());
}

/// Apple Home hangs rooms and scenes on these. A number may be added, but never changed.
#[test]
fn ids_never_change() {
    let mut all = accessories();
    all.push(crate::Accessory {
        id: 6,
        info: info("Outlet"),
        kind: crate::Kind::Outlet,
    });
    all.push(crate::Accessory {
        id: 7,
        info: info("Switch"),
        kind: crate::Kind::Switch,
    });
    let list = Database::new(&info("Bridge"), &all)
        .unwrap()
        .to_json(|_| serde_json::Value::Null);
    let mut ids = String::new();
    for accessory in list["accessories"].as_array().unwrap() {
        ids += &format!("{}:", accessory["aid"]);
        for service in accessory["services"].as_array().unwrap() {
            ids += &format!(" {}={}", service["iid"], service["type"].as_str().unwrap());
            for it in service["characteristics"].as_array().unwrap() {
                ids += &format!(" {}={}", it["iid"], it["type"].as_str().unwrap());
            }
        }
        ids += "\n";
    }
    let same = "1=3E 2=14 3=20 4=21 5=23 6=30 7=52";
    let wanted = format!(
        "1: {same} 8=A2 9=37\n\
         2: {same} 10=43 11=25 12=8\n\
         3: {same} 20=B7 21=B0 22=29\n\
         4: {same} 50=80 51=6A\n\
         5: {same} 60=45 61=1D 62=1E\n\
         6: {same} 30=47 31=25 32=26\n\
         7: {same} 40=49 41=25\n"
    );
    assert_eq!(ids, wanted);
}

#[test]
fn the_config_number_changes_only_with_the_accessories() {
    let folder = Folder::new();
    create_state(&folder.state_file()).unwrap();
    let number = |accessories: &[crate::Accessory]| {
        let layout = Database::new(&info("Bridge"), accessories)
            .unwrap()
            .layout();
        Store::open(&folder.state_file())
            .unwrap()
            .config_number(layout)
            .unwrap()
    };
    let mut all = accessories();
    let first = number(&all);
    assert_eq!(number(&all), first);
    let last = all.pop().unwrap();
    assert_eq!(number(&all), first + 1);
    all.push(last);
    assert_eq!(number(&all), first + 2);

    let duplicate = all[0].clone();
    all.push(duplicate);
    assert!(Database::new(&info("Bridge"), &all).is_err());
}
