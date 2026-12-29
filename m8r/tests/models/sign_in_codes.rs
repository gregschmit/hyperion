use std::{
    net::IpAddr,
    time::{Duration as Elapsed, Instant},
};

use chrono::{Duration, Utc};
use hmac::{Hmac, Mac};
use loco_rs::prelude::*;
use m8r::{
    app::App,
    models::{
        passkeys, sessions,
        sign_in_codes::{
            self, typed, Model, Tries, LENGTH, LETTERS, LIFETIME, LIVE, TRIES, TRIES_OF_ONE,
        },
    },
};
use serial_test::serial;
use sha2::{Digest, Sha256};
use tokio::task::JoinSet;

const SECRET: &str = "the secret of these tests";

async fn rows(db: &DatabaseConnection) -> Vec<Model> {
    let all = sign_in_codes::Entity::find().order_by_asc(sign_in_codes::Column::Id);
    all.all(db).await.unwrap()
}

/// A code that isn't `code`: its first letter is another one.
fn another(code: &str) -> String {
    let first = if code.starts_with('b') { "c" } else { "b" };
    format!("{first}{}", &code[1..])
}

#[test]
fn a_code_has_35_bits_and_few_wrong_ones_get_a_check() {
    // The letters of a keyboard's first layer, with no vowel, each one time.
    assert_eq!(LETTERS.len(), 21);
    assert!(LETTERS.chars().all(|c| c.is_ascii_lowercase()));
    assert!(!LETTERS.chars().any(|c| "aeiou".contains(c)));
    let mut letters: Vec<char> = LETTERS.chars().collect();
    letters.dedup();
    assert_eq!(letters.len(), 21);

    let codes = 21_u64.pow(u32::try_from(LENGTH).unwrap());
    assert_eq!(codes, 37_822_859_361);
    assert!(codes > 1 << 35);
    assert_eq!(LIFETIME.num_minutes(), 10);
    // What the README's "Security" says: in the time that a code works, a stranger gets 50
    // guesses at it, so 1 chance in 756 million. With every code that can work at once,
    // 1 in 75 million.
    assert_eq!((TRIES, TRIES_OF_ONE, LIVE), (50, 5, 10));
    assert_eq!(codes / TRIES as u64, 756_457_187);
    assert_eq!(codes / (TRIES as u64 * LIVE), 75_645_718);
}

#[test]
fn what_someone_typed_is_read_as_a_code_is_written() {
    assert_eq!(typed("kfmt-wrpx"), "kfmtwrpx");
    assert_eq!(typed("  KFMT wrpx\n"), "kfmtwrpx");
    assert_eq!(typed("Kf Mt - Wr Px"), "kfmtwrpx");
    // No code has an `i` or a `1`: someone read an `l` wrong.
    assert_eq!(typed("kfmI-wr1i"), "kfmlwrll");
    // The rest stays what it is, and is no code.
    assert_eq!(typed("kfmt_wrpx"), "kfmt_wrpx");
    assert_eq!(typed(""), "");
}

#[tokio::test]
#[serial]
async fn a_code_is_shown_once_and_kept_as_its_seal() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let now = Utc::now();

    let code = Model::create(db, SECRET, None).await.unwrap();
    // Two groups of four letters, as `kfmt-wrpx`.
    let groups: Vec<&str> = code.split('-').collect();
    assert_eq!(groups.len(), 2, "the code's shape");
    assert!(groups.iter().all(|group| group.len() == LENGTH / 2));
    assert!(typed(&code).chars().all(|c| LETTERS.contains(c)));
    assert_eq!(typed(&code).len(), LENGTH);

    let row = rows(db).await.remove(0);
    assert!(row.used_at.is_none());
    let lasts = row.expires_at.to_utc() - now;
    assert!(lasts <= LIFETIME + Duration::seconds(10) && lasts > LIFETIME - Duration::seconds(10));
    // The row keeps an HMAC-SHA256 under m8r's secret: 43 characters, which aren't the code
    // and aren't its plain digest, in either way of writing it.
    assert_eq!(row.digest.len(), 43);
    let kept = format!("{row:?}");
    assert!(!kept.contains(&code) && !kept.contains(&typed(&code)));
    for written in [code.clone(), typed(&code)] {
        let plain = Sha256::digest(written.as_bytes());
        assert_ne!(row.digest, format!("{plain:x}"));
        assert_ne!(
            row.digest,
            base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, plain)
        );
    }
    // Nor is it the secret's bare HMAC of the code: the seal's first words keep it apart
    // from anything else that the secret signs.
    let mut bare = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
    bare.update(typed(&code).as_bytes());
    let bare = bare.finalize().into_bytes();
    assert_ne!(
        row.digest,
        base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, bare)
    );
    // So without the secret, the code opens nothing, and nobody can try codes against the
    // row.
    assert!(Model::sign_in(db, "another secret", &code)
        .await
        .unwrap()
        .is_none());
    assert!(Model::sign_in(db, SECRET, &code).await.unwrap().is_some());

    // Each code is another one.
    let second = Model::create(db, SECRET, None).await.unwrap();
    assert_ne!(second, code);
}

#[tokio::test]
#[serial]
async fn a_code_works_one_time_however_it_is_typed() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;

    let code = Model::create(db, SECRET, None).await.unwrap();
    // As a phone's keyboard may make it: capitals, a space for the hyphen, spaces around.
    let as_typed = format!("  {} ", code.to_uppercase().replace('-', " "));
    // It starts a session, and gives the id for the session's cookie with the row: a
    // sign-in code's session, which has no passkey yet. It also says who made the code:
    // the command line made this one.
    let used = Model::sign_in(db, SECRET, &as_typed)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(used.session_id, None);
    let (id, session) = used.started;
    let found = sessions::Model::of(db, &id).await.unwrap().unwrap();
    assert_eq!(found.id, session.id);
    assert!(session.by_code && session.passkey_id.is_none());
    let row = rows(db).await.remove(0);
    assert!(row.used_at.is_some());
    // It's spent, however it comes again, and starts no second session.
    for again in [as_typed.as_str(), code.as_str(), &typed(&code)] {
        assert!(Model::sign_in(db, SECRET, again).await.unwrap().is_none());
    }
    assert_eq!(sessions::Entity::find().all(db).await.unwrap().len(), 1);
}

#[tokio::test]
#[serial]
async fn a_code_is_spent_and_its_session_starts_together_or_not_at_all() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let code = Model::create(db, SECRET, None).await.unwrap();

    // The database takes no session's row, as when it fails after the code is marked.
    let no_session = "CREATE TRIGGER no_session BEFORE INSERT ON sessions
                      BEGIN SELECT RAISE(ABORT, 'no session starts now'); END";
    db.execute_unprepared(no_session).await.unwrap();
    let failed = Model::sign_in(db, SECRET, &code).await;
    db.execute_unprepared("DROP TRIGGER no_session")
        .await
        .unwrap();
    assert!(failed.is_err());

    // Then the code isn't spent either: the two are one transaction. So nothing gets
    // between them, and what ends every code and every session meets both or neither.
    assert!(rows(db).await[0].used_at.is_none());
    assert!(sessions::Entity::find().all(db).await.unwrap().is_empty());
    // The code works when a session can start.
    assert!(Model::sign_in(db, SECRET, &code).await.unwrap().is_some());
    assert!(rows(db).await[0].used_at.is_some());
    assert_eq!(sessions::Entity::find().all(db).await.unwrap().len(), 1);
}

#[tokio::test]
#[serial]
async fn a_wrong_code_ends_no_right_one() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let code = Model::create(db, SECRET, None).await.unwrap();
    let earlier = Model::create(db, SECRET, None).await.unwrap();

    let longer = format!("{code}b");
    for wrong in [
        another(&code).as_str(),
        &code[..code.len() - 1],
        longer.as_str(),
        "",
        "-",
        "kfmt-wrpx-kfmt",
        "' OR 1=1 --",
        "%%%%-%%%%",
        "éééé-éééé",
    ] {
        assert!(
            Model::sign_in(db, SECRET, wrong).await.unwrap().is_none(),
            "{wrong}"
        );
    }
    assert!(rows(db).await.iter().all(|row| row.used_at.is_none()));

    // Both still work: a new code doesn't end one that was made before, and a wrong try
    // ends none.
    assert!(Model::sign_in(db, SECRET, &earlier)
        .await
        .unwrap()
        .is_some());
    assert!(Model::sign_in(db, SECRET, &code).await.unwrap().is_some());
}

#[tokio::test]
#[serial]
async fn a_code_stops_working_after_ten_minutes() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let code = Model::create(db, SECRET, None).await.unwrap();
    let live = Model::create(db, SECRET, None).await.unwrap();

    let mut row = rows(db).await.remove(0).into_active_model();
    row.expires_at = Set((Utc::now() - Duration::seconds(1)).into());
    row.update(db).await.unwrap();

    assert!(Model::sign_in(db, SECRET, &code).await.unwrap().is_none());
    assert!(rows(db).await[0].used_at.is_none());
    assert!(Model::sign_in(db, SECRET, &live).await.unwrap().is_some());

    // The rows of the codes whose time is over go, used or not. The others stay until
    // then, used or not.
    let unused = Model::create(db, SECRET, None).await.unwrap();
    let old = Model::create(db, SECRET, None).await.unwrap();
    assert!(Model::sign_in(db, SECRET, &old).await.unwrap().is_some());
    let mut row = rows(db).await.remove(3).into_active_model();
    row.expires_at = Set((Utc::now() - Duration::seconds(1)).into());
    row.update(db).await.unwrap();
    Model::forget(db).await.unwrap();
    let left: Vec<(i64, bool)> = rows(db)
        .await
        .iter()
        .map(|row| (row.id, row.used_at.is_some()))
        .collect();
    assert_eq!(left, [(2, true), (3, false)]);
    assert!(Model::sign_in(db, SECRET, &unused).await.unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn requests_that_come_at_once_spend_a_code_one_time() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;

    for _ in 0..5 {
        let code = Model::create(db, SECRET, None).await.unwrap();
        let mut spends = JoinSet::new();
        for _ in 0..8 {
            let (db, code) = (db.clone(), code.clone());
            spends
                .spawn(async move { Model::sign_in(&db, SECRET, &code).await.unwrap().is_some() });
        }
        let took = spends.join_all().await;
        assert_eq!(took.iter().filter(|took| **took).count(), 1, "{took:?}");
    }
    // And each code started one session.
    assert_eq!(sessions::Entity::find().all(db).await.unwrap().len(), 5);
}

#[tokio::test]
#[serial]
async fn no_more_than_ten_codes_work_at_one_time() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let mut codes = Vec::new();
    for _ in 0..LIVE {
        codes.push(Model::create(db, SECRET, None).await.unwrap());
    }

    // One more is made too: whoever asks always gets a code. The oldest ends for it, and no
    // other.
    codes.push(Model::create(db, SECRET, None).await.unwrap());
    assert_eq!(rows(db).await.len(), 10);
    let oldest = Model::sign_in(db, SECRET, &codes[0]).await.unwrap();
    assert!(oldest.is_none());

    // One that's spent is none of the ten, and neither is one whose time is over: the next
    // code ends nothing.
    assert!(Model::sign_in(db, SECRET, &codes[1])
        .await
        .unwrap()
        .is_some());
    codes.push(Model::create(db, SECRET, None).await.unwrap());
    let mut row = rows(db).await.remove(1).into_active_model();
    row.expires_at = Set((Utc::now() - Duration::seconds(1)).into());
    row.update(db).await.unwrap();
    codes.push(Model::create(db, SECRET, None).await.unwrap());
    assert_eq!(rows(db).await.len(), 12);

    // Every one that's left works, whichever came first.
    for code in codes.iter().skip(3).rev() {
        assert!(Model::sign_in(db, SECRET, code).await.unwrap().is_some());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn requests_that_come_at_once_leave_no_more_than_ten_codes() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    for _ in 1..LIVE {
        Model::create(db, SECRET, None).await.unwrap();
    }

    // There's room for one more, and eight ask at the same moment. Each gets a code, and
    // ten work after that: the eight, and the two newest of the others. The tests'
    // database has one connection, so the eight take turns, each with its whole
    // transaction, as two writers do.
    let mut makes = JoinSet::new();
    for _ in 0..8 {
        let db = db.clone();
        makes.spawn(async move { Model::create(&db, SECRET, None).await.unwrap() });
    }
    let made = makes.join_all().await;
    let left: Vec<i64> = rows(db).await.iter().map(|row| row.id).collect();
    assert_eq!(left, [8, 9, 10, 11, 12, 13, 14, 15, 16, 17]);
    for code in &made {
        assert!(Model::sign_in(db, SECRET, code).await.unwrap().is_some());
    }
}

#[tokio::test]
#[serial]
async fn every_code_ends_at_once_when_asked() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let unused = Model::create(db, SECRET, None).await.unwrap();
    let used = Model::create(db, SECRET, None).await.unwrap();
    assert!(Model::sign_in(db, SECRET, &used).await.unwrap().is_some());

    Model::end_all(db).await.unwrap();

    assert!(rows(db).await.is_empty());
    assert!(Model::sign_in(db, SECRET, &unused).await.unwrap().is_none());
    // A code that's made after that works.
    let new = Model::create(db, SECRET, None).await.unwrap();
    assert!(Model::sign_in(db, SECRET, &new).await.unwrap().is_some());
}

#[tokio::test]
#[serial]
async fn a_code_ends_with_the_session_that_made_it() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let mut passkey = passkeys::ActiveModel::new();
    passkey.name = Set("Laptop".into());
    passkey.credential_id = Set("laptop".into());
    passkey.credential = Set("key".into());
    let passkey = passkey.insert(db).await.unwrap();
    // A code that `session` makes, and whether it works: that spends it.
    let make = |session: Option<sessions::Model>| async move {
        let made = Model::create(db, SECRET, session.as_ref()).await;
        made.unwrap()
    };
    let works =
        |code: String| async move { Model::sign_in(db, SECRET, &code).await.unwrap().is_some() };

    // The row says whose a code is. A code of the command line is nobody's.
    let (_, stays) = sessions::Model::start(db, None).await.unwrap();
    let (_, ended) = sessions::Model::start(db, None).await.unwrap();
    let (of_stays, of_ended, nobodys) = (
        make(Some(stays.clone())).await,
        make(Some(ended.clone())).await,
        make(None).await,
    );
    let whose: Vec<_> = rows(db).await.iter().map(|row| row.session_id).collect();
    assert_eq!(whose, [Some(stays.id), Some(ended.id), None]);
    assert_eq!(Model::live(db).await.unwrap(), 3);

    // One session ends, as the Passkeys page ends it. Its code goes, and no other.
    sessions::Model::end(db, ended.id).await.unwrap();
    assert_eq!(Model::live(db).await.unwrap(), 2);
    assert!(!works(of_ended).await);
    // A request that was on its way when its session ended makes no code.
    let late = Model::create(db, SECRET, Some(&ended)).await;
    assert!(matches!(late, Err(ModelError::EntityNotFound)), "{late:?}");
    assert_eq!(rows(db).await.len(), 2);

    // A sign-out ends a session by the id of its cookie.
    let (id, signs_out) = sessions::Model::start(db, None).await.unwrap();
    let code = make(Some(signs_out)).await;
    sessions::Model::end_of(db, &id).await.unwrap();
    assert!(!works(code).await);

    // A passkey that goes takes its sessions, and they take their codes.
    let (_, lost) = sessions::Model::start(db, Some(passkey.id)).await.unwrap();
    let code = make(Some(lost)).await;
    passkeys::Model::remove(db, passkey.id).await.unwrap();
    assert!(!works(code).await);

    // A session ends by itself too. A code that it makes in its last minutes works no
    // longer than the session does, and goes with the session's row at housekeeping.
    let (_, old) = sessions::Model::start(db, None).await.unwrap();
    let mut row = old.into_active_model();
    row.expires_at = Set((Utc::now() + Duration::minutes(3)).into());
    let old = row.update(db).await.unwrap();
    make(Some(old.clone())).await;
    let last = rows(db).await.pop().unwrap();
    assert_eq!(last.session_id, Some(old.id));
    let apart = last.expires_at.to_utc() - old.expires_at.to_utc();
    assert_eq!(apart.num_seconds(), 0, "the code's end is the session's");
    let mut row = old.into_active_model();
    row.expires_at = Set((Utc::now() - Duration::seconds(1)).into());
    row.update(db).await.unwrap();
    sessions::Model::forget(db).await.unwrap();
    assert_eq!(rows(db).await.len(), 2);

    // Every session ends. The code of the command line is left, and works.
    let another = make(Some(stays.clone())).await;
    assert_eq!(sessions::Model::end_all(db).await.unwrap(), 1);
    assert!(!works(of_stays).await && !works(another).await);
    assert_eq!(Model::live(db).await.unwrap(), 1);
    assert!(works(nobodys).await);
    assert_eq!(Model::live(db).await.unwrap(), 0);
}

fn address(text: &str) -> Option<IpAddr> {
    Some(text.parse().unwrap())
}

#[test]
fn one_address_gets_five_wrong_tries_in_ten_minutes() {
    let tries = Tries::default();
    let start = Instant::now();
    let minute = Elapsed::from_secs(60);
    let home = address("203.0.113.7");

    // Five wrong ones, a minute apart.
    for n in 0..5 {
        assert!(tries.start_at(home, start + minute * n).is_some(), "{n}");
    }
    // No more for now, and a try that gets no check doesn't count: it makes the wait no
    // longer.
    for n in 5..10 {
        assert!(tries.start_at(home, start + minute * n).is_none(), "{n}");
    }
    // Another address has its own five.
    let other = address("203.0.113.8");
    assert!(tries.start_at(other, start + minute * 9).is_some());
    // Ten minutes after the first wrong one, there's room for one more, and no more.
    let later = start + minute * 10;
    assert!(tries.start_at(home, later).is_some());
    assert!(tries.start_at(home, later).is_none());
}

#[test]
fn a_right_try_does_not_count() {
    let tries = Tries::default();
    let now = Instant::now();
    let home = address("203.0.113.7");

    // Someone signs in on many devices, each with a right code.
    for _ in 0..(TRIES * 2) {
        tries.start_at(home, now).unwrap().right();
    }
    // Four wrong ones leave room for a right one, which leaves the room as it was.
    for _ in 0..4 {
        assert!(tries.start_at(home, now).is_some());
    }
    tries.start_at(home, now).unwrap().right();
    assert!(tries.start_at(home, now).is_some());
    assert!(tries.start_at(home, now).is_none());
}

#[test]
fn tries_that_come_at_once_count_before_their_check() {
    let tries = Tries::default();
    let now = Instant::now();
    let home = address("203.0.113.7");

    // Five are in the air, with no answer yet. A sixth gets no check, so sending many at
    // one moment gets no more guesses.
    let pending: Vec<_> = (0..5).map(|_| tries.start_at(home, now).unwrap()).collect();
    assert!(tries.start_at(home, now).is_none());
    drop(pending);
    // They were wrong: they still count.
    assert!(tries.start_at(home, now).is_none());
}

#[test]
fn an_ipv6_network_counts_as_one_address() {
    let tries = Tries::default();
    let now = Instant::now();

    // One home or one host has a whole /64, and a machine there takes any address of it.
    // So they count together.
    for n in 0..5 {
        let from = address(&format!("2001:db8:1:2:{n:x}{n:x}::{n}"));
        assert!(tries.start_at(from, now).is_some(), "{n}");
    }
    assert!(tries
        .start_at(address("2001:db8:1:2:ffff::99"), now)
        .is_none());
    // The /64 beside it is someone else's.
    assert!(tries.start_at(address("2001:db8:1:3::99"), now).is_some());
    // An IPv4 address that's written as an IPv6 one is that IPv4 address.
    for _ in 0..3 {
        assert!(tries.start_at(address("::ffff:203.0.113.7"), now).is_some());
    }
    for _ in 0..2 {
        assert!(tries.start_at(address("203.0.113.7"), now).is_some());
    }
    assert!(tries.start_at(address("::ffff:203.0.113.7"), now).is_none());
    assert!(tries.start_at(address("203.0.113.7"), now).is_none());
    // The tries with no address count together too.
    for _ in 0..5 {
        assert!(tries.start_at(None, now).is_some());
    }
    assert!(tries.start_at(None, now).is_none());
}

#[test]
fn fifty_wrong_tries_in_ten_minutes_are_all_that_get_a_check() {
    let tries = Tries::default();
    let start = Instant::now();
    let second = Elapsed::from_secs(1);

    // A stranger with many addresses: one wrong try from each, a second apart.
    for n in 0..TRIES {
        let from = address(&format!("198.51.100.{n}"));
        let at = start + second * u32::try_from(n).unwrap();
        assert!(tries.start_at(from, at).is_some(), "{n}");
    }
    // That's all, from any address: a new one, the owner's, or none.
    let now = start + second * 60;
    for from in [address("198.51.100.200"), address("2001:db8::1"), None] {
        assert!(tries.start_at(from, now).is_none(), "{from:?}");
    }
    // Ten minutes after the first, one more gets a check, and then one more each second.
    let window = Elapsed::from_secs(600);
    assert!(tries.start_at(None, start + window - second).is_none());
    assert!(tries.start_at(None, start + window).is_some());
    assert!(tries.start_at(None, start + window).is_none());
    assert!(tries.start_at(None, start + window + second).is_some());
}
