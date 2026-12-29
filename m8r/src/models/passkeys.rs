pub use super::_entities::passkeys::{ActiveModel, Column, Entity, Model};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use loco_rs::prelude::*;
use sea_orm::SqlErr;
use webauthn_rs::prelude::{
    COSEAlgorithm, CreationChallengeResponse, Passkey, PasskeyAuthentication, PasskeyRegistration,
    PublicKeyCredential, RegisterPublicKeyCredential, RequestChallengeResponse, Url, Webauthn,
    WebauthnBuilder, WebauthnError,
};

use super::errors;
use crate::settings::Settings;

pub type Passkeys = Entity;

impl ActiveModelBehavior for ActiveModel {}

// m8r's single account gets a stable, opaque WebAuthn user handle.
const ACCOUNT: Uuid = Uuid::from_u128(0xe1a699d7_f0d64ee8_b6f4178d_8219b006);
pub(crate) const INVALID: &str = "Couldn't verify the passkey. Try again.";
const ALREADY_REGISTERED: &str = "That passkey is already registered.";

// Only a signed-in browser can enroll. Keep public sign-in failures generic.
fn registration_error(error: &WebauthnError) -> Error {
    // Display gives the library's reason without the credential or nested parser data.
    tracing::warn!(reason = %error, "Passkey registration failed");
    let message = match error {
        WebauthnError::UserNotVerified => {
            "Your passkey provider didn't confirm your identity. Enable user verification \
             for passkeys in your password manager or use your device's screen lock, then try again."
        }
        WebauthnError::UserNotPresent => {
            "Your device didn't confirm your presence. Try again and complete the device prompt."
        }
        WebauthnError::COSEKeyRSANEInvalid => {
            "Your provider returned an RSA key size m8r can't use. Try a provider or device \
             that supports ES256 passkeys."
        }
        WebauthnError::MismatchedChallenge | WebauthnError::ChallengeNotFound => {
            "The passkey doesn't match the latest prompt. Close other prompts and try again \
             in one tab."
        }
        WebauthnError::InvalidRPOrigin
        | WebauthnError::InvalidRPIDHash
        | WebauthnError::CredentialCrossOrigin => {
            "The passkey doesn't match this site. Open m8r directly at its configured address \
             and try again."
        }
        WebauthnError::CredentialAlreadyExists | WebauthnError::CredentialExcludedFromRequest => {
            ALREADY_REGISTERED
        }
        _ => "m8r couldn't verify the registration response. Try another passkey provider \
              or check the web service log.",
    };
    Error::BadRequest(message.to_string())
}

/// Use the configured public origin even behind nginx. Never infer it from the request.
fn site(ctx: &AppContext) -> Result<Webauthn> {
    let origin = Url::parse(&Settings::from_context(ctx)?.url).or_err("Invalid public URL")?;
    let Some(domain) = origin.domain() else {
        return bad_request("Passkeys need a domain name.");
    };
    if origin.scheme() != "https" && !(domain == "localhost" && origin.scheme() == "http") {
        return bad_request("Passkeys need HTTPS or localhost.");
    }
    WebauthnBuilder::new(domain, &origin)
        .and_then(|builder| builder.rp_name("m8r").build())
        .or_err("Couldn't set up WebAuthn for m8r's public URL")
}

impl Model {
    /// # Errors
    /// When the query fails.
    pub async fn list(db: &DatabaseConnection) -> ModelResult<Vec<Self>> {
        Ok(Entity::find().order_by_desc(Column::Id).all(db).await?)
    }

    /// Remove a passkey. Its sessions go with it (see `sessions`).
    ///
    /// # Errors
    /// When the query fails or there's no passkey with this id.
    pub async fn remove(db: &DatabaseConnection, id: i64) -> ModelResult<()> {
        if Entity::delete_by_id(id).exec(db).await?.rows_affected == 0 {
            return Err(ModelError::EntityNotFound);
        }
        // An error about its row is over with it.
        errors::Model::clear(db, &errors::passkey(id)).await
    }

    fn key(&self) -> Result<Passkey> {
        Ok(serde_json::from_str(&self.credential)?)
    }

    /// The passkeys whose rows m8r can read, each with its key. A row that it can't read
    /// signs nobody in, and keeps no other passkey out: it's an error, which names the
    /// passkey, until someone removes it.
    async fn readable(db: &DatabaseConnection) -> ModelResult<Vec<(Self, Passkey)>> {
        let mut readable = Vec::new();
        for row in Self::list(db).await? {
            if let Ok(key) = row.key() {
                readable.push((row, key));
                continue;
            }
            // Why the row doesn't read stays out: it could say what the row holds.
            let message = format!(
                "m8r can't read the passkey {}, so it signs nobody in. Remove it on the \
                 Passkeys page, and add a passkey again from its device.",
                row.name
            );
            errors::Model::raise(db, &errors::passkey(row.id), &message, None).await?;
        }
        Ok(readable)
    }
}

/// The state that stays on the server between the two halves of a passkey prompt.
pub(crate) enum Challenge {
    Registration(PasskeyRegistration, String),
    Login(PasskeyAuthentication, Vec<Model>),
}

impl Challenge {
    pub async fn register(
        ctx: &AppContext,
        name: &str,
    ) -> Result<(CreationChallengeResponse, Self)> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 80 {
            return bad_request("Give the passkey a name of 1 to 80 characters.");
        }
        let keys = Model::readable(&ctx.db).await?;
        let exclude = keys.iter().map(|(_, key)| key.cred_id().clone()).collect();
        let (mut options, state) = site(ctx)?
            .start_passkey_registration(ACCOUNT, "m8r", "m8r", Some(exclude))
            .or_err("Couldn't start passkey registration")?;
        // LastPass can choose an RSA key size webauthn-rs rejects. Prefer ES256
        // while keeping the library's other algorithms for devices that need them.
        options
            .public_key
            .pub_key_cred_params
            .sort_by_key(|param| param.cose_alg() != Some(COSEAlgorithm::ES256));
        Ok((options, Self::Registration(state, name.to_string())))
    }

    /// Check what a device made, keep its passkey, and give the passkey's id.
    pub async fn enroll(
        self,
        ctx: &AppContext,
        response: RegisterPublicKeyCredential,
    ) -> Result<i64> {
        let Self::Registration(state, name) = self else {
            return unauthorized(INVALID);
        };
        let key = site(ctx)?
            .finish_passkey_registration(&response, &state)
            .map_err(|error| registration_error(&error))?;
        let mut row = ActiveModel::new();
        row.name = Set(name);
        row.credential_id = Set(URL_SAFE_NO_PAD.encode(key.cred_id()));
        row.credential = Set(serde_json::to_string(&key)?);
        match row.insert(&ctx.db).await {
            Ok(row) => Ok(row.id),
            Err(err) if matches!(err.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) => {
                bad_request(ALREADY_REGISTERED)
            }
            Err(err) => Err(err.into()),
        }
    }

    pub async fn login(ctx: &AppContext) -> Result<(RequestChallengeResponse, Self)> {
        let (rows, keys): (Vec<_>, Vec<_>) = Model::readable(&ctx.db).await?.into_iter().unzip();
        if rows.is_empty() {
            return bad_request("No passkeys yet. Use a sign-in code first.");
        }
        let (options, state) = site(ctx)?
            .start_passkey_authentication(&keys)
            .or_err("Couldn't start passkey sign-in")?;
        Ok((options, Self::Login(state, rows)))
    }

    /// Check what a device signed, and give the id of the passkey that signed it.
    pub async fn verify(self, ctx: &AppContext, response: PublicKeyCredential) -> Result<i64> {
        let Self::Login(state, rows) = self else {
            return unauthorized(INVALID);
        };
        if response
            .get_user_unique_id()
            .is_some_and(|id| id != ACCOUNT.as_bytes())
        {
            return unauthorized(INVALID);
        }
        let signed = site(ctx)?
            .finish_passkey_authentication(&response, &state)
            .map_err(|_| Error::Unauthorized(INVALID.to_string()))?;
        let id = URL_SAFE_NO_PAD.encode(signed.cred_id());
        let Some(row) = rows.into_iter().find(|row| row.credential_id == id) else {
            return unauthorized(INVALID);
        };
        let mut key = row.key()?;
        key.update_credential(&signed);
        // A key may have been removed or its counter advanced while the device was asking.
        // Commit only against the credential that WebAuthn actually verified.
        let now = chrono::Utc::now();
        let updated = Entity::update_many()
            .filter(Column::Id.eq(row.id))
            .filter(Column::Credential.eq(row.credential))
            .col_expr(
                Column::Credential,
                Expr::value(serde_json::to_string(&key)?),
            )
            .col_expr(Column::LastUsedAt, Expr::value(now))
            .col_expr(Column::UpdatedAt, Expr::value(now))
            .exec(&ctx.db)
            .await?;
        if updated.rows_affected != 1 {
            return unauthorized(INVALID);
        }
        Ok(row.id)
    }
}
