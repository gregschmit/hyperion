use chrono::{DateTime, Duration, Utc};
use loco_rs::prelude::*;
use m8r::{
    app::App,
    models::{
        passkeys,
        sessions::{self, Model, CODE_LIFETIME, IDLE, LIFETIME, USED_EVERY},
    },
};
use serial_test::serial;

async fn passkey(db: &DatabaseConnection, name: &str) -> passkeys::Model {
    let mut row = passkeys::ActiveModel::new();
    row.name = Set(name.into());
    row.credential_id = Set(name.into());
    row.credential = Set("key".into());
    row.insert(db).await.unwrap()
}

/// Move a session's times, as if it had started and been used then.
async fn at(
    db: &DatabaseConnection,
    session: &Model,
    last_used_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
) -> Model {
    let mut row = session.clone().into_active_model();
    row.last_used_at = Set(last_used_at.into());
    row.expires_at = Set(expires_at.into());
    row.update(db).await.unwrap()
}

async fn stored(db: &DatabaseConnection, id: i64) -> Option<Model> {
    sessions::Entity::find_by_id(id).one(db).await.unwrap()
}

#[tokio::test]
#[serial]
async fn a_session_is_a_row_that_keeps_a_digest_of_its_id() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let laptop = passkey(db, "Laptop").await;

    let (id, row) = Model::start(db, Some(laptop.id)).await.unwrap();
    // 256 random bits, as 43 characters that a cookie takes as they are.
    assert_eq!(id.len(), 43);
    assert!(id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    // The row keeps the id's SHA-256 and nothing that gives the id back.
    assert_eq!(row.digest.len(), 64);
    assert!(!format!("{row:?}").contains(&id));
    assert_eq!(row.passkey_id, Some(laptop.id));
    let (other, _) = Model::start(db, Some(laptop.id)).await.unwrap();
    assert_ne!(id, other);

    // The id finds its row. Nothing else does: not the digest, and not a part of the id.
    assert_eq!(Model::of(db, &id).await.unwrap().unwrap().id, row.id);
    for wrong in [row.digest.as_str(), &id[..42], "", "nope"] {
        assert!(Model::of(db, wrong).await.unwrap().is_none(), "{wrong}");
    }
    // A passkey that's gone starts nothing.
    assert!(matches!(
        Model::start(db, Some(999)).await,
        Err(ModelError::EntityNotFound)
    ));
}

#[tokio::test]
#[serial]
async fn a_passkeys_session_lasts_thirty_days_and_a_codes_eight_hours() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let laptop = passkey(db, "Laptop").await;
    assert_eq!(
        (
            LIFETIME.num_days(),
            IDLE.num_days(),
            CODE_LIFETIME.num_hours()
        ),
        (30, 7, 8)
    );
    // A use is written down each minute at most.
    assert_eq!(USED_EVERY.num_seconds(), 60);

    let now = Utc::now();
    let near = |at: DateTimeWithTimeZone, want: DateTime<Utc>| {
        let off = at.to_utc() - want;
        off >= Duration::zero() && off < Duration::seconds(10)
    };
    // The row says how the session started.
    let (_, by_passkey) = Model::start(db, Some(laptop.id)).await.unwrap();
    assert!(!by_passkey.by_code);
    assert!(near(by_passkey.expires_at, now + LIFETIME));
    assert!(near(by_passkey.last_used_at, now));
    let (_, by_code) = Model::start(db, None).await.unwrap();
    assert!(by_code.by_code);
    assert_eq!(by_code.passkey_id, None);
    assert!(near(by_code.expires_at, now + CODE_LIFETIME));

    // The list has the live ones, the newest first, each with the passkey that started it.
    let listed = Model::list(db).await.unwrap();
    let listed: Vec<(i64, Option<&str>)> = listed
        .iter()
        .map(|(session, passkey)| (session.id, passkey.as_ref().map(|key| key.name.as_str())))
        .collect();
    assert_eq!(
        listed,
        [(by_code.id, None), (by_passkey.id, Some("Laptop"))]
    );
}

#[tokio::test]
#[serial]
async fn a_session_ends_after_seven_days_with_no_use_and_at_its_end_at_the_latest() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let laptop = passkey(db, "Laptop").await;
    let (id, session) = Model::start(db, Some(laptop.id)).await.unwrap();
    let now = Utc::now();
    let second = Duration::seconds(1);

    // The row's two times decide, each by itself.
    for (last_used_at, expires_at, live, why) in [
        (now, now + LIFETIME, true, "new"),
        (
            now - IDLE + Duration::minutes(1),
            now + Duration::days(23),
            true,
            "used a week ago, nearly",
        ),
        (
            now - IDLE - second,
            now + Duration::days(23),
            false,
            "not used for a week",
        ),
        (
            now,
            now + Duration::minutes(1),
            true,
            "a minute before its end",
        ),
        (
            now,
            now - second,
            false,
            "past its end, though it was used just now",
        ),
        (now - IDLE - second, now - second, false, "past both"),
    ] {
        let row = at(db, &session, last_used_at, expires_at).await;
        assert_eq!(row.is_live(Utc::now()), live, "{why}");
        // A session that's over is none: its id finds nothing, and the list leaves it out.
        assert_eq!(Model::of(db, &id).await.unwrap().is_some(), live, "{why}");
        assert_eq!(
            Model::list(db).await.unwrap().len(),
            usize::from(live),
            "{why}"
        );
    }

    // A code's session has the same rule, and its end comes 8 hours after its start. Here
    // it started 8 hours and a second ago, and was used just now.
    let (id, by_code) = Model::start(db, None).await.unwrap();
    assert!(Model::of(db, &id).await.unwrap().is_some());
    let end = by_code.expires_at.to_utc() - CODE_LIFETIME - second;
    at(db, &by_code, now, end).await;
    assert!(Model::of(db, &id).await.unwrap().is_none());
}

#[tokio::test]
#[serial]
async fn a_use_moves_the_idle_end_and_never_the_last_end() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let (id, session) = Model::start(db, None).await.unwrap();
    let now = Utc::now();
    let ends = now + Duration::days(3);

    // Used within the last minute: nothing is written.
    let recent = now - USED_EVERY + Duration::seconds(20);
    let row = at(db, &session, recent, ends).await;
    row.used(db).await.unwrap();
    let kept = stored(db, session.id).await.unwrap();
    assert_eq!(kept.last_used_at, row.last_used_at);
    assert_eq!(kept.updated_at, row.updated_at);

    // Used six days ago, so it would be over tomorrow. A use now gives it a week again.
    let row = at(db, &session, now - Duration::days(6), ends).await;
    row.used(db).await.unwrap();
    let kept = stored(db, session.id).await.unwrap();
    let moved = kept.last_used_at.to_utc() - now;
    assert!(moved >= Duration::zero() && moved < Duration::seconds(10));
    assert!(kept.is_live(now + Duration::days(2)));
    // The end stays where it was: three days from now, and not a week.
    assert_eq!(kept.expires_at.to_utc(), row.expires_at.to_utc());
    assert!(!kept.is_live(ends));
    assert!(!kept.is_live(now + Duration::days(4)));

    // A use of a session that's gone writes nothing, and fails nothing.
    Model::end(db, session.id).await.unwrap();
    row.used(db).await.unwrap();
    assert!(Model::of(db, &id).await.unwrap().is_none());
    assert!(sessions::Entity::find().all(db).await.unwrap().is_empty());
}

#[tokio::test]
#[serial]
async fn a_session_ends_by_its_row_one_at_a_time_all_at_once_or_with_its_passkey() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let laptop = passkey(db, "Laptop").await;
    let phone = passkey(db, "Phone").await;
    let (first_id, first) = Model::start(db, Some(laptop.id)).await.unwrap();
    let (second_id, second) = Model::start(db, Some(laptop.id)).await.unwrap();
    let (phone_id, _) = Model::start(db, Some(phone.id)).await.unwrap();
    let (code_id, _) = Model::start(db, None).await.unwrap();
    let live = |id: String| async move { Model::of(db, &id).await.unwrap().is_some() };

    // One, by the number of its row, as the Passkeys page ends it.
    Model::end(db, first.id).await.unwrap();
    assert!(!live(first_id.clone()).await);
    assert!(live(second_id.clone()).await);
    assert!(matches!(
        Model::end(db, first.id).await,
        Err(ModelError::EntityNotFound)
    ));
    // One, by the id of its cookie, as a sign-out ends it. An id of no session ends none.
    Model::end_of(db, &second_id).await.unwrap();
    assert!(!live(second_id.clone()).await);
    Model::end_of(db, "nope").await.unwrap();
    Model::end_of(db, &second.digest).await.unwrap();
    assert_eq!(Model::list(db).await.unwrap().len(), 2);

    // A passkey's sessions end with it: their rows go with its row. The others stay.
    let (laptop_id, _) = Model::start(db, Some(laptop.id)).await.unwrap();
    passkeys::Model::remove(db, laptop.id).await.unwrap();
    assert!(!live(laptop_id).await);
    assert!(live(phone_id.clone()).await && live(code_id.clone()).await);

    // All of them.
    assert_eq!(Model::end_all(db).await.unwrap(), 2);
    assert!(!live(phone_id).await && !live(code_id).await);
    assert_eq!(Model::end_all(db).await.unwrap(), 0);
}

#[tokio::test]
#[serial]
async fn a_codes_session_is_the_passkeys_that_it_adds_first() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let laptop = passkey(db, "Laptop").await;
    let vault = passkey(db, "Vault").await;
    let (code_id, by_code) = Model::start(db, None).await.unwrap();
    let (other_id, _) = Model::start(db, None).await.unwrap();
    let (vault_id, by_vault) = Model::start(db, Some(vault.id)).await.unwrap();
    let live = |id: String| async move { Model::of(db, &id).await.unwrap().is_some() };

    // The session adds a passkey, and is that passkey's from then on. Its end stays, and
    // the row goes on saying that a code started it.
    by_code.adopt(db, laptop.id).await.unwrap();
    let kept = stored(db, by_code.id).await.unwrap();
    assert_eq!(kept.passkey_id, Some(laptop.id));
    assert_eq!(kept.expires_at, by_code.expires_at);
    assert!(kept.by_code && !by_vault.by_code);
    // A second passkey that it adds changes nothing, and neither does one that a
    // passkey's own session adds.
    kept.adopt(db, vault.id).await.unwrap();
    by_code.adopt(db, vault.id).await.unwrap();
    by_vault.adopt(db, laptop.id).await.unwrap();
    assert_eq!(
        stored(db, by_code.id).await.unwrap().passkey_id,
        Some(laptop.id)
    );
    assert_eq!(
        stored(db, by_vault.id).await.unwrap().passkey_id,
        Some(vault.id)
    );

    // So the session ends with that passkey: whoever removes the passkey of a lost device
    // ends the session that added it too. The other sessions stay.
    passkeys::Model::remove(db, laptop.id).await.unwrap();
    assert!(!live(code_id).await);
    assert!(live(other_id).await && live(vault_id).await);
}

#[tokio::test]
#[serial]
async fn the_rows_of_the_sessions_that_are_over_go() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let now = Utc::now();
    let mut kept = Vec::new();
    for (last_used_at, expires_at, stays) in [
        (now, now + Duration::hours(1), true),
        (
            now - IDLE + Duration::hours(1),
            now + Duration::days(20),
            true,
        ),
        (
            now - IDLE - Duration::hours(1),
            now + Duration::days(20),
            false,
        ),
        (now, now - Duration::minutes(1), false),
    ] {
        let (_, session) = Model::start(db, None).await.unwrap();
        at(db, &session, last_used_at, expires_at).await;
        if stays {
            kept.push(session.id);
        }
    }

    Model::forget(db).await.unwrap();

    let left = sessions::Entity::find().all(db).await.unwrap();
    let left: Vec<i64> = left.iter().map(|session| session.id).collect();
    assert_eq!(left, kept);
}
