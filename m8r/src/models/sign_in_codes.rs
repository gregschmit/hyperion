//! The way in for a device that has no passkey yet: a sign-in code.
//!
//! A code is short, so that a phone's keyboard types it: `LENGTH` letters of `LETTERS`,
//! shown in two groups, as `kfmt-wrpx`. It works one time, for `LIFETIME`. A session that
//! it starts is short too (see `sessions::CODE_LIFETIME`): it's there to add a passkey.
//!
//! A code that a session made is that session's (`session_id`), and it ends with it: what
//! ends a session leaves no way in that the session made, and the code's time is over when
//! the session's is. A code of `task code` is nobody's.
//!
//! A short code can be guessed, so two things hold a stranger off:
//!
//! - m8r checks few wrong codes (see `Tries`). A wrong one never ends a right one.
//! - m8r keeps a code's HMAC under its secret, and not a plain digest: whoever reads the
//!   table can't try every code against it.

use std::{
    collections::VecDeque,
    net::{IpAddr, Ipv6Addr},
    sync::{Arc, Mutex},
    time::Instant,
};

pub use super::_entities::sign_in_codes::{ActiveModel, Column, Entity, Model};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{Duration, Utc};
use hmac::{Hmac, Mac};
use loco_rs::{hash, prelude::*};
use sea_orm::{
    sea_query::{ExprTrait, Query},
    Order, SqlErr,
};
use sha2::Sha256;

use super::sessions;

pub type SignInCodes = Entity;

/// The letters of a code: the lower-case ones of a keyboard's first layer, with no vowel.
/// So a code spells no word, and of the letters that read as each other (`i`, `l`, `1`,
/// and `o`, `0`), only `l` is one.
pub const LETTERS: &str = "bcdfghjklmnpqrstvwxyz";

/// How many letters a code has. With 21 letters, that's 21^8 codes: 35 bits.
pub const LENGTH: usize = 8;

/// How long a code works.
pub const LIFETIME: Duration = Duration::minutes(10);

/// How many codes can work at one time. Each one is one more for a stranger to hit. One
/// more than that ends the oldest.
pub const LIVE: u64 = 10;

/// How many wrong codes m8r checks in any `LIFETIME`, whoever sends them.
pub const TRIES: usize = 50;

/// How many of those can come from one address. So one address can't use up what the
/// others have, the owner's too.
pub const TRIES_OF_ONE: usize = 5;

/// A new code: `LENGTH` letters, each of `LETTERS` as likely as another.
fn random() -> String {
    let mut code = String::new();
    while code.len() < LENGTH {
        // Every letter and digit is as likely as another here, so those that stay are too.
        let more = hash::random_string(64);
        let letters = more.chars().filter(|letter| LETTERS.contains(*letter));
        code.extend(letters.take(LENGTH - code.len()));
    }
    code
}

/// What someone typed, as a code is: in lower case, with no spaces and no hyphen. An `i`
/// or a `1` is an `l` that was read wrong: no code has either.
#[must_use]
pub fn typed(text: &str) -> String {
    text.chars()
        .filter(|letter| !letter.is_whitespace() && *letter != '-')
        .flat_map(char::to_lowercase)
        .map(|letter| if "i1".contains(letter) { 'l' } else { letter })
        .collect()
}

/// The HMAC of a code under m8r's secret. Its first words keep it apart from anything else
/// that the secret signs.
fn seal(secret: &str, code: &str) -> ModelResult<Hmac<Sha256>> {
    let mut seal = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(ModelError::to_msg)?;
    seal.update(b"m8r sign-in code\n");
    seal.update(code.as_bytes());
    Ok(seal)
}

/// What a right code gives.
pub struct Used {
    /// The id for the session's cookie, and the session's row.
    pub started: (String, sessions::Model),
    /// The session that made the code. None: the command line made it.
    pub session_id: Option<i64>,
}

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {}

impl Model {
    /// Make a code, and give it as it's shown: `kfmt-wrpx`. This is the only time that
    /// anyone sees it. A code that was made before works on, unless `LIVE` codes work
    /// already: then the oldest of them ends for this one, so that whoever asks always gets
    /// a code. `secret` is m8r's. `session`: the one that makes the code, or none for the
    /// command line.
    ///
    /// # Errors
    /// `ModelError::EntityNotFound` when the session is gone, or when a query fails.
    pub async fn create(
        db: &DatabaseConnection,
        secret: &str,
        session: Option<&sessions::Model>,
    ) -> ModelResult<String> {
        let now = Utc::now();
        let code = random();
        let digest = URL_SAFE_NO_PAD.encode(seal(secret, &code)?.finalize().into_bytes());
        let expires_at = now + LIFETIME;
        // A session that's about to end by itself makes a code that ends with it.
        let expires_at = match session {
            Some(session) if session.expires_at < expires_at => session.expires_at.to_utc(),
            _ => expires_at,
        };
        let mut row = ActiveModel::new();
        row.digest = Set(digest);
        row.session_id = Set(session.map(|session| session.id));
        row.expires_at = Set(expires_at.into());
        // The transaction starts with a write, so it waits for its turn among the writers:
        // two requests at the same moment leave `LIVE` codes too, and no more.
        let txn = db.begin().await?;
        match row.insert(&txn).await {
            Ok(_) => {}
            // Someone ended the session a moment ago. Its code would outlive it.
            Err(err)
                if matches!(
                    err.sql_err(),
                    Some(SqlErr::ForeignKeyConstraintViolation(_))
                ) =>
            {
                return Err(ModelError::EntityNotFound);
            }
            Err(err) => return Err(err.into()),
        }
        let works = || Column::UsedAt.is_null().and(Column::ExpiresAt.gt(now));
        let newest = Query::select()
            .column(Column::Id)
            .from(Entity)
            .cond_where(works())
            .order_by(Column::Id, Order::Desc)
            .limit(LIVE)
            .to_owned();
        Entity::delete_many()
            .filter(works())
            .filter(Column::Id.not_in_subquery(newest))
            .exec(&txn)
            .await?;
        txn.commit().await?;
        let (first, second) = code.split_at(LENGTH / 2);
        Ok(format!("{first}-{second}"))
    }

    /// Sign in with the code that someone typed: spend it, and start its session. None:
    /// the code is wrong, or it was used, or its time is over. Nothing says which. `secret`
    /// is m8r's.
    ///
    /// The code is spent and the session starts in one transaction: both, or neither. So a
    /// failure spends no code. And Sign out everywhere, which ends every code and every
    /// session in a transaction of its own, leaves no session behind that a code started
    /// at that moment: it comes before this transaction, which then finds no code, or after
    /// it, and then the session's row goes too.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn sign_in(
        db: &DatabaseConnection,
        secret: &str,
        text: &str,
    ) -> ModelResult<Option<Used>> {
        let code = typed(text);
        if code.len() != LENGTH {
            return Ok(None);
        }
        let now = Utc::now();
        let unused = Entity::find()
            .filter(Column::UsedAt.is_null())
            .all(db)
            .await?;
        let mut right = None;
        for row in unused.iter().filter(|row| now < row.expires_at) {
            // In constant time, and for every code that works: the time that the answer
            // takes mustn't say how much of a guess was right.
            let kept = URL_SAFE_NO_PAD.decode(&row.digest).unwrap_or_default();
            if seal(secret, &code)?.verify_slice(&kept).is_ok() {
                right = Some((row.id, row.session_id));
            }
        }
        let Some((id, session_id)) = right else {
            return Ok(None);
        };
        // The transaction starts with a write, so it waits for its turn among the writers
        // and sees what the one before it left.
        let txn = db.begin().await?;
        // One request spends the code: another at the same moment changes no row here.
        let spent = Entity::update_many()
            .filter(Column::Id.eq(id))
            .filter(Column::UsedAt.is_null())
            .col_expr(Column::UsedAt, Expr::value(now))
            .col_expr(Column::UpdatedAt, Expr::value(now))
            .exec(&txn)
            .await?;
        if spent.rows_affected != 1 {
            return Ok(None);
        }
        let started = sessions::Model::start(&txn, None).await?;
        txn.commit().await?;
        Ok(Some(Used {
            started,
            session_id,
        }))
    }

    /// How many codes work now.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn live(db: &DatabaseConnection) -> ModelResult<u64> {
        let live = Entity::find()
            .filter(Column::UsedAt.is_null())
            .filter(Column::ExpiresAt.gt(Utc::now()))
            .count(db)
            .await?;
        Ok(live)
    }

    /// End every code: none that's out works from now on.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn end_all(db: &impl ConnectionTrait) -> ModelResult<()> {
        Entity::delete_many().exec(db).await?;
        Ok(())
    }

    /// Drop the rows of the codes whose time is over, used or not.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn forget(db: &DatabaseConnection) -> ModelResult<()> {
        Entity::delete_many()
            .filter(Column::ExpiresAt.lt(Utc::now()))
            .exec(db)
            .await?;
        Ok(())
    }
}

/// Whose tries count together: one IPv4 address, or the /64 of an IPv6 address. One home or
/// one host has a whole /64, and a machine there takes any address of it.
fn network(address: IpAddr) -> IpAddr {
    let v6 = match address {
        IpAddr::V4(_) => return address,
        IpAddr::V6(v6) => v6,
    };
    match v6.to_ipv4_mapped() {
        Some(v4) => IpAddr::V4(v4),
        None => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & (!0 << 64))),
    }
}

/// One try that counts: when it came, from where, and a number of its own.
struct Counted {
    at: Instant,
    from: Option<IpAddr>,
    number: u64,
}

#[derive(Default)]
struct Count {
    tries: VecDeque<Counted>,
    next: u64,
}

/// The wrong tries of the last `LIFETIME`: `TRIES` at most, and `TRIES_OF_ONE` from one
/// address. With that many, m8r checks no code until an old try is `LIFETIME` old. So in
/// the time that a code works, a stranger gets `TRIES` guesses at it, from any number of
/// addresses.
///
/// The count is in the memory of the process that serves the pages, so a restart forgets
/// it: whoever guesses then starts anew. A try with no address counts with the others
/// that have none.
#[derive(Clone, Default)]
pub struct Tries(Arc<Mutex<Count>>);

impl Tries {
    /// Count a try from `from`, before its code is checked: tries that come at the same
    /// moment count too. None: there were too many, and this one gets no check.
    #[must_use]
    pub fn start(&self, from: Option<IpAddr>) -> Option<Try> {
        self.start_at(from, Instant::now())
    }

    /// The same, for a try that comes at `now`.
    #[must_use]
    pub fn start_at(&self, from: Option<IpAddr>, now: Instant) -> Option<Try> {
        let from = from.map(network);
        let window = LIFETIME.to_std().unwrap_or_default();
        let mut count = self.0.lock().ok()?;
        count
            .tries
            .retain(|counted| now.saturating_duration_since(counted.at) < window);
        let of_one = count.tries.iter().filter(|counted| counted.from == from);
        if count.tries.len() >= TRIES || of_one.count() >= TRIES_OF_ONE {
            return None;
        }
        let number = count.next;
        count.next += 1;
        count.tries.push_back(Counted {
            at: now,
            from,
            number,
        });
        Some(Try {
            tries: self.clone(),
            number,
        })
    }
}

/// A try whose code m8r checks. It counts as a wrong one, unless `right` says that it
/// wasn't.
pub struct Try {
    tries: Tries,
    number: u64,
}

impl Try {
    /// The code was right, so the try doesn't count.
    pub fn right(self) {
        if let Ok(mut count) = self.tries.0.lock() {
            count.tries.retain(|counted| counted.number != self.number);
        }
    }
}
