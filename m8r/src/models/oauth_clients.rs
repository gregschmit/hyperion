//! The clients that sign in to the MCP endpoint with OAuth: Claude, or another program that
//! speaks the Model Context Protocol.
//!
//! A client's `client_id` is the HTTPS address of a document that describes it (a Client ID
//! Metadata Document), and m8r reads the document from there. So the address's host says whose
//! the client is, and nobody registers a client at m8r.
//!
//! A row is what m8r last read of a client's document. The consent page shows it, the owner's
//! answer goes by it with no second read, and the Connections page names the client by it
//! when the document is out of reach. A client is a public client: it holds no secret. One
//! with no connection is forgotten a day after m8r last read its document.

pub use super::_entities::oauth_clients::{ActiveModel, Column, Entity, Model};
use chrono::Utc;
use loco_rs::prelude::*;
use sea_orm::sea_query::{OnConflict, Query};
use serde::Deserialize;
use url::{Host, Url};

use super::{_entities::connections, Checked};

pub type OauthClients = Entity;

/// How long m8r goes by what it read of a client's document: the time that the owner has to
/// answer a consent page. A client with no connection is forgotten after that.
pub const UNUSED: chrono::Duration = chrono::Duration::hours(24);

/// How long a `client_id` can be.
pub const LENGTH: usize = 500;

/// How long a `client_name` can be.
pub const NAME_LENGTH: usize = 100;

/// What m8r puts in the query of a redirect URI: its answer to the client (OAuth 2.1, and
/// RFC 9207 for `iss`). A redirect URI has none of these itself, so that each is there once.
const ANSWER: [&str; 6] = [
    "code",
    "state",
    "iss",
    "error",
    "error_description",
    "error_uri",
];

/// What a client's document says of the client, by the names of RFC 7591. m8r reads these and
/// no others.
#[derive(Debug, Default, Deserialize)]
pub struct Metadata {
    pub client_id: Option<String>,
    pub client_name: Option<String>,
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    pub token_endpoint_auth_method: Option<String>,
    pub grant_types: Option<Vec<String>>,
    pub response_types: Option<Vec<String>>,
    /// Whether the document has `client_secret` or `client_secret_expires_at`, with any
    /// value: no document may (the Client ID Metadata Document draft, section 4.1).
    #[serde(skip)]
    pub has_secret: bool,
}

impl Metadata {
    /// Read a client's document.
    ///
    /// # Errors
    /// When it isn't JSON of that shape.
    pub fn read(json: &[u8]) -> Checked<Self> {
        let wrong = || {
            "The document must be a JSON object, with redirect_uris as a list of addresses and \
             client_name as text."
                .to_string()
        };
        // As an object first: serde also reads a list as the fields in their order, which is
        // no metadata, and it reads a field that's `null` as one that isn't there.
        let object: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(json).map_err(|_| wrong())?;
        let secret = ["client_secret", "client_secret_expires_at"];
        let has_secret = secret.iter().any(|name| object.contains_key(*name));
        // Then from the text again, where a field that's there twice is an error.
        let mut read: Self = serde_json::from_slice(json).map_err(|_| wrong())?;
        read.has_secret = has_secret;
        Ok(read)
    }

    /// The `client_name` and the `redirect_uris` as m8r keeps them, or what's wrong with
    /// what the document says.
    fn checked(&self) -> Checked<(String, String)> {
        let client_name = self.client_name.as_deref().unwrap_or_default().trim();
        if client_name.is_empty() {
            return Err("The document must give a client_name.".to_string());
        }
        if client_name.chars().count() > NAME_LENGTH || client_name.contains(is_unseen) {
            return Err(format!(
                "client_name must be at most {NAME_LENGTH} characters on one line, with none \
                 that changes the direction of the text."
            ));
        }
        if self.redirect_uris.is_empty() {
            return Err("redirect_uris must have an address.".to_string());
        }
        if !self.redirect_uris.iter().all(|uri| is_redirect_uri(uri)) {
            return Err(format!(
                "Each of redirect_uris must be an https address, or an http address on \
                 localhost, 127.0.0.1 or [::1]. It has no fragment, no user name, no space, \
                 no backslash and no character that changes the direction of the text. Its \
                 query has none of {}.",
                ANSWER.join(", ")
            ));
        }
        // What's absent is what the flow needs (RFC 7591, section 2).
        let has = |list: &Option<Vec<String>>, wanted: &str| {
            list.as_ref()
                .is_none_or(|list| list.iter().any(|one| one == wanted))
        };
        if !has(&self.grant_types, "authorization_code") || !has(&self.response_types, "code") {
            return Err(
                "m8r gives an authorization code and nothing else: grant_types must have \
                 authorization_code, and response_types must have code."
                    .to_string(),
            );
        }
        // m8r checks no client's secret or key. One that says it has one would be taken at
        // less than its word, so m8r takes only one that says it has none.
        let method = self.token_endpoint_auth_method.as_deref();
        if method.is_some_and(|method| method != "none") || self.has_secret {
            return Err(
                "m8r takes public clients only: token_endpoint_auth_method must be none, and \
                 the document must have no client_secret."
                    .to_string(),
            );
        }
        Ok((client_name.to_string(), self.redirect_uris.join("\n")))
    }
}

/// Whether a character of a name can mislead whoever reads the name: it doesn't show, and it
/// ends the line or turns the text around.
fn is_unseen(c: char) -> bool {
    // Unicode's marks, embeddings, overrides and isolates of the two directions.
    let turns = matches!(
        c,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    );
    c.is_control() || turns
}

/// Whether a host is the computer itself: where a native client listens for the answer.
fn is_loopback(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(name) => *name == "localhost",
        Host::Ipv4(address) => address.is_loopback(),
        Host::Ipv6(address) => address.is_loopback(),
    }
}

/// Whether a client may have the browser sent there: an HTTPS address, or an HTTP address on
/// the computer that the browser runs on (RFC 8252). The MCP specification allows no other.
fn is_redirect_uri(uri: &str) -> bool {
    // A URL's parser drops tabs and line ends, and m8r keeps the addresses one to a line. The
    // parser also reads `\` as `/`, and a scheme in any form: m8r compares the text.
    let odd = |c: char| is_unseen(c) || c.is_whitespace() || c == '\\';
    let plain = uri.starts_with("https://") || uri.starts_with("http://");
    if uri.contains(odd) || !plain {
        return false;
    }
    let Ok(url) = Url::parse(uri) else {
        return false;
    };
    let safe = match url.scheme() {
        "https" => url.host().is_some(),
        "http" => url.host().is_some_and(|host| is_loopback(&host)),
        _ => false,
    };
    let answers = |(name, _): (std::borrow::Cow<str>, _)| ANSWER.contains(&name.as_ref());
    safe && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && !url.query_pairs().any(answers)
}

/// A redirect URI on the computer itself, as it's written, with its port taken out. None: it
/// isn't one.
///
/// The port comes out of the text and not out of the parsed address: a URL's parser also
/// rewrites what it reads, and two addresses must be the same letter for letter.
fn loopback(uri: &str) -> Option<String> {
    let url = Url::parse(uri).ok()?;
    if url.scheme() != "http" || !url.host().is_some_and(|host| is_loopback(&host)) {
        return None;
    }
    let rest = uri.strip_prefix("http://")?;
    let (authority, after) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    // The last `:` of `[::1]` starts no port.
    let host = match authority.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|digit| digit.is_ascii_digit()) => host,
        _ => authority,
    };
    Some(format!("http://{host}{after}"))
}

/// Whether a redirect URI is on the computer that the browser runs on. Any program there can
/// get the answer that goes to it, and so say that it's the client.
#[must_use]
pub fn is_local(redirect_uri: &str) -> bool {
    loopback(redirect_uri).is_some()
}

/// The address of the document of the client `client_id`. Err: the id is no address that m8r
/// asks, for the owner to read.
///
/// The address must be written the one way that a URL's parser writes it too. So it has no
/// `.` or `..` in its path, and it's the same text wherever it's compared.
///
/// # Errors
/// When the id isn't a plain HTTPS address with a path.
pub fn document(client_id: &str) -> Checked<Url> {
    let plain = Url::parse(client_id).ok().filter(|url| {
        url.scheme() == "https"
            && client_id.len() <= LENGTH
            && url.as_str() == client_id
            && url.host().is_some()
            && url.path() != "/"
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none()
    });
    plain.ok_or_else(|| {
        format!(
            "m8r takes a client whose client_id is the HTTPS address of its metadata document, \
             and no other. The address is in its plain form, with a path and with no fragment \
             and no user name, in at most {LENGTH} characters."
        )
    })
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
    /// The addresses that the client may have the browser sent to.
    pub fn redirect_uris(&self) -> impl Iterator<Item = &str> {
        self.redirect_uris.lines()
    }

    /// Whether the client may have the browser sent to `redirect_uri`: it's one of the
    /// client's own, letter for letter. One on the computer itself can differ in its port,
    /// since a native client listens on whatever port it gets (RFC 8252, section 7.3).
    #[must_use]
    pub fn redirects_to(&self, redirect_uri: &str) -> bool {
        let asked = loopback(redirect_uri);
        self.redirect_uris()
            .any(|own| own == redirect_uri || (asked.is_some() && loopback(own) == asked))
    }

    /// The client's redirect URI, if it has one only. Such a client needn't name it in its
    /// request (OAuth 2.1, section 2.3.2).
    #[must_use]
    pub fn only_redirect_uri(&self) -> Option<&str> {
        let mut all = self.redirect_uris();
        all.next().filter(|_| all.next().is_none())
    }

    /// The host of the address that the client's document is at: who the client is.
    #[must_use]
    pub fn host(&self) -> String {
        let url = document(&self.client_id).ok();
        let host = url.as_ref().and_then(Url::host_str);
        host.unwrap_or_default().to_string()
    }

    /// The client `client_id`, if m8r read its document and didn't forget it.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn of(db: &DatabaseConnection, client_id: &str) -> ModelResult<Option<Self>> {
        let found = Entity::find().filter(Column::ClientId.eq(client_id));
        Ok(found.one(db).await?)
    }

    /// The client `client_id` as a consent page showed it: by a read of its document that's
    /// no older than `UNUSED`.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn shown(db: &DatabaseConnection, client_id: &str) -> ModelResult<Option<Self>> {
        let found = Entity::find()
            .filter(Column::ClientId.eq(client_id))
            .filter(Column::UpdatedAt.gte(Utc::now() - UNUSED));
        Ok(found.one(db).await?)
    }

    /// Keep what the document at the address `client_id` says, in place of what an earlier
    /// read of it said. Err: why m8r doesn't take the document, for the owner to read.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn fetched(
        db: &DatabaseConnection,
        client_id: &str,
        document: &[u8],
    ) -> ModelResult<Checked<Self>> {
        let checked = Metadata::read(document).and_then(|metadata| {
            // The document names its own address, so that no other address can serve it.
            if metadata.client_id.as_deref() != Some(client_id) {
                return Err("The document's client_id must be the address that it's at.".into());
            }
            metadata.checked()
        });
        let (client_name, redirect_uris) = match checked {
            Ok(checked) => checked,
            Err(why) => return Ok(Err(why)),
        };
        // m8r compares `updated_at` with a time of its own, so it writes both times itself:
        // the database's own default has another form.
        let now = Utc::now();
        let mut row = ActiveModel::new();
        row.created_at = Set(now.into());
        row.updated_at = Set(now.into());
        row.client_id = Set(client_id.to_string());
        row.client_name = Set(client_name);
        row.redirect_uris = Set(redirect_uris);
        let client = Entity::insert(row)
            .on_conflict(
                OnConflict::column(Column::ClientId)
                    .update_columns([Column::UpdatedAt, Column::ClientName, Column::RedirectUris])
                    .to_owned(),
            )
            .exec_with_returning(db)
            .await?;
        Self::prune(db).await?;
        Ok(Ok(client))
    }

    /// Forget the clients that have no connection and whose document m8r last read more than
    /// `UNUSED` ago.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn prune<C: ConnectionTrait>(db: &C) -> ModelResult<()> {
        Entity::delete_many()
            .filter(Column::UpdatedAt.lt(Utc::now() - UNUSED))
            .filter(Column::Id.not_in_subquery(connected()))
            .exec(db)
            .await?;
        Ok(())
    }
}

/// The clients that have a connection, for a query to leave them alone.
fn connected() -> sea_orm::sea_query::SelectStatement {
    Query::select()
        .column(connections::Column::OauthClientId)
        .from(connections::Entity)
        .to_owned()
}
