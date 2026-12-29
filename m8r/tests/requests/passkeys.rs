use loco_rs::{testing::prelude::*, TestServer};
use m8r::{app::App, models::passkeys::Model};
use serde_json::{json, Value};
use serial_test::serial;
use webauthn_authenticator_rs::{prelude::WebauthnAuthenticator, softpasskey::SoftPasskey};
use webauthn_rs::prelude::{CreationChallengeResponse, Url};

use crate::support::{location, signed_in, token};

const ORIGIN: &str = "http://localhost:5150";
const REGISTER: &str = "/passkeys/register/start";
const ENROLL: &str = "/passkeys/register/finish";
const LOGIN: &str = "/passkeys/login/start";
const VERIFY: &str = "/passkeys/login/finish";

/// A device with user verification. The same authenticator signs the later challenges.
async fn register(request: &TestServer) -> SoftPasskey {
    let mut device = SoftPasskey::new(true);
    let start = request
        .post(REGISTER)
        .json(&json!({"name": "  My <key>  "}))
        .await;
    assert_eq!(start.status_code(), 200, "{}", start.text());
    let options = start.json::<Value>();
    assert_eq!(options["publicKey"]["rp"]["id"], "localhost");
    // Prefer ES256 while retaining RS256 for RSA-only authenticators.
    let algorithms = options["publicKey"]["pubKeyCredParams"].as_array().unwrap();
    assert_eq!(algorithms[0]["alg"], -7);
    assert!(algorithms.iter().any(|param| param["alg"] == -257));
    assert_eq!(
        options["publicKey"]["authenticatorSelection"]["userVerification"],
        "required"
    );
    let response = device
        .do_registration(Url::parse(ORIGIN).unwrap(), start.json())
        .unwrap();
    let finish = request.post(ENROLL).json(&response).await;
    assert_eq!(finish.status_code(), 200, "{}", finish.text());

    // A copied handle can't spend the same challenge twice.
    let replay = request
        .post(ENROLL)
        .add_cookie(start.cookie("m8r_passkey"))
        .json(&response)
        .await;
    assert_eq!(replay.status_code(), 401);
    device
}

#[tokio::test]
#[serial]
async fn a_link_enrolls_a_passkey_that_later_starts_its_own_session() {
    signed_in(|request, ctx| async move {
        let page = request.get("/passkeys").await;
        assert_eq!(page.status_code(), 200, "{}", page.text());
        assert!(page.text().contains("Add passkey"));
        assert_eq!(page.header("cache-control"), "no-store");
        assert_eq!(request.post(LOGIN).await.status_code(), 400);
        for name in [" ", &"x".repeat(81)] {
            let start = request.post(REGISTER).json(&json!({"name":name})).await;
            assert_eq!(start.status_code(), 400);
        }

        let mut device = register(&request).await;
        let row = Model::list(&ctx.db).await.unwrap().remove(0);
        assert_eq!(row.name, "My <key>");
        assert!(row.last_used_at.is_none());
        let page = request.get("/passkeys").await.text();
        assert!(page.contains("My &lt;key&gt;"));
        assert!(!page.contains(&row.credential_id));
        // On a narrow screen a row has no head over it, so the time says its column's name.
        assert!(page.contains(r#"<td data-label="Last used">Never</td>"#));
        let again = request.post(REGISTER).json(&json!({"name":"Second"})).await;
        assert_eq!(
            again.json::<Value>()["publicKey"]["excludeCredentials"][0]["id"],
            row.credential_id
        );

        let out = request.post("/passkeys/sign-out").await;
        assert_eq!(location(&out), "/");
        let locked = request.get("/watchlist").await;
        assert_eq!(locked.status_code(), 401);
        assert!(locked.text().contains("Sign in with a passkey"));
        assert!(locked.text().contains("m8r task link"));

        let start = request.post(LOGIN).await;
        assert_eq!(start.status_code(), 200);
        assert_eq!(start.header("cache-control"), "no-store");
        let options = start.json::<Value>();
        assert_eq!(options["publicKey"]["userVerification"], "required");
        assert_eq!(
            options["publicKey"]["allowCredentials"][0]["id"],
            row.credential_id
        );
        let response = device
            .do_authentication(Url::parse(ORIGIN).unwrap(), start.json())
            .unwrap();

        // Authentication is bound to the browser that started it.
        let other = request.post(VERIFY).clear_cookies().json(&response).await;
        assert_eq!(other.status_code(), 401);
        let finish = request.post(VERIFY).json(&response).await;
        assert_eq!(finish.status_code(), 200, "{}", finish.text());
        let cookie = finish.cookie("loco_session");
        assert_eq!(cookie.max_age().unwrap().whole_seconds(), 28800);
        assert_eq!(cookie.http_only(), Some(true));
        assert_eq!(request.get("/watchlist").await.status_code(), 200);
        let used = Model::list(&ctx.db).await.unwrap().remove(0);
        assert!(used.last_used_at.is_some());
        assert_ne!(used.credential, row.credential);

        let replay = request
            .post(VERIFY)
            .clear_cookies()
            .add_cookie(start.cookie("m8r_passkey"))
            .json(&response)
            .await;
        assert_eq!(replay.status_code(), 401);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn enrollment_explains_missing_user_verification_without_saving_the_passkey() {
    signed_in(|request, ctx| async move {
        let start = request.post(REGISTER).json(&json!({"name":"Vault"})).await;
        let mut options = start.json::<CreationChallengeResponse>();
        // Simulate a provider that returns a credential without verifying the user.
        // The server still requires verification for this prompt.
        options.public_key.authenticator_selection = None;
        let response = SoftPasskey::new(false)
            .do_registration(Url::parse(ORIGIN).unwrap(), options)
            .unwrap();
        let finish = request.post(ENROLL).json(&response).await;
        assert_eq!(finish.status_code(), 400);
        assert!(finish
            .text()
            .contains("Enable user verification for passkeys"));
        assert!(Model::list(&ctx.db).await.unwrap().is_empty());
        let expired = request.post(ENROLL).json(&response).await;
        assert_eq!(expired.status_code(), 401);
        assert_eq!(
            expired.json::<Value>()["description"],
            "That prompt expired. Try again."
        );
        register(&request).await;
        assert_eq!(Model::list(&ctx.db).await.unwrap().len(), 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn enrollment_distinguishes_a_stale_prompt_from_a_different_site() {
    signed_in(|request, ctx| async move {
        let start = || request.post(REGISTER).json(&json!({"name":"Vault"}));
        let options = start().await;
        let mut device = SoftPasskey::new(true);
        let first = device
            .do_registration(Url::parse(ORIGIN).unwrap(), options.json())
            .unwrap();
        start().await;
        let stale = request.post(ENROLL).json(&first).await;
        assert_eq!(stale.status_code(), 400);
        assert!(stale.text().contains("latest prompt"));

        let options = start().await;
        let other = device
            .do_registration(Url::parse("http://localhost:5151").unwrap(), options.json())
            .unwrap();
        let mismatch = request.post(ENROLL).json(&other).await;
        assert_eq!(mismatch.status_code(), 400);
        assert!(mismatch.text().contains("configured address"));
        assert!(Model::list(&ctx.db).await.unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_full_login_queue_preserves_existing_prompts_and_allows_enrollment() {
    signed_in(|request, _| async move {
        let mut device = register(&request).await;
        let first = request
            .post(LOGIN)
            .clear_cookies()
            .do_not_save_cookies()
            .await;
        for _ in 1..64 {
            let start = request
                .post(LOGIN)
                .clear_cookies()
                .do_not_save_cookies()
                .await;
            assert_eq!(start.status_code(), 200);
        }
        let full = request
            .post(LOGIN)
            .clear_cookies()
            .do_not_save_cookies()
            .await;
        assert_eq!(full.status_code(), 429);
        assert!(full.maybe_header("set-cookie").is_none());
        register(&request).await;

        let response = device
            .do_authentication(Url::parse(ORIGIN).unwrap(), first.json())
            .unwrap();
        let finish = request
            .post(VERIFY)
            .clear_cookies()
            .add_cookie(first.cookie("m8r_passkey"))
            .json(&response)
            .await;
        assert_eq!(finish.status_code(), 200);
        assert_eq!(request.post(LOGIN).await.status_code(), 200);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_signature_must_match_this_prompt_and_each_attempt_spends_it() {
    signed_in(|request, ctx| async move {
        let mut device = register(&request).await;
        let url = Url::parse(ORIGIN).unwrap();
        let first = request.post(LOGIN).await;
        let first = device.do_authentication(url.clone(), first.json()).unwrap();
        let second = request.post(LOGIN).await;
        let second = device.do_authentication(url, second.json()).unwrap();

        // Both responses are signed by this passkey, but only the second matches the cookie.
        for (response, why) in [
            (first, "Couldn't verify the passkey. Try again."),
            (second, "That prompt expired. Try again."),
        ] {
            let finish = request.post(VERIFY).json(&response).await;
            assert_eq!(finish.status_code(), 401);
            assert!(finish.maybe_header("set-cookie").is_none());
            assert_eq!(finish.json::<Value>()["description"], why);
        }
        assert!(Model::list(&ctx.db).await.unwrap()[0]
            .last_used_at
            .is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_origin_mismatch_or_a_removal_while_signing_in_refuses_the_login() {
    signed_in(|request, ctx| async move {
        let mut device = register(&request).await;
        let id = Model::list(&ctx.db).await.unwrap()[0].id;
        for origin in ["http://localhost:5151", ORIGIN] {
            let start = request
                .post(LOGIN)
                .clear_cookies()
                .do_not_save_cookies()
                .await;
            let response = device
                .do_authentication(Url::parse(origin).unwrap(), start.json())
                .unwrap();
            if origin == ORIGIN {
                let removed = request.post(&format!("/passkeys/{id}/remove")).await;
                assert_eq!(location(&removed), "/passkeys");
            }
            let finish = request
                .post(VERIFY)
                .clear_cookies()
                .add_cookie(start.cookie("m8r_passkey"))
                .json(&response)
                .await;
            assert_eq!(finish.status_code(), 401);
            assert!(finish.maybe_header("set-cookie").is_none());
        }
        assert!(Model::list(&ctx.db).await.unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn sign_in_needs_the_same_origin_and_management_needs_a_session() {
    request::<App, _, _>(|request, ctx| async move {
        let all = token(&ctx, "session", "all").await;
        for path in [REGISTER, ENROLL, "/passkeys/1/remove", "/passkeys/sign-out"] {
            let public = request
                .post(path)
                .add_header("sec-fetch-site", "same-origin")
                .await;
            assert_eq!(public.status_code(), 401, "{path}");
            let bearer = request.post(path).authorization_bearer(&all).await;
            assert_eq!(bearer.status_code(), 403, "{path}");
        }
        assert_eq!(
            request
                .get("/passkeys")
                .authorization_bearer(&all)
                .await
                .status_code(),
            403
        );
        for path in [LOGIN, VERIFY] {
            assert_eq!(request.post(path).await.status_code(), 403);
            let other = request
                .post(path)
                .add_header("sec-fetch-site", "same-site")
                .await;
            assert_eq!(other.status_code(), 403);
            assert_eq!(request.get(path).await.status_code(), 401);
        }
    })
    .await;
}
