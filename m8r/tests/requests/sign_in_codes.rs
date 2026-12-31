use chrono::{Duration, Utc};
use loco_rs::{
    prelude::*,
    testing::request::{request, request_with_config},
    TestServer,
};
use m8r::{
    app::App,
    initializers::access,
    models::{
        sessions,
        sign_in_codes::{self, typed, LIVE, TRIES},
    },
};
use serial_test::serial;

use super::oauth::keeps_cookies;
use crate::support::{
    code, location, queue, sign_in, signed_in, start, token, use_code, with_passkey,
};

const USE: &str = "/sign_in_codes/use";

/// What every code that m8r doesn't take is told.
const REFUSED: &str = "That sign-in code is wrong, or it was used, or its time is over. Make a \
                       new one, and try again.";

const TOO_MANY: &str = "Too many wrong sign-in codes came in the last minutes, so m8r checks \
                        none for now. Your code isn't spent. Wait a few minutes and try \
                        again, with a new code if this one's time is over.";

const FROM_ELSEWHERE: &str = "Sign in from m8r's own page.";

/// Send a code from the address `from`, as the proxy in front of m8r names it.
async fn use_code_from(request: &TestServer, code: &str, from: &str) -> axum_test::TestResponse {
    request
        .post(USE)
        .add_header("sec-fetch-site", "same-origin")
        .add_header("x-forwarded-for", from)
        .form(&[("code", code)])
        .await
}

/// A code that isn't `code`: its first letter is another one.
fn another(code: &str) -> String {
    let first = if code.starts_with('b') { "c" } else { "b" };
    format!("{first}{}", &code[1..])
}

async fn codes(ctx: &AppContext) -> Vec<sign_in_codes::Model> {
    let all = sign_in_codes::Entity::find().order_by_asc(sign_in_codes::Column::Id);
    all.all(&ctx.db).await.unwrap()
}

async fn sessions(ctx: &AppContext) -> Vec<sessions::Model> {
    sessions::Entity::find().all(&ctx.db).await.unwrap()
}

/// The code that the Passkeys page shows, if it shows one.
fn shown(page: &str) -> Option<&str> {
    let code = page.split_once("<strong><code>")?.1;
    Some(code.split_once("</code>")?.0)
}

#[tokio::test]
#[serial]
async fn the_sign_in_page_takes_a_code_that_a_phone_types() {
    request::<App, _, _>(|request, _ctx| async move {
        let res = request.get("/agent_tasks").await;
        assert_eq!(res.status_code(), 401);
        // Nothing keeps the page, and no other site shows it in a frame.
        assert_eq!(res.header("cache-control"), "no-store");
        assert_eq!(
            res.header("content-security-policy"),
            "frame-ancestors 'none'"
        );
        let page = res.text();
        assert!(page.contains("<p>Sign in to continue.</p>"), "{page}");
        assert!(page.contains("Sign in with a passkey"), "{page}");

        // The form sends the code in its body, to one address.
        let form = page.split_once(r#"<form id="sign-in-code""#).unwrap().1;
        let form = form.split_once("</form>").unwrap().0;
        assert!(
            form.contains(r#"action="/sign_in_codes/use" method="post""#),
            "{form}"
        );
        // A phone offers a code from a message, and leaves the letters as they're typed.
        for attribute in [
            r#"name="code""#,
            r#"type="text""#,
            r#"autocomplete="one-time-code""#,
            r#"autocapitalize="none""#,
            r#"autocorrect="off""#,
            r#"spellcheck="false""#,
        ] {
            assert!(form.contains(attribute), "{attribute}: {form}");
        }
        assert!(form.contains("Sign in with a code"), "{form}");
        // It says where a code comes from.
        assert!(page.contains("<pre>m8r code</pre>"), "{page}");
        assert!(page.contains("add a passkey on this device"), "{page}");
        // The script reads a code from after the `#` of the address, which no server gets.
        // It takes the code out of the address, types it in, and sends nothing by itself.
        for step in [
            "const code = new URLSearchParams(location.hash.slice(1)).get('code');",
            "history.replaceState(null, '', location.pathname + location.search);",
            "codeForm.elements.namedItem('code').value = code;",
        ] {
            assert!(page.contains(step), "{step}: {page}");
        }
        assert!(!page.contains(".submit()"), "{page}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_right_code_starts_a_session_to_add_a_passkey_in() {
    request_with_config::<App, _, _>(keeps_cookies(), |request, ctx| async move {
        let code = code(&ctx).await;
        let now = Utc::now();

        // However a phone's keyboard makes it.
        let as_typed = format!(" {}  ", code.to_uppercase().replace('-', " "));
        let res = use_code(&request, &as_typed).await;
        assert_eq!(res.status_code(), 303, "{}", res.text());
        // It lands where a passkey is added.
        assert_eq!(location(&res), "/passkeys");
        assert_eq!(res.header("cache-control"), "no-store");
        let said = res.header("set-cookie").to_str().unwrap().to_string();
        assert!(said.contains("HttpOnly") && said.contains("SameSite=Lax"));
        let cookie = res.cookie("loco_session");
        // The cookie lives as long as the session's row can: 8 hours.
        let lasts = cookie.max_age().unwrap().whole_seconds();
        assert!(lasts <= 28800 && lasts > 28790, "{lasts}");
        assert!(!cookie.value().contains(&typed(&code)));

        // The session is a row, which says that no passkey started it, and when it ends.
        let row = sessions(&ctx).await.remove(0);
        assert_eq!(row.passkey_id, None);
        let ends = row.expires_at.to_utc() - now;
        assert!(ends <= Duration::hours(8) + Duration::seconds(10));
        assert!(ends > Duration::hours(8) - Duration::seconds(10));
        // The code is spent.
        assert!(codes(&ctx).await[0].used_at.is_some());

        // The page says what the session is for.
        let res = request.get("/passkeys").await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        let line = page.split_once(r#"<div class="caution">"#).unwrap().1;
        let line = line.split_once("</div>").unwrap().0;
        assert!(line.contains("Add a passkey on this device now."), "{line}");
        assert!(line.contains("sign-in code, which"), "{line}");
        assert!(line.contains("spent, and this session ends at"), "{line}");
        // The rest of m8r is open too.
        assert_eq!(request.get("/").await.status_code(), 200);
        assert_eq!(request.get("/api/agent_task_runs").await.status_code(), 200);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_code_that_is_wrong_spent_or_too_old_gets_one_answer() {
    request_with_config::<App, _, _>(keeps_cookies(), |mut request, ctx| async move {
        let spent = code(&ctx).await;
        let old = code(&ctx).await;
        let good = code(&ctx).await;
        assert_eq!(use_code(&request, &spent).await.status_code(), 303);
        request.clear_cookies();
        let mut row = codes(&ctx).await.remove(1).into_active_model();
        row.expires_at = Set((Utc::now() - Duration::seconds(1)).into());
        row.update(&ctx.db).await.unwrap();

        // Each from another address, so none stands in another's way.
        let mut answers = Vec::new();
        let wrong = another(&good);
        let tries = [&*wrong, &*spent, &*old, "", "nope", "kfmt-wrpx-kfmt-wrpx"];
        for (n, code) in tries.into_iter().enumerate() {
            let res = use_code_from(&request, code, &format!("203.0.113.{n}")).await;
            assert_eq!(res.status_code(), 401, "{code}");
            assert!(res.maybe_header("set-cookie").is_none(), "{code}");
            assert_eq!(res.header("cache-control"), "no-store", "{code}");
            answers.push(res.text());
        }
        // The answer is the sign-in page again, with one reason for all of them: it doesn't
        // say what's wrong with a code.
        assert!(
            answers[0].contains(&format!("<p>{REFUSED}</p>")),
            "{}",
            answers[0]
        );
        assert!(answers[0].contains(r#"<form id="sign-in-code""#));
        assert!(answers.iter().all(|answer| *answer == answers[0]));
        // No answer has a code in it.
        for code in [&wrong, &spent, &old, &good] {
            assert!(!answers[0].contains(&**code) && !answers[0].contains(&typed(code)));
        }
        assert_eq!(request.get("/").await.status_code(), 401);

        // None of that ended the right code.
        assert_eq!(use_code(&request, &good).await.status_code(), 303);
        assert_eq!(request.get("/").await.status_code(), 200);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn one_address_gets_five_wrong_codes_and_fifty_are_all_that_m8r_checks() {
    request::<App, _, _>(|request, ctx| async move {
        let good = code(&ctx).await;
        let wrong = another(&good);
        let home = "203.0.113.7";

        for n in 0..5 {
            let res = use_code_from(&request, &wrong, home).await;
            assert_eq!(res.status_code(), 401, "{n}");
        }
        // From that address, m8r checks no more for now: not a wrong one, and not the right
        // one, which stays good.
        for code in [&wrong, &good] {
            let res = use_code_from(&request, code, home).await;
            assert_eq!(res.status_code(), 429);
            assert!(res.text().contains(&format!("<p>{TOO_MANY}</p>")));
            assert!(res.text().contains(r#"<form id="sign-in-code""#));
            assert!(res.maybe_header("set-cookie").is_none());
        }
        assert!(codes(&ctx).await[0].used_at.is_none());
        // Another address of the same IPv6 network counts with the first: a /64.
        // Another network doesn't, and neither does another IPv4 address.
        for n in 0..5 {
            let from = format!("2001:db8:0:1:{n}::{n}");
            let res = use_code_from(&request, &wrong, &from).await;
            assert_eq!(res.status_code(), 401, "{from}");
        }
        let res = use_code_from(&request, &wrong, "2001:db8:0:1:ffff::1").await;
        assert_eq!(res.status_code(), 429);

        // The owner, from elsewhere, signs in with the right one. A right try doesn't count.
        let res = use_code_from(&request, &good, "198.51.100.200").await;
        assert_eq!(res.status_code(), 303);
        let good = code(&ctx).await;

        // A stranger with many addresses gets 50 wrong tries in all: 10 are used up, so 40
        // more get a check.
        for n in 10..TRIES {
            let from = format!("198.51.100.{n}");
            let res = use_code_from(&request, &wrong, &from).await;
            assert_eq!(res.status_code(), 401, "{n}");
        }
        // Then none does, from any address, or from none. The right code isn't spent.
        for from in ["198.51.100.201", "192.0.2.1"] {
            for code in [&wrong, &good] {
                let res = use_code_from(&request, code, from).await;
                assert_eq!(res.status_code(), 429, "{from}");
                assert!(res.text().contains(TOO_MANY));
            }
        }
        assert_eq!(use_code(&request, &good).await.status_code(), 429);
        assert!(codes(&ctx).await[1].used_at.is_none());
        assert_eq!(sessions(&ctx).await.len(), 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_address_that_the_proxy_wrote_counts_and_not_one_that_the_caller_names() {
    request::<App, _, _>(|request, ctx| async move {
        let good = code(&ctx).await;
        let wrong = another(&good);
        // The proxy writes the address that it saw after what the caller sent in the header
        // (nginx's `$proxy_add_x_forwarded_for`). So a stranger who names a new address each
        // time is still counted at their own, which is the last one.
        let stranger = "203.0.113.7";
        for n in 0..5 {
            let from = format!("198.51.100.{n}, {stranger}");
            let res = use_code_from(&request, &wrong, &from).await;
            assert_eq!(res.status_code(), 401, "{from}");
        }
        for from in [format!("198.51.100.9, {stranger}"), stranger.to_string()] {
            let res = use_code_from(&request, &wrong, &from).await;
            assert_eq!(res.status_code(), 429, "{from}");
        }
        // Nor does a stranger use up the tries of an address by naming it: the owner's own
        // address still gets a check, of a wrong code and of the right one.
        let owner = "192.0.2.44";
        for n in 0..5 {
            let from = format!("{owner}, 198.51.100.{}", 50 + n);
            let res = use_code_from(&request, &wrong, &from).await;
            assert_eq!(res.status_code(), 401, "{from}");
        }
        assert_eq!(
            use_code_from(&request, &wrong, owner).await.status_code(),
            401
        );
        let res = use_code_from(&request, &good, &format!("{stranger}, {owner}")).await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(sessions(&ctx).await.len(), 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_code_comes_from_m8rs_own_page_in_the_body_of_a_post() {
    request_with_config::<App, _, _>(keeps_cookies(), |request, ctx| async move {
        let good = code(&ctx).await;
        let form = [("code", good.as_str())];

        // Another site's page can't send one, and neither can what says nothing of its page.
        // More of these than one address has tries: they get no check, so they use up none.
        for site in [
            "cross-site",
            "same-site",
            "none",
            "cross-site",
            "cross-site",
        ] {
            let res = request
                .post(USE)
                .add_header("sec-fetch-site", site)
                .form(&form)
                .await;
            assert_eq!(res.status_code(), 403, "{site}");
            assert!(res.text().contains(&format!("<p>{FROM_ELSEWHERE}</p>")));
            assert!(res.maybe_header("set-cookie").is_none(), "{site}");
        }
        // A browser that says only where its page is: that must be m8r's own origin whole,
        // and the `Host` that the request names is no measure.
        for origin in [
            "https://evil.example",
            "http://localhost:5150.evil.example",
            "https://localhost:5150",
            "http://localhost:5151",
            "http://m8r.localhost:5150",
            "https://m8r.schmit.net",
            "null",
        ] {
            let res = request
                .post(USE)
                .add_header("host", "m8r.schmit.net")
                .add_header("origin", origin)
                .form(&form)
                .await;
            assert_eq!(res.status_code(), 403, "{origin}");
        }
        assert_eq!(request.post(USE).form(&form).await.status_code(), 403);

        // No address takes a code: a link that someone only fetches spends nothing, and a
        // log of addresses has no code.
        for path in [
            format!("{USE}?code={good}"),
            format!("/?code={good}"),
            format!("/passkeys?code={good}"),
            format!("/?token={good}"),
        ] {
            let res = request
                .get(&path)
                .add_header("sec-fetch-site", "same-origin")
                .await;
            assert_eq!(res.status_code(), 401, "{path}");
            assert!(res.maybe_header("set-cookie").is_none(), "{path}");
            assert!(!res.text().contains(&good), "{path}");
        }
        // A code in the address of the POST is none either: the form's body is all that
        // m8r reads.
        let res = request
            .post(&format!("{USE}?code={good}"))
            .add_header("sec-fetch-site", "same-origin")
            .form(&[("code", "")])
            .await;
        assert_eq!(res.status_code(), 401);
        // A token says nothing about who gets in, whatever it covers.
        let all = token(&ctx, "all", "all").await;
        let res = request
            .post(USE)
            .authorization_bearer(&all)
            .form(&form)
            .await;
        assert_eq!(res.status_code(), 403);

        assert!(codes(&ctx).await[0].used_at.is_none());
        assert!(sessions(&ctx).await.is_empty());
        // From m8r's own page, as a browser says it one way or the other.
        let res = request
            .post(USE)
            .add_header("origin", "http://localhost:5150")
            .form(&form)
            .await;
        assert_eq!(res.status_code(), 303);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_signed_in_browser_makes_a_code_for_another_device() {
    signed_in(|request, ctx| async move {
        // A sign-in code started this session, and gives it 8 hours to add a passkey. It
        // makes no code until it has one: else a code would give more than its 8 hours.
        let no_code = "This session makes no sign-in code until it has a passkey.";
        let page = request.get("/passkeys").await.text();
        assert!(page.contains(no_code), "{page}");
        assert!(!page.contains(r#"action="/sign_in_codes""#), "{page}");
        let res = request.post("/sign_in_codes").await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        let why = "Add a passkey first. A session that a sign-in code started makes no \
                   sign-in code until it has a passkey.";
        assert!(page.contains(&format!(r#"<div class="problem">{why}</div>"#)));
        assert!(shown(&page).is_none(), "{page}");
        assert_eq!(codes(&ctx).await.len(), 1);
        with_passkey(&ctx).await;

        // The page says how, before there's a code.
        let page = request.get("/passkeys").await.text();
        assert!(!page.contains(no_code), "{page}");
        assert!(page.contains("<h2>Another device</h2>"), "{page}");
        let how = "A code works one time, for 10 minutes, and ends with the session that made it.";
        assert!(page.contains(how), "{page}");
        assert!(page.contains(r#"<form method="post" action="/sign_in_codes">"#));
        assert!(shown(&page).is_none(), "{page}");

        let res = request.post("/sign_in_codes").await;
        assert_eq!(res.status_code(), 200);
        // Nothing keeps the page that shows a code, and no other site shows it in a frame.
        assert_eq!(res.header("cache-control"), "no-store");
        assert_eq!(
            res.header("content-security-policy"),
            "frame-ancestors 'none'"
        );
        let page = res.text();
        let made = shown(&page).unwrap().to_string();
        assert_eq!(made.len(), 9, "the code's length");
        assert!(page.contains("On the other device, open <code>http://localhost:5150</code>"));
        // It shows this one time: the page has it no more, and no address has it.
        let again = request.get("/passkeys").await.text();
        assert!(shown(&again).is_none() && !again.contains(&made));
        // The page that shows a code is the answer to a form, and nothing is at its address
        // for a look. So the script sends a browser that adds a passkey there to the
        // Passkeys page. It also takes a code out of that page's address: the address that
        // `task code` prints leads there, in a browser that's signed in too.
        assert_eq!(request.get("/sign_in_codes").await.status_code(), 405);
        assert!(page.contains(r#"<script src="/static/passkeys.js"></script>"#));
        let script = request.get("/static/passkeys.js").await.text();
        for step in [
            "if (name) return location.replace('/passkeys');",
            "const code = new URLSearchParams(location.hash.slice(1)).get('code');\n    \
             if (!code) return;\n    \
             history.replaceState(null, '', location.pathname + location.search);\n    \
             if (!codeForm) return;",
            // A tab that's on the page already loads nothing for such an address.
            "typeCode();",
            "addEventListener('hashchange', typeCode);",
        ] {
            assert!(script.contains(step), "{step}: {script}");
        }
        // m8r keeps its seal and not the code.
        let rows = codes(&ctx).await;
        assert_eq!(rows.len(), 2);
        assert!(!format!("{rows:?}").contains(&typed(&made)));

        // The other device signs in with it, and has a session of its own. This one stays.
        let res = request
            .post(USE)
            .clear_cookies()
            .do_not_save_cookies()
            .form(&[("code", &made)])
            .await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(sessions(&ctx).await.len(), 2);
        assert_eq!(request.get("/passkeys").await.status_code(), 200);

        // A new code doesn't end one that was made before, until ten work. Then the page
        // makes one more all the same, and the oldest ends for it.
        let mut made = Vec::new();
        for _ in 0..=LIVE {
            let res = request.post("/sign_in_codes").await;
            assert_eq!(res.status_code(), 200);
            made.push(shown(&res.text()).unwrap().to_string());
        }
        assert_eq!(
            codes(&ctx)
                .await
                .iter()
                .filter(|code| code.used_at.is_none())
                .count(),
            10
        );
        let sent = |code: &str| {
            request
                .post(USE)
                .clear_cookies()
                .do_not_save_cookies()
                .form(&[("code", code)])
        };
        assert_eq!(sent(&made[0]).await.status_code(), 401);
        for code in [&made[1], &made[10]] {
            assert_eq!(sent(code).await.status_code(), 303);
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_a_session_from_m8rs_own_page_makes_a_code() {
    request_with_config::<App, _, _>(keeps_cookies(), |request, ctx| async move {
        let own = |request: &TestServer| {
            request
                .post("/sign_in_codes")
                .add_header("sec-fetch-site", "same-origin")
        };
        // Nobody.
        let res = own(&request).await;
        assert_eq!(res.status_code(), 401);
        assert!(res.text().contains("Sign in to continue."));

        // A token doesn't, whatever it covers: not one of `tokens`, and not a run's own. Else
        // whoever holds a token could make a session of it, which covers more and ends later.
        let run = queue(&ctx.db, "review", "/a", "cat").await;
        let run = start(&ctx.db, run, "p").await;
        let of_run = access::run_token(&ctx, run.id, 60).unwrap();
        let all = token(&ctx, "all", "all").await;
        for token in [&all, &of_run] {
            let res = own(&request).authorization_bearer(token).await;
            assert_eq!(res.status_code(), 403);
            assert!(res
                .text()
                .contains("Use a browser session for passkeys, sessions and sign-in codes."));
            // A list of the codes isn't there for anyone.
            let res = request
                .get("/sign_in_codes")
                .authorization_bearer(token)
                .await;
            assert_eq!(res.status_code(), 403);
        }
        assert!(codes(&ctx).await.is_empty());

        // On a session, another site's page doesn't either: the browser would show that page
        // nothing, but ten codes that work would be there for a stranger to guess at.
        sign_in(&request, &ctx).await;
        for site in ["cross-site", "same-site", "none"] {
            let res = request
                .post("/sign_in_codes")
                .add_header("sec-fetch-site", site)
                .await;
            assert_eq!(res.status_code(), 403, "{site}");
        }
        assert_eq!(request.post("/sign_in_codes").await.status_code(), 403);
        assert_eq!(codes(&ctx).await.len(), 1);
        // The session lists no codes either: there's no such page.
        let res = request.get("/sign_in_codes").await;
        assert_eq!(res.status_code(), 405);

        // From m8r's own page, a session that has a passkey makes one.
        assert_eq!(own(&request).await.status_code(), 200);
        assert_eq!(codes(&ctx).await.len(), 1);
        with_passkey(&ctx).await;
        assert_eq!(own(&request).await.status_code(), 200);
        assert_eq!(codes(&ctx).await.len(), 2);
    })
    .await;
}
