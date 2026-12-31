use axum_test::TestResponse;
use loco_rs::{testing::prelude::*, TestServer};
use m8r::{
    app::App,
    models::{
        errors,
        passkeys::{ActiveModel, Model},
        sessions,
    },
};
use sea_orm::{ActiveModelBehavior, ActiveModelTrait, Set};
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

/// The device's answer to the prompt that `start` began, sent with that prompt's cookie and
/// no other.
async fn answered(
    request: &TestServer,
    device: &mut SoftPasskey,
    start: &TestResponse,
) -> TestResponse {
    let url = Url::parse(ORIGIN).unwrap();
    let answer = device.do_authentication(url, start.json()).unwrap();
    request
        .post(VERIFY)
        .clear_cookies()
        .do_not_save_cookies()
        .add_cookie(start.cookie("m8r_passkey"))
        .json(&answer)
        .await
}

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
async fn a_code_enrolls_a_passkey_that_later_starts_its_own_session() {
    signed_in(|request, ctx| async move {
        let page = request.get("/passkeys").await;
        assert_eq!(page.status_code(), 200, "{}", page.text());
        assert!(page.text().contains("Add passkey"));
        assert_eq!(page.header("cache-control"), "no-store");
        // The session is a sign-in code's, which is there to add a passkey. Until it has
        // one, it makes no code for another device.
        let now = "Add a passkey on this device now.";
        let no_code = "This session makes no sign-in code until it has a passkey.";
        assert!(page.text().contains(now), "{}", page.text());
        assert!(page.text().contains("You haven't added a passkey yet."));
        assert!(page.text().contains("none yet: a sign-in code"));
        assert!(page.text().contains(no_code));
        assert!(!page.text().contains("New sign-in code"));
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
        // The list names its columns as the table has them. On a narrow screen a row has no
        // head over it, so each time says its column's name.
        assert!(page.contains("<th>Created at</th><th>Last used at</th>"));
        assert!(page.contains(r#"<td class="nowrap" data-label="Created at">20"#));
        assert!(page.contains(r#"<td class="nowrap" data-label="Last used at">Never</td>"#));
        // The passkey is there, so the page asks for it no more. The session is the
        // passkey's now, and it still ends when it did before: 8 hours after its start.
        // The list goes on saying how it started.
        assert!(!page.contains(now), "{page}");
        assert!(!page.contains("none yet: a sign-in code"), "{page}");
        let listed = "<td>My &lt;key&gt;<br><small>started with a sign-in code</small>\
                      <br><small>this browser</small></td>";
        assert!(page.contains(listed), "{page}");
        assert!(page.contains("and ends its sessions."), "{page}");
        assert!(!page.contains(no_code) && page.contains("New sign-in code"));
        let (by_code, its) = sessions::Model::list(&ctx.db).await.unwrap().remove(0);
        assert!(by_code.by_code);
        assert_eq!(by_code.passkey_id, Some(row.id));
        assert_eq!(its.unwrap().id, row.id);
        let ends = by_code.expires_at.to_utc() - by_code.created_at.to_utc();
        assert!(ends <= chrono::Duration::hours(8) + chrono::Duration::seconds(10));
        assert!(ends > chrono::Duration::hours(8) - chrono::Duration::seconds(10));
        let again = request.post(REGISTER).json(&json!({"name":"Second"})).await;
        assert_eq!(
            again.json::<Value>()["publicKey"]["excludeCredentials"][0]["id"],
            row.credential_id
        );

        let out = request.post("/passkeys/sign-out").await;
        assert_eq!(location(&out), "/");
        let locked = request.get("/git_items").await;
        assert_eq!(locked.status_code(), 401);
        assert!(locked.text().contains("Sign in with a passkey"));
        assert!(locked.text().contains("<pre>m8r code</pre>"));
        assert!(sessions::Model::list(&ctx.db).await.unwrap().is_empty());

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
        // The cookie lives as long as the session's row can: 30 days.
        let lasts = cookie.max_age().unwrap().whole_seconds();
        assert!(lasts <= 2_592_000 && lasts > 2_591_990, "{lasts}");
        assert_eq!(cookie.http_only(), Some(true));
        assert_eq!(request.get("/git_items").await.status_code(), 200);
        // The session's row says which passkey started it, and that it ends in 30 days at
        // the latest. The page says the same.
        let (session, passkey) = sessions::Model::list(&ctx.db).await.unwrap().remove(0);
        assert!(!session.by_code);
        assert_eq!(session.passkey_id, Some(row.id));
        assert_eq!(passkey.unwrap().id, row.id);
        let ends = session.expires_at.to_utc() - chrono::Utc::now();
        assert!(ends <= chrono::Duration::days(30));
        assert!(ends > chrono::Duration::days(30) - chrono::Duration::seconds(10));
        let page = request.get("/passkeys").await.text();
        let list = page.split_once("<h2>Sessions</h2>").unwrap().1;
        let list = list.split_once("</table>").unwrap().0;
        assert!(list.contains("<td>My &lt;key&gt;<br><small>this browser</small></td>"));
        assert!(!list.contains("none yet: a sign-in code"), "{list}");
        assert!(!list.contains("started with a sign-in code"), "{list}");
        assert!(!page.contains(now), "{page}");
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
async fn a_full_login_queue_takes_a_new_prompt_and_ends_only_its_oldest() {
    signed_in(|request, _| async move {
        // Two devices: a sign-in changes its passkey's row, which ends that passkey's other
        // prompts.
        let mut device = register(&request).await;
        let mut other = register(&request).await;
        // 64 prompts wait, which is as many as m8r keeps: anyone can start one.
        let mut waiting = Vec::new();
        for _ in 0..64 {
            let start = request
                .post(LOGIN)
                .clear_cookies()
                .do_not_save_cookies()
                .await;
            assert_eq!(start.status_code(), 200);
            waiting.push(start);
        }
        // One more is taken as the others were, so the device signs in.
        let new = request
            .post(LOGIN)
            .clear_cookies()
            .do_not_save_cookies()
            .await;
        assert_eq!(new.status_code(), 200);
        let signed = answered(&request, &mut device, &new).await;
        assert_eq!(signed.status_code(), 200);

        // The oldest prompt went for it, and no other: the second one still signs in.
        let gone = answered(&request, &mut device, &waiting[0]).await;
        assert_eq!(gone.status_code(), 401);
        assert!(gone.text().contains("That prompt expired. Try again."));
        let kept = answered(&request, &mut other, &waiting[1]).await;
        assert_eq!(kept.status_code(), 200);
        // A full list of prompts to sign in keeps no passkey from being added.
        register(&request).await;
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_passkey_whose_row_m8r_cant_read_is_an_error_and_keeps_no_other_out() {
    signed_in(|request, ctx| async move {
        let mut device = register(&request).await;
        // A row that holds no passkey, as a hand in the database leaves one.
        let mut bad = ActiveModel::new();
        bad.name = Set("Old phone".into());
        bad.credential_id = Set("old-phone".into());
        bad.credential = Set("{".into());
        let bad = bad.insert(&ctx.db).await.unwrap();
        let subject = format!("passkey {}", bad.id);
        let raised = || async {
            let open = errors::Model::open(&ctx.db).await.unwrap();
            open.into_iter().find(|error| error.subject == subject)
        };
        assert!(raised().await.is_none());

        // The other passkey signs in as before, and a device adds one.
        let start = request.post(LOGIN).await;
        assert_eq!(start.status_code(), 200, "{}", start.text());
        let signed = answered(&request, &mut device, &start).await;
        assert_eq!(signed.status_code(), 200, "{}", signed.text());
        register(&request).await;

        // The error names the passkey and says what to do. Every page shows it, and leads to
        // the Passkeys page.
        assert_eq!(
            raised().await.unwrap().message,
            "m8r can't read the passkey Old phone, so it signs nobody in. Remove it on the \
             Passkeys page, and add a passkey again from its device."
        );
        let page = request.get("/errors").await.text();
        assert!(page.contains("read the passkey Old phone"), "{page}");
        assert!(page.contains(r#"href="/passkeys""#), "{page}");

        // The error is over when the passkey is removed.
        let removed = request.post(&format!("/passkeys/{}/remove", bad.id)).await;
        assert_eq!(removed.status_code(), 303);
        assert!(raised().await.is_none());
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
async fn removing_a_passkey_ends_its_sessions() {
    signed_in(|request, ctx| async move {
        // A device signs in with a code and adds its passkey: the test's own browser. Its
        // session is the passkey's from then on.
        let mut device = register(&request).await;
        let id = Model::list(&ctx.db).await.unwrap()[0].id;
        // Two more browsers sign in with the passkey.
        let mut cookies = Vec::new();
        for _ in 0..2 {
            let start = request
                .post(LOGIN)
                .clear_cookies()
                .do_not_save_cookies()
                .await;
            let response = device
                .do_authentication(Url::parse(ORIGIN).unwrap(), start.json())
                .unwrap();
            let finish = request
                .post(VERIFY)
                .clear_cookies()
                .do_not_save_cookies()
                .add_cookie(start.cookie("m8r_passkey"))
                .json(&response)
                .await;
            assert_eq!(finish.status_code(), 200, "{}", finish.text());
            let cookie = finish.cookie("loco_session");
            cookies.push(format!("{}={}", cookie.name(), cookie.value()));
        }
        let status = |cookie: String, path: &'static str| {
            let request = &request;
            async move {
                let look = request.get(path).clear_cookies().do_not_save_cookies();
                look.add_header("cookie", cookie).await.status_code()
            }
        };
        for cookie in &cookies {
            assert_eq!(status(cookie.clone(), "/git_items").await, 200);
        }
        // The device is lost, and whoever has it makes a sign-in code to keep a way in.
        let page = request.post("/sign_in_codes").await.text();
        let kept = page.split_once("<strong><code>").unwrap().1[..9].to_string();
        // The owner signs in on another device with a new code, and removes the passkey
        // there.
        let code = crate::support::code(&ctx).await;
        let other = request
            .post("/sign_in_codes/use")
            .clear_cookies()
            .do_not_save_cookies()
            .form(&[("code", &code)])
            .await;
        assert_eq!(other.status_code(), 303);
        let other = other.cookie("loco_session");
        let other = format!("{}={}", other.name(), other.value());
        assert_eq!(sessions::Model::list(&ctx.db).await.unwrap().len(), 4);

        let removed = request
            .post(&format!("/passkeys/{id}/remove"))
            .clear_cookies()
            .do_not_save_cookies()
            .add_header("cookie", &*other)
            .await;
        assert_eq!(location(&removed), "/passkeys");

        // Their rows went with the passkey's row, so their cookies open nothing: the
        // sessions that the passkey started, and the lost device's own, which a code
        // started 8 hours ago at most.
        for cookie in &cookies {
            for path in ["/git_items", "/api/agent_task_runs", "/static/m8r.css"] {
                assert_eq!(status(cookie.clone(), path).await, 401, "{path}");
            }
        }
        for path in ["/passkeys", "/api/agent_task_runs", "/static/m8r.css"] {
            assert_eq!(request.get(path).await.status_code(), 401, "{path}");
        }
        let start = request.post(REGISTER).json(&json!({"name":"Again"})).await;
        assert_eq!(start.status_code(), 401);
        // The code that the lost device made went with its session, so it's no way in.
        let res = request
            .post("/sign_in_codes/use")
            .clear_cookies()
            .do_not_save_cookies()
            .form(&[("code", &kept)])
            .await;
        assert_eq!(res.status_code(), 401);
        assert!(res.maybe_header("set-cookie").is_none());
        // The session that removed it has no passkey, and stays.
        let left = sessions::Model::list(&ctx.db).await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].0.passkey_id, None);
        assert_eq!(status(other, "/passkeys").await, 200);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn sign_in_needs_the_same_origin_and_management_needs_a_session() {
    request::<App, _, _>(|request, ctx| async move {
        let all = token(&ctx, "session", "all").await;
        for path in [
            REGISTER,
            ENROLL,
            "/passkeys/1/remove",
            "/passkeys/sign-out",
            "/sessions/end",
            "/sessions/1/end",
            "/sign_in_codes",
        ] {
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
        for path in [LOGIN, VERIFY, "/sign_in_codes/use"] {
            assert_eq!(request.post(path).await.status_code(), 403);
            let bearer = request.post(path).authorization_bearer(&all).await;
            assert_eq!(bearer.status_code(), 403, "{path}");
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
