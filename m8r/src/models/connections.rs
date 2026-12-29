//! What the owner approved: a client's connection to the MCP endpoint, with a scope.
//!
//! A connection starts with a code, which the client exchanges for two tokens. The access
//! token opens the MCP endpoint for an hour. The refresh token gets the next pair, and is
//! then used up: one that comes back is in a second pair of hands, so it ends the connection.
//! m8r keeps the digest of each, as `tokens` does.
//!
//! All of a connection's refresh tokens start with the same part, its family. That part finds
//! the connection when a used token comes back, and nobody can make it up. Each also ends
//! with a seal under m8r's secret, so only a token that m8r made ends a connection: one that
//! was cut short or changed on its way ends nothing (OAuth 2.1, section 4.3.1). A connection
//! whose token has the seal of a secret that m8r had before ends at its next refresh.

pub use super::_entities::connections::{ActiveModel, Column, Entity, Model};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::Utc;
use hmac::{Hmac, Mac};
use loco_rs::{hash, prelude::*};
use sha2::{Digest, Sha256};
use url::Url;

use super::{oauth_clients, Checked};

pub type Connections = Entity;

/// What a connection can cover: the resources of the MCP tools, of those in
/// `tokens::RESOURCES`. Each with what a client does with it, for the owner to read.
pub const SCOPES: [(&str, &str); 3] = [
    (
        "watchlist_items",
        "Read the watchlist, and add, change and remove its items.",
    ),
    ("repos", "Read the repos that m8r works in."),
    (
        "runs",
        "Read the runs, each with its own prompt, its input (what its command got) and its \
         output (what its command printed).",
    ),
];

/// How a connection's tokens start. A token of `tokens` starts with `tokens::PREFIX` and has
/// no second `_`, so the guard can tell the three apart.
pub const ACCESS_PREFIX: &str = "m8r_access_";
pub const REFRESH_PREFIX: &str = "m8r_refresh_";

/// How long a code works: the time that a client needs to come back with it.
pub const CODE_LIFETIME: chrono::Duration = chrono::Duration::seconds(60);

/// How long an access token works.
pub const ACCESS_LIFETIME: chrono::Duration = chrono::Duration::hours(1);

/// How long a refresh token works. Each use gives a new one, so a connection ends when its
/// client stays away this long.
pub const REFRESH_LIFETIME: chrono::Duration = chrono::Duration::days(90);

/// How many bytes of its seal a refresh token carries.
const SEAL: usize = 16;

/// A use of the MCP endpoint is written down this often at most.
const USED_EVERY: chrono::Duration = chrono::Duration::minutes(1);

/// The `error` of a token request that m8r refuses (OAuth 2.1, and RFC 8707 for the last).
const CLIENT: &str = "invalid_client";
const GRANT: &str = "invalid_grant";
const SCOPE: &str = "invalid_scope";
const TARGET: &str = "invalid_target";

const NO_CLIENT: &str = "That client_id isn't the HTTPS address of a client's metadata \
                         document, and m8r takes no other client.";

/// Why a client's request gets nothing, in OAuth's words: a code that the client reads, and a
/// sentence for whoever looks into it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub error: &'static str,
    pub description: String,
    /// The connection that ended with this refusal, for the log.
    pub ended: Option<i64>,
}

impl Problem {
    pub fn new(error: &'static str, description: impl Into<String>) -> Self {
        Self {
            error,
            description: description.into(),
            ended: None,
        }
    }
}

/// What m8r keeps of a code or a token: its SHA-256. Each is long and random, so the digest
/// needs no salt, and it finds the row.
fn digest(secret: &str) -> String {
    format!("{:x}", Sha256::digest(secret.as_bytes()))
}

/// Whether a token is a connection's, by how it starts.
#[must_use]
pub fn is_token(token: &str) -> bool {
    token.starts_with(ACCESS_PREFIX) || token.starts_with(REFRESH_PREFIX)
}

/// The scopes of `SCOPES` that `requested` names, as OAuth writes them: with spaces between
/// them. Another word is a scope that m8r doesn't have, and it counts for nothing.
fn named(requested: &str) -> Vec<&'static str> {
    let names = SCOPES.iter().map(|(name, _)| *name);
    names
        .filter(|name| requested.split(' ').any(|asked| asked == *name))
        .collect()
}

/// The scopes that a request for `requested` can get. A request that names no scope at all
/// gets every one of `SCOPES`.
#[must_use]
pub fn offered(requested: Option<&str>) -> Vec<&'static str> {
    match requested.map(str::trim).filter(|scope| !scope.is_empty()) {
        Some(requested) => named(requested),
        None => SCOPES.iter().map(|(name, _)| *name).collect(),
    }
}

/// Whether `challenge` can be a PKCE challenge of the S256 method: a SHA-256, as base64url.
#[must_use]
pub fn is_challenge(challenge: &str) -> bool {
    let base64url = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    challenge.len() == 43 && challenge.bytes().all(base64url)
}

/// Whether `verifier` is what `challenge` was made from (RFC 7636, S256).
fn verifies(challenge: &str, verifier: &str) -> bool {
    let unreserved = |b: u8| b.is_ascii_alphanumeric() || b"-._~".contains(&b);
    (43..=128).contains(&verifier.len())
        && verifier.bytes().all(unreserved)
        && URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) == challenge
}

/// Whether `asked` names the resource at the address `resource`: the MCP endpoint. A client
/// may write the same address another way, such as with a capital in the host (RFC 8707).
#[must_use]
pub fn is_resource(resource: &str, asked: &str) -> bool {
    let plain = |address: &str| {
        let url = Url::parse(address).ok()?;
        Some(url.as_str().trim_end_matches('/').to_string())
    };
    plain(resource).is_some_and(|resource| Some(resource) == plain(asked))
}

/// What the owner approved, for `Model::approve`.
pub struct Approval<'a> {
    pub client: &'a oauth_clients::Model,
    /// What the client asked for, as OAuth writes it. None: it named no scope.
    pub requested: Option<&'a str>,
    /// What the owner left checked, of what the client could get.
    pub granted: &'a [String],
    pub resource: &'a str,
    pub redirect_uri: &'a str,
    pub code_challenge: &'a str,
}

/// A code that comes back, for `Model::exchange`. The resource is checked when the client
/// sends it.
pub struct Exchange<'a> {
    pub code: &'a str,
    pub client_id: &'a str,
    pub code_verifier: &'a str,
    pub resource: Option<&'a str>,
}

/// A refresh token that comes back, for `Model::refresh`.
pub struct Refresh<'a> {
    pub refresh_token: &'a str,
    pub client_id: Option<&'a str>,
    pub scope: Option<&'a str>,
    pub resource: Option<&'a str>,
}

/// What the token endpoint gives a client. This is the only time that anyone sees the tokens.
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    /// Seconds until the access token stops working.
    pub expires_in: i64,
    /// As OAuth writes it: with spaces.
    pub scope: String,
}

impl Tokens {
    /// A new pair for a connection of `family` that covers `scope`, as the column has it.
    /// The refresh token is its family, a random part, and after a `.` the seal of those
    /// under `secret`.
    fn new(secret: &str, family: &str, scope: &str) -> ModelResult<Self> {
        let sealed = format!("{REFRESH_PREFIX}{family}_{}", hash::random_string(40));
        let seal = Self::seal(secret, &sealed)?.finalize().into_bytes();
        let seal = URL_SAFE_NO_PAD.encode(&seal[..SEAL]);
        Ok(Self {
            access_token: format!("{ACCESS_PREFIX}{}", hash::random_string(40)),
            refresh_token: format!("{sealed}.{seal}"),
            expires_in: ACCESS_LIFETIME.num_seconds(),
            scope: scope.replace(',', " "),
        })
    }

    /// The family of a refresh token: what's between its prefix and the next `_`.
    fn family(refresh_token: &str) -> Option<&str> {
        let (family, _) = refresh_token
            .strip_prefix(REFRESH_PREFIX)?
            .split_once('_')?;
        Some(family)
    }

    /// Whether m8r made `refresh_token` with this secret: its last part is the seal of the
    /// rest.
    fn is_sealed(secret: &str, refresh_token: &str) -> ModelResult<bool> {
        let Some((sealed, seal)) = refresh_token.rsplit_once('.') else {
            return Ok(false);
        };
        let Ok(seal) = URL_SAFE_NO_PAD.decode(seal) else {
            return Ok(false);
        };
        // In constant time: the answer mustn't say how much of a guess was right.
        let ours = Self::seal(secret, sealed)?;
        Ok(seal.len() == SEAL && ours.verify_truncated_left(&seal).is_ok())
    }

    /// The HMAC of a refresh token under m8r's secret. Its first words keep it apart from
    /// anything else that the secret signs.
    fn seal(secret: &str, sealed: &str) -> ModelResult<Hmac<Sha256>> {
        let mut seal =
            Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(ModelError::to_msg)?;
        seal.update(b"m8r refresh token\n");
        seal.update(sealed.as_bytes());
        Ok(seal)
    }
}

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {
    async fn before_save<C>(self, _db: &C, insert: bool) -> std::result::Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
        if !insert && self.updated_at.is_unchanged() {
            let mut this = self;
            this.updated_at = sea_orm::ActiveValue::Set(chrono::Utc::now().into());
            Ok(this)
        } else {
            Ok(self)
        }
    }
}

impl Model {
    /// Whether a client can use the connection: its code was exchanged.
    #[must_use]
    pub fn is_open(&self) -> bool {
        !self.refresh_digest.is_empty()
    }

    /// What the owner approved, the newest first, each with its client: the connections that
    /// a client can use, and those whose code no client exchanged yet, which the owner can
    /// revoke too. What's over is forgotten first.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn list(db: &DatabaseConnection) -> ModelResult<Vec<(Self, oauth_clients::Model)>> {
        Self::prune(db).await?;
        let open = Entity::find()
            .order_by_desc(Column::Id)
            .find_also_related(oauth_clients::Entity)
            .all(db)
            .await?;
        let with_client = |(connection, client): (Self, Option<_>)| Some((connection, client?));
        Ok(open.into_iter().filter_map(with_client).collect())
    }

    /// Keep what the owner approved, and give the code that the client exchanges for its
    /// tokens. Err: the owner left no scope checked.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn approve(
        db: &DatabaseConnection,
        approval: &Approval<'_>,
    ) -> ModelResult<Checked<String>> {
        // The owner can narrow what the client asked for, and nothing more.
        let scope: Vec<&str> = offered(approval.requested)
            .into_iter()
            .filter(|name| approval.granted.iter().any(|granted| granted == name))
            .collect();
        if scope.is_empty() {
            return Ok(Err(
                "Leave at least one scope checked, or deny the request.".to_string(),
            ));
        }
        let code = hash::random_string(40);
        let mut row = ActiveModel::new();
        row.oauth_client_id = Set(approval.client.id);
        row.scope = Set(scope.join(","));
        row.resource = Set(approval.resource.to_string());
        row.redirect_uri = Set(approval.redirect_uri.to_string());
        row.code_challenge = Set(approval.code_challenge.to_string());
        row.code_digest = Set(digest(&code));
        row.code_expires_at = Set((Utc::now() + CODE_LIFETIME).into());
        row.insert(db).await?;
        // After the row is there: a client that has a connection stays.
        Self::prune(db).await?;
        Ok(Ok(code))
    }

    /// Give a client the tokens of the connection that its code is for. `resource` is the
    /// MCP endpoint's address now, and `secret` is m8r's, for the refresh token's seal.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn exchange(
        db: &DatabaseConnection,
        resource: &str,
        secret: &str,
        request: &Exchange<'_>,
    ) -> ModelResult<Result<Tokens, Problem>> {
        let refused = |error, why: &str| Ok(Err(Problem::new(error, why)));
        if oauth_clients::document(request.client_id).is_err() {
            return refused(CLIENT, NO_CLIENT);
        }
        // m8r may have forgotten a client that it knew. That's no fault of the client's
        // name, so it gets the answer of a code that isn't its own.
        let client = oauth_clients::Model::of(db, request.client_id).await?;
        let found = Entity::find()
            .filter(Column::CodeDigest.eq(digest(request.code)))
            .one(db)
            .await?;
        let Some(connection) = found else {
            return refused(GRANT, "That code isn't one of m8r's.");
        };
        if client.is_none_or(|client| client.id != connection.oauth_client_id) {
            return refused(GRANT, "That code was given to another client.");
        }
        if connection.code_expires_at < Utc::now() {
            return refused(GRANT, "That code has expired.");
        }
        if !verifies(&connection.code_challenge, request.code_verifier) {
            return refused(GRANT, "The code_verifier isn't the code_challenge's.");
        }
        let asked = request.resource.unwrap_or(resource);
        if !is_resource(resource, &connection.resource) || !is_resource(resource, asked) {
            return refused(TARGET, "That code is for another resource.");
        }

        // Only the first of two requests finds the tokens blank.
        let tokens = Tokens::new(secret, &hash::random_string(24), &connection.scope)?;
        let first = connection
            .issue(db, &tokens, Column::RefreshDigest.eq(""))
            .await?;
        if !first {
            // Whoever has a used code may have taken it, so the tokens that it gave end with
            // it (OAuth 2.1, section 4.1.3).
            let why = "That code was used before, so its connection ended.";
            return connection.end(db, why).await;
        }
        Ok(Ok(tokens))
    }

    /// Give a client its next tokens for a refresh token, which is then used up. `resource`
    /// is the MCP endpoint's address now, and `secret` is m8r's, which sealed the token.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn refresh(
        db: &DatabaseConnection,
        resource: &str,
        secret: &str,
        request: &Refresh<'_>,
    ) -> ModelResult<Result<Tokens, Problem>> {
        let refused = |error, why: &str| Ok(Err(Problem::new(error, why)));
        let unknown = "That refresh token isn't one of m8r's, or its connection ended.";
        // A client of a kind that m8r doesn't take learns that first, whatever else it sent.
        let named = request.client_id;
        if named.is_some_and(|client_id| oauth_clients::document(client_id).is_err()) {
            return refused(CLIENT, NO_CLIENT);
        }
        let Some(family) = Tokens::family(request.refresh_token) else {
            return refused(GRANT, unknown);
        };
        let found = Entity::find()
            .filter(Column::FamilyDigest.eq(digest(family)))
            .one(db)
            .await?;
        // A connection that ended took its client with it, or will. So the client learns
        // that its token is over, and not that m8r doesn't know it.
        let Some(connection) = found else {
            return refused(GRANT, unknown);
        };
        if let Some(client_id) = named {
            let client = oauth_clients::Model::of(db, client_id).await?;
            if client.is_none_or(|client| client.id != connection.oauth_client_id) {
                return refused(GRANT, "That refresh token was given to another client.");
            }
        }
        let used = "That refresh token was used before, so its connection ended.";
        let presented = digest(request.refresh_token);
        let sealed = Tokens::is_sealed(secret, request.refresh_token)?;
        if connection.refresh_digest != presented {
            // Only a token that m8r made was ever in use. Other text with the family in it,
            // such as a token that was cut short, ends nothing.
            if !sealed {
                return refused(GRANT, unknown);
            }
            // A used token that comes back is in a second pair of hands: the client's or a
            // thief's, and m8r can't tell which (OAuth 2.1, section 4.3.1).
            return connection.end(db, used).await;
        }
        if !sealed {
            // The connection's own token, with the seal of a secret that m8r had before. Once
            // it was used, m8r couldn't tell it from other text when it came back. So it gets
            // no next token, and the client asks the owner again.
            let why = "m8r's secret changed after that refresh token, so its connection ended.";
            return connection.end(db, why).await;
        }
        if connection
            .refresh_expires_at
            .is_none_or(|at| at < Utc::now())
        {
            return connection.end(db, "That refresh token has expired.").await;
        }
        let asked = request.resource.unwrap_or(resource);
        if !is_resource(resource, &connection.resource) || !is_resource(resource, asked) {
            return refused(TARGET, "That refresh token is for another resource.");
        }
        // A client can ask for less than it has, and for nothing else (OAuth 2.1, section
        // 4.3.1). m8r gives what the connection has, and says so in the answer.
        let covered = |name: &str| connection.scope.split(',').any(|has| has == name);
        let asked_scope = request.scope.unwrap_or_default().split(' ');
        if !asked_scope.filter(|name| !name.is_empty()).all(covered) {
            return refused(SCOPE, "The connection doesn't cover that scope.");
        }

        let tokens = Tokens::new(secret, family, &connection.scope)?;
        let first = connection
            .issue(db, &tokens, Column::RefreshDigest.eq(presented))
            .await?;
        if !first {
            // Another request used the token in the meantime, so this one came back.
            return connection.end(db, used).await;
        }
        Ok(Ok(tokens))
    }

    /// End the connection, and refuse the request that ended it with `why`. The refusal
    /// says which connection that was.
    async fn end(self, db: &DatabaseConnection, why: &str) -> ModelResult<Result<Tokens, Problem>> {
        let ended = Some(self.id);
        self.delete(db).await?;
        Ok(Err(Problem {
            ended,
            ..Problem::new(GRANT, why)
        }))
    }

    /// Put the digests of `tokens` in the connection's row, if the row is still as `unused`
    /// says. False: another request changed it first.
    async fn issue(
        &self,
        db: &DatabaseConnection,
        tokens: &Tokens,
        unused: Expr,
    ) -> ModelResult<bool> {
        let now = Utc::now();
        let family = Tokens::family(&tokens.refresh_token).unwrap_or_default();
        let issued = Entity::update_many()
            .col_expr(Column::UpdatedAt, Expr::value(now))
            .col_expr(
                Column::AccessDigest,
                Expr::value(digest(&tokens.access_token)),
            )
            .col_expr(Column::AccessExpiresAt, Expr::value(now + ACCESS_LIFETIME))
            .col_expr(Column::FamilyDigest, Expr::value(digest(family)))
            .col_expr(
                Column::RefreshDigest,
                Expr::value(digest(&tokens.refresh_token)),
            )
            .col_expr(
                Column::RefreshExpiresAt,
                Expr::value(now + REFRESH_LIFETIME),
            )
            .filter(Column::Id.eq(self.id))
            .filter(unused)
            .exec(db)
            .await?;
        Ok(issued.rows_affected == 1)
    }

    /// The connection that `token` is the access token of, if the token works now at the MCP
    /// endpoint, whose address is `resource`. The use is written down.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn of_access(
        db: &DatabaseConnection,
        resource: &str,
        token: &str,
    ) -> ModelResult<Option<Self>> {
        if !token.starts_with(ACCESS_PREFIX) {
            return Ok(None);
        }
        let found = Entity::find()
            .filter(Column::AccessDigest.eq(digest(token)))
            .one(db)
            .await?;
        let now = Utc::now();
        // A token is for the address that it was approved for: m8r may have moved.
        let works = |connection: &Self| {
            connection.access_expires_at.is_some_and(|at| at > now)
                && is_resource(resource, &connection.resource)
        };
        let Some(connection) = found.filter(works) else {
            return Ok(None);
        };
        if connection
            .last_used_at
            .is_none_or(|at| now.signed_duration_since(at) > USED_EVERY)
        {
            Entity::update_many()
                .col_expr(Column::LastUsedAt, Expr::value(now))
                .filter(Column::Id.eq(connection.id))
                .exec(db)
                .await?;
        }
        Ok(Some(connection))
    }

    /// End a connection: its tokens stop working at once.
    ///
    /// # Errors
    /// When there's no such connection or the query fails.
    pub async fn revoke(db: &DatabaseConnection, id: i64) -> ModelResult<()> {
        if Entity::delete_by_id(id).exec(db).await?.rows_affected == 0 {
            return Err(ModelError::EntityNotFound);
        }
        Ok(())
    }

    /// Forget what's over: a code that no client exchanged in time, a connection whose
    /// refresh token expired, and then the clients that are left with nothing.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn prune(db: &DatabaseConnection) -> ModelResult<()> {
        let now = Utc::now();
        let never_opened = Condition::all()
            .add(Column::RefreshDigest.eq(""))
            .add(Column::CodeExpiresAt.lt(now));
        let expired = Condition::all()
            .add(Column::RefreshDigest.ne(""))
            .add(Column::RefreshExpiresAt.lt(now));
        Entity::delete_many()
            .filter(Condition::any().add(never_opened).add(expired))
            .exec(db)
            .await?;
        oauth_clients::Model::prune(db).await
    }
}
