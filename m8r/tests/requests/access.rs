use axum::http::{HeaderValue, Method};
use loco_rs::{
    app::Hooks,
    prelude::{EntityTrait, IntoActiveModel, RemoteIP},
    testing::{
        prelude::*,
        request::{request_with_config, RequestConfigBuilder},
    },
};
use m8r::{app::App, initializers::access, models::agent_task_runs};
use serial_test::serial;

use crate::support::{location, queue, share_path, signed_in, start, token};

fn keeps_cookies() -> loco_rs::testing::request::RequestConfig {
    RequestConfigBuilder::new().save_cookies(true).build()
}

#[tokio::test]
#[serial]
async fn nothing_answers_without_a_session() {
    request::<App, _, _>(|request, _ctx| async move {
        for path in [
            "/",
            "/agents",
            "/git_items",
            "/agent_tasks/new",
            "/static/m8r.css",
            "/nope",
        ] {
            let res = request.get(path).await;
            assert_eq!(res.status_code(), 401, "{path}");
            // The page says how to sign in: with a passkey, or with a sign-in code.
            let page = res.text();
            assert!(page.contains("Sign in with a passkey"), "{path}");
            assert!(page.contains("Sign in with a code"), "{path}");
            assert!(page.contains("<pre>m8r code</pre>"), "{path}");
        }
        let res = request.post("/git_items").form(&[("url", "x")]).await;
        assert_eq!(res.status_code(), 401);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_these_requests_get_past_the_guard_with_no_session_and_no_token() {
    request::<App, _, _>(|request, ctx| async move {
        let ask = |method: Method, path: String| {
            let request = &request;
            async move {
                // As a browser says of a form on one of m8r's own pages: the sign-in's own
                // requests need that much, and nothing else gets more by it.
                let own = request.method(method, &path);
                let res = own.add_header("sec-fetch-site", "same-origin").await;
                res.status_code().as_u16()
            }
        };

        // What's public (see the head of `initializers/access.rs`). Each gets the answer
        // of what it asks, which is never the guard's. These send nothing, so a sign-in
        // has no passkey, no prompt or no form, and the token endpoint has no request.
        let public = [
            (Method::POST, "/passkeys/login/start", 400),
            (Method::POST, "/passkeys/login/finish", 400),
            (Method::POST, "/sign_in_codes/use", 415),
            (Method::POST, "/oauth/token", 400),
            (Method::GET, "/.well-known/oauth-protected-resource", 200),
            (
                Method::GET,
                "/.well-known/oauth-protected-resource/mcp",
                200,
            ),
            (Method::GET, "/.well-known/oauth-authorization-server", 200),
            (Method::HEAD, "/.well-known/oauth-authorization-server", 200),
            (Method::GET, "/static/brand/m8r-logo-light.svg", 200),
            (Method::GET, "/static/brand/site.webmanifest", 200),
            (Method::GET, "/favicon.ico", 307),
        ];
        for (method, path, answer) in &public {
            let status = ask(method.clone(), (*path).to_string()).await;
            assert_eq!(status, *answer, "{method} {path}");
        }

        // Every route of the app, with each method that it takes, gets the guard's answer
        // unless it's one of those. A part of a path that names a row gets a number.
        let mut walked = 0;
        for route in App::routes(&ctx).collect() {
            let parts = route
                .uri
                .split('/')
                .map(|part| if part.starts_with('{') { "1" } else { part });
            let path = parts.collect::<Vec<_>>().join("/");
            for method in &route.actions {
                let open = public
                    .iter()
                    .any(|(open, at, _)| open == method && *at == route.uri);
                let status = ask(method.clone(), path.clone()).await;
                assert_eq!(status != 401, open, "{method} {path}: {status}");
                walked += 1;
            }
        }
        assert!(walked > 60, "the app's routes: {walked}");

        // Nothing beside them: the same paths another way, what's near them, and the rest.
        for (method, path) in [
            (Method::GET, "/passkeys/login/start"),
            (Method::GET, "/passkeys/login/finish"),
            (Method::GET, "/sign_in_codes/use"),
            (Method::PUT, "/sign_in_codes/use"),
            (Method::DELETE, "/sign_in_codes/use"),
            (Method::POST, "/sign_in_codes/use/"),
            (Method::POST, "/sign_in_codes/use/x"),
            (Method::POST, "/sign_in_codes"),
            (Method::GET, "/sign_in_codes"),
            (Method::POST, "/api/sign_in_codes/use"),
            (Method::POST, "/sessions/end"),
            (Method::POST, "/sessions/1/end"),
            (Method::GET, "/sessions"),
            (Method::GET, "/passkeys"),
            (Method::POST, "/passkeys/register/start"),
            (Method::POST, "/passkeys/register/finish"),
            (Method::POST, "/passkeys/1/remove"),
            (Method::POST, "/passkeys/sign-out"),
            (Method::GET, "/oauth/token"),
            (Method::GET, "/oauth/authorize"),
            (Method::POST, "/oauth/authorize"),
            (Method::POST, "/.well-known/oauth-authorization-server"),
            (Method::GET, "/.well-known/nope"),
            (Method::GET, "/static/m8r.css"),
            (Method::GET, "/static/passkeys.js"),
            (Method::GET, "/static/404.html"),
            (Method::POST, "/static/brand/m8r-logo-light.svg"),
            (Method::GET, "/static/brand/../m8r.css"),
            (Method::GET, "/"),
            (Method::GET, "/agents"),
            (Method::GET, "/agent_task_runs/1"),
            (Method::GET, "/api/agent_task_runs/1/output"),
            (Method::GET, "/settings"),
            (Method::GET, "/tools"),
            (Method::POST, "/tools/update"),
            (Method::POST, "/tools/check"),
            (Method::POST, "/tools/claude/login"),
            (Method::GET, "/connections"),
            (Method::GET, "/terminals"),
            (Method::POST, "/terminals/clone"),
            (Method::GET, "/api/settings"),
            (Method::GET, "/api/terminals/abcd1234/socket"),
            (Method::GET, "/mcp"),
            (Method::POST, "/mcp"),
            (Method::GET, "/nope"),
        ] {
            let status = ask(method.clone(), path.to_string()).await;
            assert_eq!(status, 401, "{method} {path}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_session_opens_the_pages_and_the_stylesheet_that_they_name() {
    signed_in(|request, _ctx| async move {
        let res = request.get("/").await;
        assert_eq!(res.status_code(), 200);
        // A page asks for the stylesheet at an address that changes when the stylesheet does,
        // so a browser never styles a new page with what it kept of an old one.
        let page = res.text();
        let stylesheet = page
            .split_once(r#"<link rel="stylesheet" href=""#)
            .unwrap()
            .1;
        let stylesheet = stylesheet.split_once('"').unwrap().0;
        let version = stylesheet.strip_prefix("/static/m8r.css?v=").unwrap();
        assert!(
            version.len() == 8 && version.chars().all(|c| c.is_ascii_hexdigit()),
            "{stylesheet}"
        );
        let res = request.get(stylesheet).await;
        assert_eq!(res.status_code(), 200);
        assert!(res.text().contains(".tabbed"), "{stylesheet}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_token_in_an_address_starts_no_session() {
    request_with_config::<App, _, _>(keeps_cookies(), |request, ctx| async move {
        let run = queue(&ctx.db, "review", "/a", "cat").await;
        let run = start(&ctx.db, run, "p").await;
        let share = share_path(&ctx, run.id, 60);
        let share = share.split_once("token=").unwrap().1.to_string();
        let all = token(&ctx, "all", "all").await;
        let of_run = access::run_token(&ctx, run.id, 60).unwrap();
        let code = crate::support::code(&ctx).await;

        // Whatever the token is: a share link's, one of `tokens`, a run's own, a sign-in
        // code, or none of m8r's. Only a run's share link takes a token there, and that
        // opens its run.
        for token in [&*share, &*all, &*of_run, &*code, "nonsense", ""] {
            for path in [
                "/",
                "/agents",
                "/passkeys",
                "/api/agent_task_runs",
                "/static/m8r.css",
            ] {
                let res = request.get(&format!("{path}?token={token}")).await;
                assert_eq!(res.status_code(), 401, "{path}");
                assert!(res.maybe_header("set-cookie").is_none(), "{path}");
            }
        }
        // The sign-in code's own address takes none either: it reads its form.
        let res = request
            .post(&format!("/sign_in_codes/use?token={share}&code={code}"))
            .add_header("sec-fetch-site", "same-origin")
            .form(&[("code", "")])
            .await;
        assert_eq!(res.status_code(), 401);
        assert!(res.maybe_header("set-cookie").is_none());
        // A page says that the link is no good, and how to sign in.
        let page = request.get("/?token=nonsense").await.text();
        assert!(page.contains("<p>That link isn't good. Sign in, or ask for a new one.</p>"));
        assert!(page.contains("Sign in with a passkey"), "{page}");
        assert_eq!(request.get("/").await.status_code(), 401);
        assert!(m8r::models::sessions::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_session_can_change_things() {
    signed_in(|request, ctx| async move {
        crate::support::repo(&ctx.db, "~/git/o/r", "https://github.com/o/r").await;
        let res = request
            .post("/git_items")
            .form(&[
                ("url", "https://github.com/o/r/issues/1"),
                ("priority", "high"),
                ("note", ""),
            ])
            .await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(location(&res), "/git_items");
    })
    .await;
}

/// What a request that m8r turns away is told, where the answer is JSON.
fn refusal(res: &axum_test::TestResponse) -> (u16, String) {
    let body: serde_json::Value = res.json();
    let why = body["description"].as_str().unwrap_or_default().to_string();
    (res.status_code().as_u16(), why)
}

#[tokio::test]
#[serial]
async fn on_a_session_a_change_must_come_from_one_of_m8rs_own_pages() {
    request_with_config::<App, _, _>(keeps_cookies(), |request, ctx| async move {
        crate::support::sign_in(&request, &ctx).await;
        crate::support::repo(&ctx.db, "~/git/o/r", "https://github.com/o/r").await;
        let item = [("url", "https://github.com/o/r/issues/1")];
        let from_elsewhere = "On a session, a request that changes something must come from \
                              one of m8r's own pages.";

        // A browser says how the page's site compares to m8r. Another site's page, and the
        // page of another host of the same site, can send the session's cookie along.
        for site in ["cross-site", "same-site", "none"] {
            let res = request
                .post("/git_items")
                .add_header("sec-fetch-site", site)
                .form(&item)
                .await;
            assert_eq!(res.status_code(), 403, "{site}");
            assert!(res.text().contains(from_elsewhere), "{site}");
            // The API has the same rule, and says so in JSON.
            let res = request
                .post("/api/git_items")
                .add_header("sec-fetch-site", site)
                .json(&serde_json::json!({ "url": item[0].1 }))
                .await;
            assert_eq!(refusal(&res), (403, from_elsewhere.to_string()), "{site}");
        }
        // A browser that doesn't say that says where the page is. That must be m8r's own
        // origin whole: the scheme, the host and the port of its public address, which is
        // `http://localhost:5150` here (`settings.url` in `config/test.yaml`).
        for (origin, status) in [
            // The same host with the other scheme, and with another port.
            ("https://localhost:5150", 403),
            ("http://localhost:5151", 403),
            ("http://localhost", 403),
            // A host under m8r's, and other sites.
            ("http://m8r.localhost:5150", 403),
            ("http://localhost:5150.evil.example", 403),
            ("https://evil.example", 403),
            // A page that hides where it is, and what's no origin as a browser writes one.
            ("null", 403),
            ("http://localhost:5150/", 403),
            ("", 403),
            ("http://localhost:5150", 303),
        ] {
            let res = request
                .post("/git_items")
                .add_header("origin", origin)
                .form(&item)
                .await;
            assert_eq!(res.status_code(), status, "{origin}");
        }
        // What the request says of itself is no measure: a page elsewhere whose address is
        // the `Host` that the request names isn't m8r's.
        for (host, origin) in [
            ("m8r.schmit.net", "https://m8r.schmit.net"),
            ("evil.example", "http://evil.example"),
            ("localhost:5151", "http://localhost:5151"),
        ] {
            let res = request
                .post("/git_items")
                .add_header("host", host)
                .add_header("origin", origin)
                .form(&item)
                .await;
            assert_eq!(res.status_code(), 403, "{origin}");
        }
        // What says neither is no page of m8r's.
        let res = request.post("/git_items").form(&item).await;
        assert_eq!(res.status_code(), 403);
        let res = request.delete("/api/git_items/1").await;
        assert_eq!(res.status_code(), 403);
        // A `Sec-Fetch-Site` that's no text is still the browser's word, and it isn't
        // `same-origin`: m8r's own `Origin` beside it changes nothing.
        let res = request
            .post("/git_items")
            .add_header("sec-fetch-site", HeaderValue::from_bytes(b"\xff").unwrap())
            .add_header("origin", "http://localhost:5150")
            .form(&item)
            .await;
        assert_eq!(res.status_code(), 403);
        // From m8r's own page, it goes through. And a look changes nothing, so it needs none
        // of this.
        let res = request
            .delete("/api/git_items/1")
            .add_header("sec-fetch-site", "same-origin")
            .await;
        assert_eq!(res.status_code(), 200);
        for path in ["/git_items", "/api/git_items"] {
            let res = request
                .get(path)
                .add_header("sec-fetch-site", "cross-site")
                .await;
            assert_eq!(res.status_code(), 200, "{path}");
        }

        // A token is in a header, which no other site's page can send. So its holder needs
        // none of this either.
        let token = token(&ctx, "mac", "all").await;
        let res = request
            .post("/api/git_items")
            .authorization_bearer(&token)
            .add_header("sec-fetch-site", "cross-site")
            .json(&serde_json::json!({ "url": item[0].1 }))
            .await;
        assert_eq!(res.status_code(), 200);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_session_opens_the_api_as_it_opens_the_pages() {
    signed_in(|request, ctx| async move {
        crate::support::repo(&ctx.db, "~/git/o/r", "https://github.com/o/r").await;
        for path in [
            "/api/git_items",
            "/api/repos",
            "/api/agent_tasks",
            "/api/agent_task_runs",
        ] {
            assert_eq!(request.get(path).await.status_code(), 200, "{path}");
        }
        // It changes things there too, as a page's script would.
        let res = request
            .post("/api/git_items")
            .json(&serde_json::json!({ "url": "https://github.com/o/r/issues/1" }))
            .await;
        assert_eq!(res.status_code(), 200);
        assert_eq!(res.json::<serde_json::Value>()["id"], 1);
        // What isn't there is no more there for a session.
        assert_eq!(request.get("/api/nope").await.status_code(), 404);
        assert_eq!(request.get("/api").await.status_code(), 404);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_api_says_in_json_that_it_wants_a_session_or_a_token() {
    request::<App, _, _>(|request, _ctx| async move {
        for path in [
            "/api/git_items",
            "/api/agent_task_runs",
            "/api",
            "/api/nope",
        ] {
            let res = request.get(path).await;
            assert_eq!(
                refusal(&res),
                (
                    401,
                    "You need a session, or a token: \"Authorization: Bearer <token>\"."
                        .to_string()
                ),
                "{path}"
            );
            assert_eq!(res.header("www-authenticate"), "Bearer", "{path}");
        }
        let res = request.delete("/api/git_items/1").await;
        assert_eq!(res.status_code(), 401);
        // Only "Bearer" carries a token.
        let res = request
            .get("/api/git_items")
            .add_header("authorization", "Basic m8r_nope")
            .await;
        assert_eq!(res.status_code(), 401);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_mcp_endpoint_wants_a_token_and_never_takes_a_session() {
    signed_in(|request, ctx| async move {
        let want = "Send a token: \"Authorization: Bearer <token>\".";
        let res = request.get("/mcp").await;
        assert_eq!(refusal(&res), (401, want.to_string()));
        // Where an OAuth client reads how to get a token, and what it can ask for.
        assert_eq!(
            res.header("www-authenticate"),
            "Bearer resource_metadata=\"http://localhost:5150/.well-known/\
             oauth-protected-resource/mcp\", scope=\"git_items repos agent_task_runs\""
        );
        let res = request.post("/mcp").json(&serde_json::json!({})).await;
        assert_eq!(refusal(&res), (401, want.to_string()));

        // With a token, the endpoint answers: here, that it wants a message it can read.
        let token = token(&ctx, "mac", "all").await;
        let res = request
            .post("/mcp")
            .authorization_bearer(&token)
            .json(&serde_json::json!({}))
            .await;
        assert_ne!(res.status_code(), 401);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_token_opens_the_pages_of_what_it_covers() {
    request::<App, _, _>(|request, ctx| async move {
        m8r::models::errors::Model::raise(&ctx.db, "gh", "m8r finds no such command.", None)
            .await
            .unwrap();
        let mac = token(&ctx, "mac", "all").await;
        let reader = token(&ctx, "reader", "agent_task_runs").await;
        let duet = token(&ctx, "duet", "git_items").await;
        let get = |path: &'static str, token: String| {
            let request = &request;
            async move { request.get(path).authorization_bearer(token).await }
        };

        // A page is part of the same resource as the API's part of that name. So the list
        // of one task's runs is part of the runs, like the list of them all.
        queue(&ctx.db, "triage", "/home/m8r/git/rxg", "cat").await;
        for (path, covered_by_reader, covered_by_duet) in [
            ("/", false, false),
            ("/dashboards", false, false),
            ("/agent_task_runs", true, false),
            ("/agent_task_runs?agent_task_id=1", true, false),
            ("/agent_task_runs/1", true, false),
            ("/agent_sessions", false, false),
            ("/agent_sessions?agent_id=1", false, false),
            ("/git_items", false, true),
            ("/agents", false, false),
            ("/agent_tasks", false, false),
            ("/agent_tasks/new", false, false),
            ("/repos", false, false),
            ("/settings", false, false),
            ("/tools", false, false),
            ("/errors", false, false),
        ] {
            let expected = |covered: bool| if covered { 200 } else { 403 };
            let res = get(path, reader.clone()).await;
            assert_eq!(
                res.status_code(),
                expected(covered_by_reader),
                "{path} reader"
            );
            let res = get(path, duet.clone()).await;
            assert_eq!(res.status_code(), expected(covered_by_duet), "{path} duet");
            assert_eq!(get(path, mac.clone()).await.status_code(), 200, "{path}");
        }
        // A page says so as a page does.
        let res = get("/agent_tasks", duet.clone()).await;
        assert!(
            res.text()
                .contains("<p>The token duet doesn't cover this.</p>"),
            "{}",
            res.text()
        );
        // The stylesheet is for whoever gets in, and what isn't there isn't.
        assert_eq!(
            get("/static/m8r.css", duet.clone()).await.status_code(),
            200
        );
        assert_eq!(get("/nope", duet.clone()).await.status_code(), 403);
        assert_eq!(get("/nope", mac.clone()).await.status_code(), 404);

        // The errors tell of every part of m8r, so a page shows them only to a caller who
        // covers everything.
        let shown = "m8r finds no such command";
        assert!(get("/agent_task_runs/1", mac.clone())
            .await
            .text()
            .contains(shown));
        let page = get("/agent_task_runs/1", reader.clone()).await.text();
        assert!(
            !page.contains(shown) && !page.contains("class=\"alert\""),
            "{page}"
        );

        // A token changes what it covers on a page too, and needs no page of m8r's for it.
        crate::support::repo(&ctx.db, "~/git/o/r", "https://github.com/o/r").await;
        let item = [("url", "https://github.com/o/r/issues/1")];
        let res = request
            .post("/git_items")
            .authorization_bearer(&duet)
            .form(&item)
            .await;
        assert_eq!(res.status_code(), 303);
        let res = request
            .post("/git_items")
            .authorization_bearer(&reader)
            .form(&item)
            .await;
        assert_eq!(res.status_code(), 403);

        // A token that isn't m8r's opens no page, and the page says why.
        let res = get("/agent_tasks", "m8r_nope".to_string()).await;
        assert_eq!(res.status_code(), 401);
        assert!(res.text().contains("or it was revoked."), "{}", res.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_token_covers_what_its_scope_names() {
    request::<App, _, _>(|request, ctx| async move {
        let duet = token(&ctx, "duet", "git_items").await;
        let both = token(&ctx, "both", "agent_task_runs,repos").await;
        let mac = token(&ctx, "mac", "all").await;
        let status = |path: &'static str, token: String| {
            let request = &request;
            async move {
                let res = request.get(path).authorization_bearer(token).await;
                res.status_code().as_u16()
            }
        };
        for (path, covered_by_duet, covered_by_both) in [
            ("/api/git_items", true, false),
            ("/api/repos", false, true),
            ("/api/agent_tasks", false, false),
            ("/api/agent_task_runs", false, true),
        ] {
            let expected = |covered: bool| if covered { 200 } else { 403 };
            assert_eq!(
                status(path, duet.clone()).await,
                expected(covered_by_duet),
                "{path}"
            );
            assert_eq!(
                status(path, both.clone()).await,
                expected(covered_by_both),
                "{path}"
            );
            assert_eq!(status(path, mac.clone()).await, 200, "{path}");
        }
        let res = request
            .get("/api/agent_tasks/1")
            .authorization_bearer(&duet)
            .await;
        assert_eq!(
            refusal(&res),
            (403, "The token duet doesn't cover this.".to_string())
        );
        // What isn't a resource is nothing that a scope names.
        assert_eq!(status("/api", duet.clone()).await, 403);
        assert_eq!(status("/api/git_items_too", duet.clone()).await, 403);
        assert_eq!(status("/api/nope", mac.clone()).await, 404);

        // A token that m8r never made, and one that it no longer keeps.
        let res = request
            .get("/api/agent_task_runs")
            .authorization_bearer("m8r_nope")
            .await;
        assert_eq!(
            refusal(&res),
            (
                401,
                "That token isn't m8r's, or it was revoked.".to_string()
            )
        );
        assert!(m8r::models::tokens::Model::revoke(&ctx.db, "mac")
            .await
            .unwrap());
        assert_eq!(status("/api/agent_task_runs", mac).await, 401);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_runs_token_works_while_the_run_does_and_covers_the_git_items() {
    request::<App, _, _>(|request, ctx| async move {
        let run = queue(&ctx.db, "review", "/a", "cat").await;
        let token = access::run_token(&ctx, run.id, 60).unwrap();
        let items = |token: String| {
            let request = &request;
            async move {
                request
                    .get("/api/git_items")
                    .authorization_bearer(token)
                    .await
            }
        };

        // Not yet: the run waits.
        assert_eq!(
            refusal(&items(token.clone()).await),
            (401, "That run is over, and so is its token.".to_string())
        );
        let run = start(&ctx.db, run, "p").await;
        assert_eq!(items(token.clone()).await.status_code(), 200);
        let res = request
            .get("/api/agent_tasks")
            .authorization_bearer(&token)
            .await;
        assert_eq!(
            refusal(&res),
            (403, format!("The token run {} doesn't cover this.", run.id))
        );

        run.into_active_model()
            .finished(
                &ctx.db,
                agent_task_runs::Status::Done,
                String::new(),
                String::new(),
            )
            .await
            .unwrap();
        assert_eq!(items(token).await.status_code(), 401);

        // A token for a run that isn't there, and a share link's.
        let nowhere = access::run_token(&ctx, 999, 60).unwrap();
        assert_eq!(items(nowhere).await.status_code(), 401);
        let link = share_path(&ctx, 1, 60);
        let link = link.split_once("token=").unwrap().1.to_string();
        assert_eq!(
            refusal(&items(link).await),
            (401, "That token isn't m8r's, or it expired.".to_string())
        );
        assert_eq!(items("not.a.jwt".to_string()).await.status_code(), 401);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_runs_token_starts_no_session() {
    request_with_config::<App, _, _>(keeps_cookies(), |request, ctx| async move {
        let run = queue(&ctx.db, "review", "/a", "cat").await;
        let run = start(&ctx.db, run, "p").await;
        let token = access::run_token(&ctx, run.id, 60).unwrap();

        let res = request.get(&format!("/?token={token}")).await;
        assert_eq!(res.status_code(), 401);
        assert_eq!(request.get("/").await.status_code(), 401);
    })
    .await;
}

#[test]
fn a_line_of_the_log_gets_the_callers_address_alone() {
    let address = "203.0.113.7".parse().unwrap();
    // Whether the proxy said it, or it's the connection's own.
    assert_eq!(access::address(RemoteIP::Forwarded(address)), "203.0.113.7");
    assert_eq!(access::address(RemoteIP::Socket(address)), "203.0.113.7");
    // One word for a request that has none.
    assert_eq!(access::address(RemoteIP::None), "unknown");
}
