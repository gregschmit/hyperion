use axum::{
    http::{header, HeaderMap},
    response::IntoResponse,
};
use chrono::{DateTime, Duration, Utc};
use loco_rs::{
    auth::cookies::{self, CookieOptions, SignedCookies},
    prelude::*,
    testing::request::{request, request_with_config},
    TestServer,
};
use m8r::{
    app::App,
    initializers::access,
    models::{
        sessions::{self, IDLE},
        settings as record, sign_in_codes,
    },
    terminals::Terminals,
};
use serde_json::Value;
use serial_test::serial;

use super::oauth::{authorize, keeps_cookies, site, REDIRECT_URI};
use crate::{
    support::{
        code, location, queue, sign_in, signed_in, start, token, use_code, with_passkey, Sandbox,
    },
    terminals::{shell, Logged},
};

const USE_A_SESSION: &str = "Use a browser session for passkeys, sessions and sign-in codes.";

async fn rows(ctx: &AppContext) -> Vec<sessions::Model> {
    let all = sessions::Entity::find().order_by_asc(sessions::Column::Id);
    all.all(&ctx.db).await.unwrap()
}

/// Move a session's times, as if it had started and been used then.
async fn at(
    ctx: &AppContext,
    session: &sessions::Model,
    last_used_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
) -> sessions::Model {
    let mut row = session.clone().into_active_model();
    row.last_used_at = Set(last_used_at.into());
    row.expires_at = Set(expires_at.into());
    row.update(&ctx.db).await.unwrap()
}

/// Sign in as another browser does, and give its cookie as a `Cookie` header carries it.
/// The test's server keeps the cookie that it had.
async fn another_browser(request: &TestServer, ctx: &AppContext) -> String {
    let res = request
        .post("/sign_in_codes/use")
        .clear_cookies()
        .do_not_save_cookies()
        .add_header("sec-fetch-site", "same-origin")
        .form(&[("code", code(ctx).await)])
        .await;
    assert_eq!(res.status_code(), 303);
    cookie_of(&res)
}

/// Make a sign-in code on the Passkeys page of the browser that has `cookie`, and give it
/// as the page shows it.
async fn code_of(request: &TestServer, cookie: &str) -> String {
    let res = request
        .post("/sign_in_codes")
        .clear_cookies()
        .do_not_save_cookies()
        .add_header("cookie", cookie)
        .await;
    assert_eq!(res.status_code(), 200);
    let page = res.text();
    let code = page.split_once("<strong><code>").unwrap().1;
    code.split_once("</code>").unwrap().0.to_string()
}

/// The cookie that an answer gives, as a `Cookie` header carries it.
fn cookie_of(res: &axum_test::TestResponse) -> String {
    let cookie = res.header("set-cookie").to_str().unwrap().to_string();
    cookie.split(';').next().unwrap().to_string()
}

/// Whether an answer takes the session's cookie away.
fn takes_the_cookie(res: &axum_test::TestResponse) -> bool {
    let set = res.headers().get_all("set-cookie");
    let mut cookies = set.iter().filter_map(|cookie| cookie.to_str().ok());
    cookies.any(|cookie| cookie.starts_with("loco_session=;") && cookie.contains("Max-Age=0"))
}

/// A page's words, with one space between them.
fn words(page: &str) -> String {
    page.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The status of a look at `path` from the browser that has `cookie`.
async fn status_with(request: &TestServer, cookie: &str, path: &str) -> u16 {
    let res = request
        .get(path)
        .clear_cookies()
        .do_not_save_cookies()
        .add_header("cookie", cookie)
        .await;
    res.status_code().as_u16()
}

/// The jar of a browser that sends `cookie`, as m8r reads it.
fn jar(ctx: &AppContext, cookie: Option<&str>) -> SignedCookies {
    let mut headers = HeaderMap::new();
    if let Some(cookie) = cookie {
        headers.insert(header::COOKIE, cookie.parse().unwrap());
    }
    let options = CookieOptions::from_config(&ctx.config);
    SignedCookies::from_headers(&headers, cookies::key(ctx).unwrap(), options)
}

/// The session id that a cookie carries.
fn id_of(ctx: &AppContext, cookie: &str) -> String {
    let session = Session::from_jar(jar(ctx, Some(cookie)), Session::cookie_name(ctx));
    session.get::<String>("id").unwrap()
}

/// A session cookie that m8r's own key signed, and that holds `data`.
fn signed(ctx: &AppContext, data: &[(&str, Value)]) -> String {
    let mut session = Session::from_jar(jar(ctx, None), Session::cookie_name(ctx));
    for (key, value) in data {
        session = session.insert(*key, value).unwrap();
    }
    let answer = (session, ()).into_response();
    let cookie = answer.headers()[header::SET_COOKIE].to_str().unwrap();
    cookie.split(';').next().unwrap().to_string()
}

#[tokio::test]
#[serial]
async fn a_cookie_whose_row_is_gone_opens_nothing() {
    signed_in(|request, ctx| async move {
        let sandbox = Sandbox::new("sessions-row-gone");
        let terminals = Terminals::of(&ctx).unwrap();
        let terminal = terminals.open(&shell(&sandbox), "kept", "cat").unwrap();
        let page = terminal.path();
        let socket = format!("/api{page}/socket");
        let site = site(&ctx).await;
        let client_id = site.serves_client("/client.json", "Example", &[REDIRECT_URI]);
        let consent = authorize(&client_id, &[]);
        crate::support::repo(&ctx.db, "~/git/o/r", "https://github.com/o/r").await;
        // What a browser sends to ask for a WebSocket.
        let handshake = || {
            request
                .get(&socket)
                .add_header("connection", "Upgrade")
                .add_header("upgrade", "websocket")
                .add_header("sec-websocket-version", "13")
                .add_header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        };
        // A page, a page that says who gets in, the API, a static file, the page of a
        // terminal, and the consent page of an OAuth client.
        let looks = [
            "/",
            "/agent_tasks",
            "/passkeys",
            "/settings",
            "/connections",
            "/api/agent_task_runs",
            "/api/settings",
            "/static/m8r.css",
            &*page,
            &*consent,
        ];
        let item = [("url", "https://github.com/o/r/issues/1")];

        // The session opens all of it.
        for path in looks {
            assert_eq!(request.get(path).await.status_code(), 200, "{path}");
        }
        assert_eq!(handshake().await.status_code(), 101);
        assert_eq!(
            request.post("/git_items").form(&item).await.status_code(),
            303
        );

        // Its row goes, and nothing tells the pages: the browser has the cookie that it had,
        // whose signature is as good as it was.
        assert_eq!(sessions::Model::end_all(&ctx.db).await.unwrap(), 1);

        for path in looks {
            let res = request.get(path).await;
            assert_eq!(res.status_code(), 401, "{path}");
            // A page says how to sign in, and the API says the same in JSON.
            if path.starts_with("/api/") {
                let said = res.json::<Value>();
                assert_eq!(
                    said["description"],
                    "You need a session, or a token: \"Authorization: Bearer <token>\"."
                );
            } else {
                assert!(res.text().contains("Sign in to continue."), "{path}");
            }
        }
        assert_eq!(handshake().await.status_code(), 401);
        // It changes nothing either, and it can't put itself back.
        let approval = [("decision", "approve"), ("scope", "repos")];
        let changes: [(&str, &[(&str, &str)]); 8] = [
            ("/git_items", &item),
            ("/api/git_items", &item),
            ("/passkeys/register/start", &[]),
            ("/sign_in_codes", &[]),
            ("/sessions/end", &[]),
            ("/sessions/1/end", &[]),
            ("/passkeys/sign-out", &[]),
            (&consent, &approval),
        ];
        for (path, form) in changes {
            let res = request.post(path).form(form).await;
            assert_eq!(res.status_code(), 401, "{path}");
        }
        assert!(rows(&ctx).await.is_empty());
        assert_eq!(site.connections(), 1);
        // What's for anyone stays for anyone.
        let res = request.get("/static/brand/m8r-logo-light.svg").await;
        assert_eq!(res.status_code(), 200);

        assert!(terminals.close(&terminal.id).await);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_cookie_proves_nothing_by_itself() {
    request::<App, _, _>(|request, ctx| async move {
        let (id, row) = sessions::Model::start(&ctx.db, None).await.unwrap();
        let paths = ["/", "/api/agent_task_runs", "/static/m8r.css", "/passkeys"];
        let opens = |cookie: String| {
            let request = &request;
            async move {
                let mut statuses = Vec::new();
                for path in paths {
                    statuses.push(status_with(request, &cookie, path).await);
                }
                statuses
            }
        };
        let (open, shut) = ([200; 4], [401; 4]);

        // A cookie that m8r signed opens m8r while it carries the id of a live row.
        let good = signed(&ctx, &[("id", id.clone().into())]);
        assert_eq!(opens(good.clone()).await, open);

        // m8r signed these too, and none of them finds a row: what a session's cookie held
        // before a session was a row, another id, the row's digest, its number, and
        // nothing.
        let others = [
            vec![
                ("user", Value::from("owner")),
                ("ends", (Utc::now().timestamp() + 3600).into()),
            ],
            vec![("id", "another".into())],
            vec![("id", row.digest.clone().into())],
            vec![("id", row.id.into())],
            vec![("id", Value::Null)],
            vec![("user", "owner".into()), ("id", vec![id.clone()].into())],
        ];
        for (n, data) in others.iter().enumerate() {
            let cookie = signed(&ctx, data);
            assert_eq!(opens(cookie).await, shut, "cookie {n}");
        }
        // Someone else's signature on the right id is none.
        let forged = format!("{good}x");
        assert_eq!(opens(forged).await, shut);
        let name = good.split_once('=').unwrap().0;
        assert_eq!(opens(format!("{name}={id}")).await, shut);

        // The good one still opens, until its row goes.
        assert_eq!(opens(good.clone()).await, open);
        sessions::Model::end(&ctx.db, row.id).await.unwrap();
        assert_eq!(opens(good).await, shut);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_session_ends_seven_days_after_its_last_use_and_at_its_end_at_the_latest() {
    signed_in(|request, ctx| async move {
        let session = rows(&ctx).await.remove(0);
        let ends = session.expires_at.to_utc();
        let now = Utc::now();
        let second = Duration::seconds(1);
        let status = |path: &'static str| {
            let request = &request;
            async move { request.get(path).await.status_code().as_u16() }
        };

        // Not used for a week: it opens nothing, and a request that it doesn't open is no
        // use of it.
        let idle = at(&ctx, &session, now - IDLE - second, ends).await;
        for path in ["/", "/api/agent_task_runs", "/static/m8r.css", "/passkeys"] {
            assert_eq!(status(path).await, 401, "{path}");
        }
        assert_eq!(rows(&ctx).await[0].last_used_at, idle.last_used_at);

        // Used a week ago, less a minute: it opens, and that's a use, so it has a week again.
        at(&ctx, &session, now - IDLE + Duration::minutes(1), ends).await;
        assert_eq!(status("/").await, 200);
        let used = rows(&ctx).await.remove(0);
        let since = used.last_used_at.to_utc() - now;
        assert!(since >= Duration::zero() && since < Duration::seconds(30));
        // The use moved nothing else: the end that the row has is the end.
        assert_eq!(used.expires_at.to_utc(), ends);

        // Past that end, it opens nothing, though it was used a moment ago.
        at(&ctx, &session, Utc::now(), Utc::now() - second).await;
        for path in ["/", "/api/agent_task_runs", "/static/m8r.css", "/passkeys"] {
            assert_eq!(status(path).await, 401, "{path}");
        }
        // Nothing but the row decides: with its times back, the same cookie opens again.
        at(&ctx, &session, Utc::now(), ends).await;
        assert_eq!(status("/").await, 200);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_request_that_the_person_makes_is_a_use_of_its_session() {
    request_with_config::<App, _, _>(keeps_cookies(), |request, ctx| async move {
        sign_in(&request, &ctx).await;
        let session = rows(&ctx).await.remove(0);
        let ends = session.expires_at.to_utc();
        let last_used_at = |ctx: AppContext| async move {
            let row = rows(&ctx).await.remove(0);
            assert_eq!(row.expires_at.to_utc(), ends);
            row.last_used_at.to_utc()
        };

        // A use is written down once a minute at most: a request right after the sign-in
        // writes nothing.
        assert_eq!(request.get("/").await.status_code(), 200);
        assert_eq!(rows(&ctx).await[0], session);

        // A page, the API, a static file and a change each count.
        crate::support::repo(&ctx.db, "~/git/o/r", "https://github.com/o/r").await;
        for path in [
            "/agent_tasks",
            "/api/agent_task_runs",
            "/static/m8r.css",
            "/git_items",
        ] {
            let before = Utc::now() - Duration::minutes(2);
            at(&ctx, &session, before, ends).await;
            let res = if path == "/git_items" {
                let item = [("url", "https://github.com/o/r/issues/1")];
                let own = request
                    .post(path)
                    .add_header("sec-fetch-site", "same-origin");
                own.form(&item).await
            } else {
                request.get(path).await
            };
            assert!(res.status_code().as_u16() < 400, "{path}");
            let since = Utc::now() - last_used_at(ctx.clone()).await;
            assert!(since < Duration::seconds(30), "{path}");
        }

        // So does what a browser says that the person did: a request from one of m8r's own
        // pages, an address that the person typed, and a page that a link on another site
        // opens in a tab.
        for (site, dest) in [
            ("same-origin", "empty"),
            ("none", "document"),
            ("cross-site", "document"),
            ("same-site", "document"),
        ] {
            at(&ctx, &session, Utc::now() - Duration::minutes(2), ends).await;
            let look = request
                .get("/agent_tasks")
                .add_header("sec-fetch-site", site);
            let res = look.add_header("sec-fetch-dest", dest).await;
            assert_eq!(res.status_code(), 200, "{site} {dest}");
            let since = Utc::now() - last_used_at(ctx.clone()).await;
            assert!(since < Duration::seconds(30), "{site} {dest}");
        }

        // What another site's page loads behind the person's back gets its answer, as any
        // look on a session does. It's no use: such a page keeps no session from its idle
        // end. The other hosts of m8r's own site are other sites here.
        let before = Utc::now() - Duration::minutes(2);
        let idle = at(&ctx, &session, before, ends).await;
        for (site, dest) in [
            ("same-site", "image"),
            ("same-site", "empty"),
            ("same-site", "iframe"),
            ("cross-site", "script"),
            ("cross-site", ""),
        ] {
            for path in ["/agent_tasks", "/api/agent_task_runs", "/static/m8r.css"] {
                let look = request.get(path).add_header("sec-fetch-site", site);
                let res = look.add_header("sec-fetch-dest", dest).await;
                assert_eq!(res.status_code(), 200, "{site} {dest} {path}");
            }
        }
        assert_eq!(rows(&ctx).await[0].last_used_at, idle.last_used_at);

        // What the guard turns away is no use either, and neither is a request with a
        // token, which is no request of the session's.
        let res = request
            .post("/git_items")
            .add_header("sec-fetch-site", "cross-site")
            .await;
        assert_eq!(res.status_code(), 403);
        let all = token(&ctx, "all", "all").await;
        let res = request.get("/agent_tasks").authorization_bearer(&all).await;
        assert_eq!(res.status_code(), 200);
        assert_eq!(rows(&ctx).await[0].last_used_at, idle.last_used_at);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_passkeys_page_lists_the_sessions_and_ends_one() {
    signed_in(|request, ctx| async move {
        let elsewhere = another_browser(&request, &ctx).await;
        let (own, other) = {
            let mut rows = rows(&ctx).await;
            (rows.remove(0), rows.remove(0))
        };
        assert_eq!(status_with(&request, &elsewhere, "/").await, 200);

        let page = request.get("/passkeys").await.text();
        assert!(page.contains("<h2>Sessions</h2>"), "{page}");
        assert!(
            words(&page).contains(
                "A session ends 7 days after its last use, and when it expires at the \
                 latest: 30 days after a passkey started it, or 8 hours after a sign-in \
                 code did."
            ),
            "{page}"
        );
        // Each column has its column's name.
        let head = "<tr><th>Passkey</th><th>Created at</th><th>Last used at</th>\
                    <th>Expires at</th><th></th></tr>";
        assert!(page.contains(head), "{page}");
        let list = page.split_once(head).unwrap().1;
        let list = list.split_once("</table>").unwrap().0;
        // The newest first. Each says how it started and its three times, and has its End.
        let listed: Vec<&str> = list.split("<tr>").skip(1).collect();
        assert_eq!(listed.len(), 2, "{list}");
        for (line, session, current) in [(listed[0], &other, false), (listed[1], &own, true)] {
            assert!(line.contains("none yet: a sign-in code"), "{line}");
            assert_eq!(line.contains("this browser"), current, "{line}");
            for (label, time) in [
                ("Created at", &session.created_at),
                ("Last used at", &session.last_used_at),
                ("Expires at", &session.expires_at),
            ] {
                let cell = format!(
                    r#"<td class="nowrap" data-label="{label}">{}</td>"#,
                    m8r::views::time(time)
                );
                assert!(line.contains(&cell), "{cell}: {line}");
            }
            let end = format!(
                r#"<form method="post" action="/sessions/{}/end">"#,
                session.id
            );
            assert!(line.contains(&end), "{line}");
        }
        // Nothing of a session's id or its digest is on the page.
        for kept in [&own.digest, &other.digest, &id_of(&ctx, &elsewhere)] {
            assert!(!page.contains(&**kept));
        }
        assert!(page.contains(r#"formaction="/sessions/end""#), "{page}");

        // This browser ends the other one's session. That one opens nothing from then on.
        let res = request.post(&format!("/sessions/{}/end", other.id)).await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(location(&res), "/passkeys");
        assert_eq!(res.header("cache-control"), "no-store");
        assert_eq!(status_with(&request, &elsewhere, "/").await, 401);
        assert_eq!(
            status_with(&request, &elsewhere, "/api/agent_task_runs").await,
            401
        );
        let page = request.get("/passkeys").await.text();
        assert!(!page.contains(&format!("/sessions/{}/end", other.id)));
        // A session that isn't there, or isn't a number, is none to end.
        let res = request.post(&format!("/sessions/{}/end", other.id)).await;
        assert_eq!(res.status_code(), 404);
        assert_eq!(request.post("/sessions/nope/end").await.status_code(), 400);
        let left: Vec<i64> = rows(&ctx).await.iter().map(|row| row.id).collect();
        assert_eq!(left, [own.id]);

        // A browser that ends its own session signs out: its cookie goes, and opens nothing.
        let kept = request.get("/passkeys").await;
        assert_eq!(kept.status_code(), 200);
        let res = request.post(&format!("/sessions/{}/end", own.id)).await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(location(&res), "/");
        assert!(takes_the_cookie(&res));
        assert_eq!(request.get("/").await.status_code(), 401);
        assert!(rows(&ctx).await.is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_sign_out_ends_the_session_for_every_copy_of_its_cookie() {
    request_with_config::<App, _, _>(keeps_cookies(), |mut request, ctx| async move {
        request.add_header("sec-fetch-site", "same-origin");
        // The cookie is in the browser, and a copy of it is in someone's hands.
        let res = use_code(&request, &code(&ctx).await).await;
        assert_eq!(res.status_code(), 303);
        let copy = cookie_of(&res);
        let kept = another_browser(&request, &ctx).await;
        assert_eq!(request.get("/").await.status_code(), 200);
        assert_eq!(status_with(&request, &copy, "/").await, 200);

        let out = request.post("/passkeys/sign-out").await;
        assert_eq!(out.status_code(), 303);
        assert_eq!(location(&out), "/");
        assert!(takes_the_cookie(&out));
        assert_eq!(request.get("/").await.status_code(), 401);

        // The browser forgets the cookie. The copy opens nothing either, whoever sends it
        // and whenever: its row is gone.
        for path in ["/", "/api/agent_task_runs", "/static/m8r.css", "/passkeys"] {
            assert_eq!(status_with(&request, &copy, path).await, 401, "{path}");
        }
        // Another browser's session is its own, and stays.
        assert_eq!(status_with(&request, &kept, "/").await, 200);
        assert_eq!(rows(&ctx).await.len(), 1);
        // Whoever has the copy can't sign out with it either: it's nobody's.
        let again = request
            .post("/passkeys/sign-out")
            .add_header("cookie", &*copy)
            .await;
        assert_eq!(again.status_code(), 401);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn what_ends_a_session_ends_the_codes_that_it_made() {
    signed_in(|request, ctx| async move {
        let phone = another_browser(&request, &ctx).await;
        let tablet = another_browser(&request, &ctx).await;
        // No code works now, and the page counts none.
        let counts = "Sign-in codes that work now:";
        assert!(!request.get("/passkeys").await.text().contains(counts));
        // Each session has a passkey, so each one makes codes.
        with_passkey(&ctx).await;
        let all = rows(&ctx).await;
        let [this, phones, tablets] = &all[..] else {
            panic!("{all:?}");
        };
        let own = request.post("/sign_in_codes").await.text();
        let own = own.split_once("<strong><code>").unwrap().1[..9].to_string();
        let of_phone = code_of(&request, &phone).await;
        let of_tablet = code_of(&request, &tablet).await;
        // One more comes from the command line, and is nobody's.
        let nobodys = code(&ctx).await;
        let made = sign_in_codes::Entity::find()
            .filter(sign_in_codes::Column::UsedAt.is_null())
            .order_by_asc(sign_in_codes::Column::Id)
            .all(&ctx.db)
            .await
            .unwrap();
        let whose: Vec<_> = made.iter().map(|code| code.session_id).collect();
        assert_eq!(
            whose,
            [Some(this.id), Some(phones.id), Some(tablets.id), None]
        );
        // The page says how many work, the command line's too, and what ends them.
        let page = words(&request.get("/passkeys").await.text());
        let says = "Sign-in codes that work now: 4. Sign out everywhere ends them all.";
        assert!(page.contains(says), "{page}");
        assert!(page.contains("and ends with the session that made it."));
        // A code signs a browser in, or it doesn't, and then no browser gets a cookie.
        let works = |code: String| {
            let request = &request;
            async move {
                let res = request
                    .post("/sign_in_codes/use")
                    .clear_cookies()
                    .do_not_save_cookies()
                    .form(&[("code", code)])
                    .await;
                assert_eq!(
                    res.status_code() == 303,
                    res.maybe_header("set-cookie").is_some()
                );
                res.status_code() == 303
            }
        };

        // End: the phone's session, from this browser. The code that the phone made is
        // no way in from then on.
        let res = request.post(&format!("/sessions/{}/end", phones.id)).await;
        assert_eq!(location(&res), "/passkeys");
        assert_eq!(status_with(&request, &phone, "/").await, 401);
        assert!(!works(of_phone).await);

        // Sign out: this browser's session, and its code.
        let res = request.post("/passkeys/sign-out").await;
        assert_eq!(res.status_code(), 303);
        assert!(!works(own).await);
        assert_eq!(rows(&ctx).await.len(), 1);

        // The tablet's session is live, and so is its code. Nobody's code works too.
        assert_eq!(status_with(&request, &tablet, "/").await, 200);
        assert!(works(of_tablet).await);
        assert!(works(nobodys).await);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn sign_out_everywhere_ends_every_session_and_every_code() {
    signed_in(|request, ctx| async move {
        let phone = another_browser(&request, &ctx).await;
        let tablet = another_browser(&request, &ctx).await;
        assert_eq!(rows(&ctx).await.len(), 3);
        for cookie in [&phone, &tablet] {
            assert_eq!(status_with(&request, cookie, "/").await, 200);
        }
        // A code is out: a session that someone doubts may have made it.
        let out = code(&ctx).await;
        let page = request.get("/passkeys").await.text();
        let asks = "return confirm('End every session, this one too, and every sign-in code \
                    that works now?')";
        assert!(page.contains(asks), "{page}");

        let res = request.post("/sessions/end").await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(location(&res), "/");
        assert!(takes_the_cookie(&res));

        assert!(rows(&ctx).await.is_empty());
        assert_eq!(request.get("/").await.status_code(), 401);
        for cookie in [&phone, &tablet] {
            assert_eq!(status_with(&request, cookie, "/").await, 401);
            assert_eq!(
                status_with(&request, cookie, "/api/agent_task_runs").await,
                401
            );
        }
        // The code that was out is a way in, so it ended too.
        let codes = sign_in_codes::Entity::find().all(&ctx.db).await.unwrap();
        assert!(codes.is_empty());
        let res = use_code(&request, &out).await;
        assert_eq!(res.status_code(), 401);
        assert!(res.maybe_header("set-cookie").is_none());
        assert!(rows(&ctx).await.is_empty());
        // A code that's made after that works.
        sign_in(&request, &ctx).await;
        assert_eq!(request.get("/").await.status_code(), 200);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_new_sign_in_ends_the_session_that_the_browser_had() {
    request_with_config::<App, _, _>(keeps_cookies(), |request, ctx| async move {
        let res = use_code(&request, &code(&ctx).await).await;
        assert_eq!(res.status_code(), 303);
        let had = cookie_of(&res);
        let first = rows(&ctx).await.remove(0);
        assert_eq!(status_with(&request, &had, "/").await, 200);

        // The browser signs in again. Its session is a new row with a new id, and the row
        // that it had is gone, so a copy of the first cookie opens nothing.
        sign_in(&request, &ctx).await;
        let now = rows(&ctx).await;
        assert_eq!(now.len(), 1);
        assert_ne!(now[0].id, first.id);
        assert_ne!(now[0].digest, first.digest);
        assert_eq!(request.get("/").await.status_code(), 200);
        assert_eq!(status_with(&request, &had, "/").await, 401);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_a_session_from_m8rs_own_page_ends_a_session() {
    request_with_config::<App, _, _>(keeps_cookies(), |request, ctx| async move {
        sign_in(&request, &ctx).await;
        let other = another_browser(&request, &ctx).await;
        let all_rows = rows(&ctx).await;
        let ends = [
            "/sessions/end".to_string(),
            format!("/sessions/{}/end", all_rows[0].id),
            format!("/sessions/{}/end", all_rows[1].id),
            "/passkeys/sign-out".to_string(),
        ];

        // A token ends none, whatever it covers: not one of `tokens`, and not a run's own.
        let run = queue(&ctx.db, "review", "/a", "cat").await;
        let run = start(&ctx.db, run, "p").await;
        let of_run = access::run_token(&ctx, run.id, 60).unwrap();
        let all = token(&ctx, "all", "all").await;
        for token in [&all, &of_run] {
            for path in &ends {
                // With the session's cookie beside it, or with the token alone.
                let res = request.post(path).authorization_bearer(token).await;
                assert_eq!(res.status_code(), 403, "{path}");
                assert!(res.text().contains(USE_A_SESSION), "{path}");
                let res = request
                    .post(path)
                    .clear_cookies()
                    .authorization_bearer(token)
                    .await;
                assert_eq!(res.status_code(), 403, "{path}");
            }
            // It doesn't see them either.
            let res = request.get("/sessions").authorization_bearer(token).await;
            assert_eq!(res.status_code(), 403);
            let res = request
                .get("/api/sessions")
                .authorization_bearer(token)
                .await;
            assert_eq!(res.status_code(), 403);
        }

        // On a session, another site's page ends none: it could sign the owner out.
        for site in ["cross-site", "same-site", "none"] {
            for path in &ends {
                let res = request.post(path).add_header("sec-fetch-site", site).await;
                assert_eq!(res.status_code(), 403, "{site} {path}");
            }
        }
        for path in &ends {
            assert_eq!(request.post(path).await.status_code(), 403, "{path}");
            // A look ends nothing: these take a POST.
            let res = request
                .get(path)
                .add_header("sec-fetch-site", "same-origin")
                .await;
            assert_eq!(res.status_code(), 405, "{path}");
        }
        // Nobody does.
        for path in &ends {
            let res = request
                .post(path)
                .clear_cookies()
                .add_header("sec-fetch-site", "same-origin")
                .await;
            assert_eq!(res.status_code(), 401, "{path}");
        }

        // Every session is as it was.
        let ids = |rows: &[sessions::Model]| rows.iter().map(|row| row.id).collect::<Vec<_>>();
        assert_eq!(ids(&rows(&ctx).await), ids(&all_rows));
        assert_eq!(request.get("/").await.status_code(), 200);
        assert_eq!(status_with(&request, &other, "/").await, 200);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn no_page_answer_or_log_has_a_code_or_a_session_id() {
    /// What stands in for a private key: two lines, for a test to look for.
    const PRIVATE_KEY: &str = "stand-in-for-the-private-key\nits-second-line-b3BlbnNzaC1rZXk\n";
    let logged = Logged::start();
    request_with_config::<App, _, _>(keeps_cookies(), |mut request, ctx| async move {
        let mut settings = record::Model::get(&ctx.db)
            .await
            .unwrap()
            .into_active_model();
        settings.ssh_private_key = Set(PRIVATE_KEY.to_string());
        settings.update(&ctx.db).await.unwrap();
        let secret = ctx.config.get_jwt_config().unwrap().secret.clone();
        let api_token = token(&ctx, "mac", "all").await;

        // A code from the command line signs a browser in. One that the page makes signs
        // in another, and a wrong one is refused.
        let first = code(&ctx).await;
        let mut answers = Vec::new();
        let res = request.get("/").await;
        answers.push(("the sign-in page", res.text()));
        let res = use_code(&request, &first).await;
        assert_eq!(res.status_code(), 303);
        let cookie = cookie_of(&res);
        answers.push(("a sign-in", res.text()));
        request.add_header("sec-fetch-site", "same-origin");
        // The browser adds a passkey, so its session makes a code.
        with_passkey(&ctx).await;
        let res = request.post("/sign_in_codes").await;
        let shows = res.text();
        let second = shows.split_once("<strong><code>").unwrap().1;
        let second = second.split_once("</code>").unwrap().0.to_string();
        let elsewhere = request
            .post("/sign_in_codes/use")
            .clear_cookies()
            .do_not_save_cookies()
            .form(&[("code", &second)])
            .await;
        assert_eq!(elsewhere.status_code(), 303);
        let other = cookie_of(&elsewhere);
        answers.push(("another sign-in", elsewhere.text()));
        let res = request
            .post("/sign_in_codes/use")
            .clear_cookies()
            .do_not_save_cookies()
            .form(&[("code", &second)])
            .await;
        assert_eq!(res.status_code(), 401);
        answers.push(("a code that's refused", res.text()));
        // What m8r keeps of the two codes, before a session's end takes the second.
        let codes = sign_in_codes::Entity::find().all(&ctx.db).await.unwrap();

        // Every page and answer that has to do with who gets in, and the pages around them.
        for path in [
            "/passkeys",
            "/settings",
            "/connections",
            "/",
            "/agent_tasks",
            "/errors",
            "/api/settings",
            "/api/agent_task_runs",
            "/api/sessions",
            "/api/sign_in_codes",
            "/sessions",
        ] {
            answers.push((path, request.get(path).await.text()));
        }
        // What a token gets, where it gets something and where it gets nothing.
        for path in [
            "/api/agent_task_runs",
            "/api/settings",
            "/passkeys",
            "/api/sessions",
        ] {
            let res = request.get(path).authorization_bearer(&api_token).await;
            answers.push((path, res.text()));
        }
        let res = request.post("/sign_in_codes");
        let res = res.authorization_bearer(&api_token).await;
        assert_eq!(res.status_code(), 403);
        answers.push(("a code for a token", res.text()));
        let ids = rows(&ctx).await;
        let res = request.post(&format!("/sessions/{}/end", ids[1].id)).await;
        assert_eq!(res.status_code(), 303);
        answers.push(("an end", res.text()));
        let res = request.post("/sessions/999/end").await;
        answers.push(("an end of no session", res.text()));
        let res = request.post("/passkeys/sign-out").await;
        answers.push(("a sign-out", res.text()));
        let res = request
            .get("/passkeys")
            .add_header("cookie", &*cookie)
            .await;
        assert_eq!(res.status_code(), 401);
        answers.push(("a look with a cookie that's over", res.text()));

        // What nobody may read there: a code, however it's written, a session's id or its
        // cookie, what m8r keeps of them, m8r's secret, a token, and the private key.
        let mut held = vec![
            first.clone(),
            sign_in_codes::typed(&first),
            second.clone(),
            sign_in_codes::typed(&second),
            id_of(&ctx, &cookie),
            id_of(&ctx, &other),
            cookie.split_once('=').unwrap().1.to_string(),
            other.split_once('=').unwrap().1.to_string(),
            secret,
            api_token,
            "ssh_private_key".to_string(),
        ];
        held.extend(PRIVATE_KEY.lines().map(str::to_string));
        held.extend(ids.iter().map(|session| session.digest.clone()));
        held.extend(codes.iter().map(|code| code.digest.clone()));
        assert_eq!((ids.len(), codes.len(), held.len()), (2, 2, 17));
        assert_eq!(answers.len(), 24);
        for (what, text) in &answers {
            for secret in &held {
                assert!(!text.contains(secret), "{what} has what it mustn't");
            }
        }
        // The one page that shows a code shows the one that it made, one time, and nothing
        // else of those.
        assert_eq!(shows.matches(&second).count(), 1);
        for secret in held.iter().filter(|held| **held != second) {
            assert!(!shows.contains(secret), "the page with the code has more");
        }

        // The log says that a code was made, signed in or was refused, and nothing of the
        // code. It has no session's id either. No proxy says where these requests are
        // from, so each line has the address of the connection, and that alone.
        let log = logged.text();
        for said in [
            "A sign-in code was made from=127.0.0.1 by=\"session 1\"\n",
            "A sign-in code signed in from=127.0.0.1 session_id=1 made_by=\"the command\"\n",
            "A sign-in code was refused from=127.0.0.1\n",
        ] {
            assert!(log.contains(said), "the log doesn't say: {said}");
        }
        for (n, secret) in held.iter().chain([&second]).enumerate() {
            // As it is, or as the hexadecimal digits of its bytes.
            let hex: String = secret.bytes().map(|byte| format!("{byte:02x}")).collect();
            assert!(
                !log.contains(&**secret) && !log.contains(&hex),
                "the log has what it mustn't: {n}"
            );
        }
    })
    .await;
}
