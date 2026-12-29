//! Who is signed in. A session is a row, and its cookie carries the id that finds the row.
//!
//! The cookie proves nothing by itself: the guard takes a session only while its row is live
//! (see `Model::of`). So m8r ends a session by removing its row, and that holds at once, for
//! every copy of the cookie and after a restart.
//!
//! A session ends by itself in two ways, and the row says both: `IDLE` after its last use
//! (`last_used_at`), and at `expires_at` at the latest, whatever its use. A session's id is
//! 256 random bits. m8r keeps its SHA-256, as `tokens` keeps a token's.

pub use super::_entities::sessions::{ActiveModel, Column, Entity, Model};
use chrono::{DateTime, Duration, Utc};
use loco_rs::{auth::session_store::random_token, prelude::*};
use sea_orm::SqlErr;
use sha2::{Digest, Sha256};

use super::passkeys;

pub type Sessions = Entity;

/// How long a session that a passkey started lasts at most, from its start.
pub const LIFETIME: Duration = Duration::days(30);

/// How long a session lasts with no use. A session that a sign-in code started is over
/// before that.
pub const IDLE: Duration = Duration::days(7);

/// How long a session that a sign-in code started lasts: the time to add a passkey.
pub const CODE_LIFETIME: Duration = Duration::hours(8);

/// A use is written down this often at most. So a session can end this much less than
/// `IDLE` after its last use.
pub const USED_EVERY: Duration = Duration::minutes(1);

/// What m8r keeps of a session's id: its SHA-256. The id is long and random, so the digest
/// needs no salt, and it finds the row.
fn digest(id: &str) -> String {
    format!("{:x}", Sha256::digest(id.as_bytes()))
}

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {}

impl Model {
    /// Start a session, and give the id for its cookie. This is the only time that anyone
    /// sees the id. `passkey_id`: the passkey that signed in, or none for a sign-in code
    /// (see `adopt`). The row keeps which of the two it was (`by_code`).
    ///
    /// # Errors
    /// `ModelError::EntityNotFound` when the passkey is gone, or when a query fails.
    pub async fn start(
        db: &impl ConnectionTrait,
        passkey_id: Option<i64>,
    ) -> ModelResult<(String, Self)> {
        let id = random_token();
        let now = Utc::now();
        let lifetime = if passkey_id.is_some() {
            LIFETIME
        } else {
            CODE_LIFETIME
        };
        let mut row = ActiveModel::new();
        row.digest = Set(digest(&id));
        row.passkey_id = Set(passkey_id);
        row.by_code = Set(passkey_id.is_none());
        row.last_used_at = Set(now.into());
        row.expires_at = Set((now + lifetime).into());
        match row.insert(db).await {
            Ok(row) => Ok((id, row)),
            // Someone removed the passkey while its device signed in.
            Err(err)
                if matches!(
                    err.sql_err(),
                    Some(SqlErr::ForeignKeyConstraintViolation(_))
                ) =>
            {
                Err(ModelError::EntityNotFound)
            }
            Err(err) => Err(err.into()),
        }
    }

    /// Whether the session is live at `now`: it was used within `IDLE`, and its end hasn't
    /// come.
    #[must_use]
    pub fn is_live(&self, now: DateTime<Utc>) -> bool {
        now < self.expires_at && now < self.last_used_at + IDLE
    }

    /// The live session of the id that a cookie carries.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn of(db: &DatabaseConnection, id: &str) -> ModelResult<Option<Self>> {
        let found = Entity::find()
            .filter(Column::Digest.eq(digest(id)))
            .one(db)
            .await?;
        Ok(found.filter(|session| session.is_live(Utc::now())))
    }

    /// Write down that the session was used now, unless that was done within `USED_EVERY`.
    /// A use moves the end that `IDLE` gives, and never `expires_at`.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn used(&self, db: &DatabaseConnection) -> ModelResult<()> {
        let now = Utc::now();
        if now < self.last_used_at + USED_EVERY {
            return Ok(());
        }
        Entity::update_many()
            .filter(Column::Id.eq(self.id))
            .col_expr(Column::LastUsedAt, Expr::value(now))
            .col_expr(Column::UpdatedAt, Expr::value(now))
            .exec(db)
            .await?;
        Ok(())
    }

    /// Make this the session of the passkey that it added, if it has none: a sign-in code
    /// started it. Removing the passkey then ends it, as it ends the sessions that the
    /// passkey started. The session's end stays where it was, and so does `by_code`.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn adopt(&self, db: &DatabaseConnection, passkey_id: i64) -> ModelResult<()> {
        Entity::update_many()
            .filter(Column::Id.eq(self.id))
            .filter(Column::PasskeyId.is_null())
            .col_expr(Column::PasskeyId, Expr::value(passkey_id))
            .exec(db)
            .await?;
        Ok(())
    }

    /// The live sessions, the newest first, each with its passkey: the one that started it,
    /// or the first that it added. A session with none started with a sign-in code, and
    /// added no passkey yet.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn list(
        db: &DatabaseConnection,
    ) -> ModelResult<Vec<(Self, Option<passkeys::Model>)>> {
        let now = Utc::now();
        let all = Entity::find()
            .order_by_desc(Column::Id)
            .find_also_related(passkeys::Entity)
            .all(db)
            .await?;
        let live = all.into_iter().filter(|(session, _)| session.is_live(now));
        Ok(live.collect())
    }

    /// End a session: its cookie opens nothing from now on.
    ///
    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such session, or when the query fails.
    pub async fn end(db: &DatabaseConnection, id: i64) -> ModelResult<()> {
        if Entity::delete_by_id(id).exec(db).await?.rows_affected == 0 {
            return Err(ModelError::EntityNotFound);
        }
        Ok(())
    }

    /// End the session of the id that a cookie carries, if there's one.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn end_of(db: &DatabaseConnection, id: &str) -> ModelResult<()> {
        Entity::delete_many()
            .filter(Column::Digest.eq(digest(id)))
            .exec(db)
            .await?;
        Ok(())
    }

    /// End every session, and say how many there were.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn end_all(db: &impl ConnectionTrait) -> ModelResult<u64> {
        Ok(Entity::delete_many().exec(db).await?.rows_affected)
    }

    /// Drop the rows of the sessions that are over. The guard takes none of them as it is.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn forget(db: &DatabaseConnection) -> ModelResult<()> {
        let now = Utc::now();
        let over = Condition::any()
            .add(Column::ExpiresAt.lt(now))
            .add(Column::LastUsedAt.lt(now - IDLE));
        Entity::delete_many().filter(over).exec(db).await?;
        Ok(())
    }
}
