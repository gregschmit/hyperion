//! The Settings page with its tabs, and the settings in the API. Here m8r manages no account,
//! as the tests' config says. `tests/account` starts m8r where it manages one.

use loco_rs::{
    prelude::*,
    testing::request::{request_with_config, RequestConfigBuilder},
};
use m8r::{
    app::App,
    initializers::access,
    models::{errors, settings as record, tokens},
    restart::Restart,
};
use serde_json::{json, Value};
use serial_test::serial;

use crate::support::{location, queue, share_path, sign_in, signed_in, start, token};

const PUBLIC_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIStandInForAPublicKey m8r@host";
/// What stands in for a private key: two lines, for a test to look for.
const PRIVATE_KEY: &str = "stand-in-for-the-private-key\nits-second-line-b3BlbnNzaC1rZXk\n";

/// Give the record a key pair, as a start does where m8r manages its account.
async fn keyed(db: &DatabaseConnection) {
    let mut settings = record::Model::get(db).await.unwrap().into_active_model();
    settings.ssh_public_key = Set(PUBLIC_KEY.to_string());
    settings.ssh_private_key = Set(PRIVATE_KEY.to_string());
    settings.update(db).await.unwrap();
}

/// The record's `username`, `dotfiles_repo` and `repos_dir`.
async fn kept(db: &DatabaseConnection) -> (String, String, String) {
    let settings = record::Model::get(db).await.unwrap();
    (
        settings.username,
        settings.dotfiles_repo,
        settings.repos_dir,
    )
}

/// The record's `fqdn` and `memory_limit_gb`.
async fn host(db: &DatabaseConnection) -> (String, Option<i64>) {
    let settings = record::Model::get(db).await.unwrap();
    (settings.fqdn, settings.memory_limit_gb)
}

/// Whether the page has an element with this id.
fn has(page: &str, id: &str) -> bool {
    page.contains(&format!(r#"id="{id}""#))
}

/// The links of the navigation at the top of a page, and the tabs under Settings: each as
/// its HTML.
fn links<'a>(page: &'a str, nav: &str) -> Vec<&'a str> {
    let inside = page.split_once(nav).unwrap().1;
    let inside = inside.split_once("</nav>").unwrap().0;
    inside
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect()
}

const TABS: &str = r#"<nav class="tabs" aria-label="Settings">"#;

/// The status and the body of an answer.
fn answer(res: &axum_test::TestResponse) -> (u16, Value) {
    (res.status_code().as_u16(), res.json())
}

/// What a request that m8r turns away is told, where the answer is JSON.
fn refusal(res: &axum_test::TestResponse) -> (u16, String) {
    let body: Value = res.json();
    let why = body["description"].as_str().unwrap_or_default().to_string();
    (res.status_code().as_u16(), why)
}

#[tokio::test]
#[serial]
async fn the_settings_page_shows_the_record_and_saves_it() {
    signed_in(|request, ctx| async move {
        let db = &ctx.db;
        let res = request.get("/settings").await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();

        // Settings is in the navigation under Advanced, which shows as the current entry
        // for a page of its list. The passkeys and the connections are tabs of Settings.
        assert_eq!(
            links(&page, "<nav>"),
            [
                r#"<a href="/dashboards">Dashboards</a>"#,
                r#"<a href="/runs">Runs</a>"#,
                r#"<a href="/watchlist">Watchlist</a>"#,
                r#"<a href="/tasks">Tasks</a>"#,
                r#"<details class="menu">"#,
                r#"<summary aria-current="true">Advanced</summary>"#,
                "<div>",
                r#"<a href="/settings" aria-current="page">Settings</a>"#,
                r#"<a href="/repos">Repos</a>"#,
                r#"<a href="/terminals">Terminals</a>"#,
                r#"<a href="/errors">Errors</a>"#,
                "</div>",
                "</details>",
            ]
        );
        assert_eq!(
            links(&page, TABS),
            [
                r#"<a href="/settings" aria-current="page">Settings</a>"#,
                r#"<a href="/tools">Tools</a>"#,
                r#"<a href="/passkeys">Passkeys</a>"#,
                r#"<a href="/connections">Connections</a>"#,
            ]
        );

        // A field goes by its column's name, and says what it is.
        for (column, label) in [
            ("username", "Username"),
            ("dotfiles_repo", "Dotfiles repo"),
            ("repos_dir", "Repos dir"),
            ("fqdn", "FQDN"),
            ("memory_limit_gb", "Memory limit GB"),
        ] {
            let labelled = format!(r#"<label for="{column}">{label} <small>"#);
            assert!(page.contains(&labelled), "{column}: {page}");
            let field = format!(r#"<input type="text" id="{column}" name="{column}""#);
            assert!(page.contains(&field), "{column}: {page}");
        }
        assert!(
            page.contains(r#"name="repos_dir" class="mono" value="~/git""#),
            "{page}"
        );
        assert!(page.contains("A change moves no clone"), "{page}");
        // The two that say where m8r is and how much memory it gets have no value yet.
        for blank in [
            r#"name="fqdn" class="wide mono" value="""#,
            r#"name="memory_limit_gb" class="mono" value="""#,
            "Blank: 62.5% of the system's memory.",
            "sign in with a sign-in code from\n    <code>m8r code</code>",
        ] {
            assert!(page.contains(blank), "{blank}: {page}");
        }
        // The record has no name, so the page shows the address that's in use.
        assert!(
            page.contains(
                r#"<p class="muted" id="fqdn-now">In use now: <code>http://localhost:5150</code>, the address that m8r was started with.</p>"#
            ),
            "{page}"
        );
        // m8r manages no account here, and the page says what that means: no name to wait
        // for, no key, no restart, and nothing that reads the FQDN or the memory limit.
        assert!(
            page.contains("m8r doesn't manage the account here"),
            "{page}"
        );
        assert!(page.contains("GB have no effect."), "{page}");
        assert!(page.contains("m8r has no SSH key here."), "{page}");
        for managed in [
            "username-now",
            "Restart m8r",
            "/settings/restart",
            "copy-key",
            "restart-waits",
            "restarts m8r",
            "memory-max",
        ] {
            assert!(!page.contains(managed), "{managed}: {page}");
        }

        // The form saves the five.
        let res = request
            .post("/settings")
            .form(&[
                ("username", "dev"),
                ("dotfiles_repo", "git@git.example.com:dev/dotfiles.git"),
                ("repos_dir", "~/src"),
                ("fqdn", " M8R.Example.com "),
                ("memory_limit_gb", "16"),
            ])
            .await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(location(&res), "/settings");
        assert_eq!(
            kept(db).await,
            (
                "dev".to_string(),
                "git@git.example.com:dev/dotfiles.git".to_string(),
                "~/src".to_string()
            )
        );
        assert_eq!(host(db).await, ("m8r.example.com".to_string(), Some(16)));
        let page = request.get("/settings").await.text();
        for value in [
            r#"name="username" class="mono" value="dev""#,
            r#"name="dotfiles_repo" class="wide mono" value="git@git.example.com:dev/dotfiles.git""#,
            r#"name="repos_dir" class="mono" value="~/src""#,
            r#"name="fqdn" class="wide mono" value="m8r.example.com""#,
            r#"name="memory_limit_gb" class="mono" value="16""#,
        ] {
            assert!(page.contains(value), "{value}: {page}");
        }
        // The record's name isn't the address in use, so the page still shows that one.
        assert!(
            page.contains(
                r#"<p class="muted" id="fqdn-now">In use now: <code>http://localhost:5150</code>.</p>"#
            ),
            "{page}"
        );
        // Nothing reads the two here: m8r stays up, and the page says nothing of a restart.
        assert!(!has(&page, "restart-waits"), "{page}");
        assert!(!ctx.shared_store.get::<Restart>().unwrap().is_asked());
        // A form without the two keeps them, and blank fields take them away.
        let res = request
            .post("/settings")
            .form(&[("username", "dev"), ("repos_dir", "~/src")])
            .await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(host(db).await, ("m8r.example.com".to_string(), Some(16)));
        let res = request
            .post("/settings")
            .form(&[
                ("username", "dev"),
                ("repos_dir", "~/src"),
                ("fqdn", ""),
                ("memory_limit_gb", " "),
            ])
            .await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(host(db).await, (String::new(), None));
        // The Repos page says where a path is from.
        let repos = request.get("/repos").await.text();
        assert!(
            repos.contains(r#"<a href="/settings"><span class="mono">~/src</span></a>"#),
            "{repos}"
        );

        // What's wrong comes back with what was typed, and nothing of it is saved.
        let res = request
            .post("/settings")
            .form(&[
                ("username", "Dev"),
                ("dotfiles_repo", ""),
                ("repos_dir", "clones"),
            ])
            .await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(
            page.contains(r#"<div class="problem">A username is the name of a Unix account: "#),
            "{page}"
        );
        for value in [
            r#"name="username" class="mono" value="Dev""#,
            r#"name="dotfiles_repo" class="wide mono" value="""#,
            r#"name="repos_dir" class="mono" value="clones""#,
        ] {
            assert!(page.contains(value), "{value}: {page}");
        }
        assert_eq!(kept(db).await.0, "dev");
        for (fqdn, memory_limit_gb, problem) in [
            (
                "https://m8r.example.com/",
                "16",
                "An FQDN is a host name and nothing more, such as m8r.example.com: ",
            ),
            (
                "m8r.example.com",
                "16 GB",
                "A memory limit GB is a whole number of GB, from 1 to 99999. ",
            ),
        ] {
            let res = request
                .post("/settings")
                .form(&[
                    ("username", "other"),
                    ("repos_dir", "~/src"),
                    ("fqdn", fqdn),
                    ("memory_limit_gb", memory_limit_gb),
                ])
                .await;
            assert_eq!(res.status_code(), 200);
            let page = res.text();
            for shown in [
                format!(r#"<div class="problem">{problem}"#),
                format!(r#"name="fqdn" class="wide mono" value="{fqdn}""#),
                format!(r#"name="memory_limit_gb" class="mono" value="{memory_limit_gb}""#),
                r#"name="username" class="mono" value="other""#.to_string(),
            ] {
                assert!(page.contains(&shown), "{shown}: {page}");
            }
            assert_eq!(kept(db).await.0, "dev");
            assert_eq!(host(db).await, (String::new(), None));
        }
        let res = request
            .post("/settings")
            .form(&[("username", "dev"), ("repos_dir", "clones")])
            .await;
        assert!(
            res.text().contains(
                r#"<div class="problem">A repos dir says its whole place: it starts with ~/ or with /, such as ~/git.</div>"#
            ),
            "{}",
            res.text()
        );
        assert_eq!(kept(db).await.2, "~/src");

        // Nothing would start m8r again here, so it doesn't end.
        let res = request.post("/settings/restart").await;
        assert_eq!(res.status_code(), 200);
        assert!(
            res.text().contains(
                r#"<div class="problem">m8r restarts itself only where it manages its account (M8R_MANAGED). Here, nothing would start it again.</div>"#
            ),
            "{}",
            res.text()
        );
        assert!(!ctx.shared_store.get::<Restart>().unwrap().is_asked());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_passkeys_are_a_tab_under_settings() {
    signed_in(|request, _ctx| async move {
        let res = request.get("/passkeys").await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(page.contains("<h1>Settings</h1>"), "{page}");
        // The page is under Settings in the navigation, which has no link of its own to it.
        let nav = links(&page, "<nav>");
        assert!(
            nav.contains(&r#"<a href="/settings" aria-current="page">Settings</a>"#),
            "{nav:?}"
        );
        assert!(!nav.iter().any(|link| link.contains("asskeys")), "{nav:?}");
        assert_eq!(
            links(&page, TABS),
            [
                r#"<a href="/settings">Settings</a>"#,
                r#"<a href="/tools">Tools</a>"#,
                r#"<a href="/passkeys" aria-current="page">Passkeys</a>"#,
                r#"<a href="/connections">Connections</a>"#,
            ]
        );
        assert!(page.contains(r#"action="/passkeys/register""#), "{page}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_connections_are_a_tab_under_settings() {
    signed_in(|request, _ctx| async move {
        let res = request.get("/connections").await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(page.contains("<h1>Settings</h1>"), "{page}");
        // The page is under Settings in the navigation, which has no link of its own to it.
        let nav = links(&page, "<nav>");
        assert!(
            nav.contains(&r#"<a href="/settings" aria-current="page">Settings</a>"#),
            "{nav:?}"
        );
        assert!(
            !nav.iter().any(|link| link.contains("onnections")),
            "{nav:?}"
        );
        assert_eq!(
            links(&page, TABS),
            [
                r#"<a href="/settings">Settings</a>"#,
                r#"<a href="/tools">Tools</a>"#,
                r#"<a href="/passkeys">Passkeys</a>"#,
                r#"<a href="/connections" aria-current="page">Connections</a>"#,
            ]
        );
        assert!(page.contains("No connections."), "{page}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_api_reads_and_changes_the_settings() {
    request::<App, _, _>(|request, ctx| async move {
        let token = token(&ctx, "mac", "all").await;
        let settings = "/api/settings";
        let as_new = json!({
            "username": "",
            "dotfiles_repo": "",
            "repos_dir": "~/git",
            "ssh_public_key": "",
            "fqdn": "",
            "memory_limit_gb": null,
            "tools_updated_at": null,
            // m8r manages no account here: no change restarts it, and none waits.
            "restart": "",
        });
        let res = request.get(settings).authorization_bearer(&token).await;
        assert_eq!(answer(&res), (200, as_new.clone()));

        // A change has only what changes, and answers with the settings as they're saved.
        let res = request
            .patch(settings)
            .authorization_bearer(&token)
            .json(&json!({ "repos_dir": " /srv/clones " }))
            .await;
        let mut saved = as_new.clone();
        saved["repos_dir"] = json!("/srv/clones");
        assert_eq!(answer(&res), (200, saved.clone()));
        let res = request
            .patch(settings)
            .authorization_bearer(&token)
            .json(&json!({
                "username": "dev",
                "dotfiles_repo": "git@git.example.com:dev/dotfiles.git",
            }))
            .await;
        saved["username"] = json!("dev");
        saved["dotfiles_repo"] = json!("git@git.example.com:dev/dotfiles.git");
        assert_eq!(answer(&res), (200, saved.clone()));
        let res = request
            .patch(settings)
            .authorization_bearer(&token)
            .json(&json!({}))
            .await;
        assert_eq!(answer(&res), (200, saved.clone()));
        // The name that people reach m8r at is kept lowercase, and the memory limit is a
        // number of GB.
        let res = request
            .patch(settings)
            .authorization_bearer(&token)
            .json(&json!({ "fqdn": "M8R.Example.com", "memory_limit_gb": 16 }))
            .await;
        saved["fqdn"] = json!("m8r.example.com");
        saved["memory_limit_gb"] = json!(16);
        assert_eq!(answer(&res), (200, saved.clone()));
        // A change with no limit in it keeps the limit, and `null` takes it away.
        let res = request
            .patch(settings)
            .authorization_bearer(&token)
            .json(&json!({ "fqdn": "" }))
            .await;
        saved["fqdn"] = json!("");
        assert_eq!(answer(&res), (200, saved.clone()));
        let res = request
            .patch(settings)
            .authorization_bearer(&token)
            .json(&json!({ "memory_limit_gb": null }))
            .await;
        saved["memory_limit_gb"] = json!(null);
        assert_eq!(answer(&res), (200, saved.clone()));
        let res = request
            .patch(settings)
            .authorization_bearer(&token)
            .json(&json!({ "fqdn": "m8r.example.com", "memory_limit_gb": 99_999 }))
            .await;
        saved["fqdn"] = json!("m8r.example.com");
        saved["memory_limit_gb"] = json!(99_999);
        assert_eq!(answer(&res), (200, saved.clone()));
        assert!(!ctx.shared_store.get::<Restart>().unwrap().is_asked());

        // What's wrong is the caller's to fix, and saves nothing.
        let limit = "A memory limit GB is a whole number of GB, from 1 to 99999. With no value, \
                     the limit is 62.5% of the system's memory.";
        for (body, why) in [
            (
                json!({ "username": "Dev" }),
                "A username is the name of a Unix account: a lowercase letter or _ first, then \
                 lowercase letters, digits, _ and -, and 32 characters at most.",
            ),
            (
                json!({ "dotfiles_repo": "--upload-pack=id x" }),
                "A dotfiles repo is what `git clone` takes, such as \
                 git@git.example.com:you/dotfiles.git: one word, which doesn't start with -.",
            ),
            (
                json!({ "username": "other", "repos_dir": "clones" }),
                "A repos dir says its whole place: it starts with ~/ or with /, such as ~/git.",
            ),
            (
                json!({ "username": "other", "fqdn": "https://other.example.com:8443/" }),
                "An FQDN is a host name and nothing more, such as m8r.example.com: parts of \
                 letters, digits and hyphens with dots between them, and 253 characters at \
                 most. It has no scheme, no port and no path, and it's no address.",
            ),
            (
                json!({ "fqdn": "other.example.com", "memory_limit_gb": 0 }),
                limit,
            ),
            (json!({ "memory_limit_gb": 100_000 }), limit),
            (json!({ "memory_limit_gb": 1.5 }), limit),
        ] {
            let res = request
                .patch(settings)
                .authorization_bearer(&token)
                .json(&body)
                .await;
            assert_eq!(
                answer(&res),
                (400, json!({ "error": "Bad Request", "description": why })),
                "{body}"
            );
        }
        let res = request.get(settings).authorization_bearer(&token).await;
        assert_eq!(answer(&res), (200, saved));

        // The record is one row: nothing adds one, removes it, or has an id.
        for res in [
            request.post(settings).authorization_bearer(&token).await,
            request.delete(settings).authorization_bearer(&token).await,
        ] {
            assert_eq!(res.status_code(), 405);
        }
        let res = request
            .get("/api/settings/1")
            .authorization_bearer(&token)
            .await;
        assert_eq!(res.status_code(), 404);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_api_takes_the_settings_by_their_names_and_no_other_field() {
    request::<App, _, _>(|request, ctx| async move {
        let token = token(&ctx, "mac", "all").await;
        let change = |body: Value| {
            let (request, token) = (&request, &token);
            async move {
                let change = request.patch("/api/settings");
                change.authorization_bearer(token).json(&body).await
            }
        };

        // A list isn't the fields in their order, and a body that's no object is nothing.
        for body in [
            json!(["dev", "git@git.example.com:dev/dotfiles.git", "/srv/clones"]),
            json!(["dev", null, null]),
            json!([]),
            json!("dev"),
            json!(null),
        ] {
            let res = change(body.clone()).await;
            assert_eq!(res.status_code(), 422, "{body}");
        }
        // m8r names a field that it doesn't know, and saves nothing of the body: a
        // misspelled name would else change nothing, and answer as if it had. Nobody sets
        // the key pair, so its fields are unknown here too.
        for field in ["repo_dir", "ssh_public_key", "ssh_private_key", "id"] {
            let body = json!({ "username": "dev", field: "x" });
            let why = format!(
                "unknown field `{field}`, expected one of `username`, `dotfiles_repo`, \
                 `repos_dir`, `fqdn`, `memory_limit_gb`"
            );
            assert_eq!(refusal(&change(body.clone()).await), (422, why), "{body}");
        }
        // The memory limit is a number, or null. The page's form sends it as text, and the
        // API doesn't take that: m8r names the field, whatever else the body has.
        for limit in [
            json!("16"),
            json!("8 GB"),
            json!(""),
            json!(true),
            json!([16]),
            json!({ "gb": 16 }),
        ] {
            let body = json!({ "username": "dev", "memory_limit_gb": limit });
            let why = "`memory_limit_gb` is a number, or null for no value.".to_string();
            assert_eq!(refusal(&change(body.clone()).await), (422, why), "{body}");
        }
        let as_new = (String::new(), String::new(), "~/git".to_string());
        assert_eq!(kept(&ctx.db).await, as_new);
        assert_eq!(host(&ctx.db).await, (String::new(), None));
        // A number and null are what it takes.
        let res = change(json!({ "memory_limit_gb": 16 })).await;
        assert_eq!(res.status_code(), 200);
        assert_eq!(host(&ctx.db).await, (String::new(), Some(16)));
        let res = change(json!({ "memory_limit_gb": null })).await;
        assert_eq!(res.status_code(), 200);
        assert_eq!(host(&ctx.db).await, (String::new(), None));
        let record = record::Model::get(&ctx.db).await.unwrap();
        assert_eq!(
            (&*record.ssh_public_key, &*record.ssh_private_key),
            ("", "")
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_private_key_is_in_no_page_and_no_answer() {
    signed_in(|request, ctx| async move {
        let db = &ctx.db;
        keyed(db).await;
        // An error from a start that couldn't write the key is on every page.
        let problem = "m8r can't write its SSH key in /home/dev/.ssh: Permission denied.";
        errors::Model::raise(db, errors::ACCOUNT, problem, None)
            .await
            .unwrap();

        // The public key is on the page, to copy and to register.
        let page = request.get("/settings").await.text();
        let shown = format!(
            r#"<textarea id="ssh_public_key" rows="4" readonly aria-label="SSH public key">{PUBLIC_KEY}</textarea>"#
        );
        assert!(page.contains(&shown), "{page}");
        assert!(
            page.contains(r#"<button type="button" id="copy-key">Copy</button>"#),
            "{page}"
        );
        assert!(
            page.contains("Add it to your account on each"),
            "{page}"
        );
        // The error leads to the page.
        let alert = r#"<strong><a href="/settings">account</a>:</strong>"#;
        assert!(page.contains(alert), "{page}");
        let listed = request.get("/errors").await.text();
        assert!(listed.contains(r#"href="/settings""#), "{listed}");

        // Every page and answer that has to do with the settings, as it goes well and as
        // it's refused.
        let mut answers = vec![("the page", page), ("the errors", listed)];
        for path in ["/passkeys", "/repos", "/", "/api/settings"] {
            answers.push((path, request.get(path).await.text()));
        }
        let res = request
            .post("/settings")
            .form(&[("username", "dev"), ("repos_dir", "~/git")])
            .await;
        assert_eq!(res.status_code(), 303);
        answers.push(("a save", res.text()));
        let res = request
            .post("/settings")
            .form(&[("username", "Dev"), ("repos_dir", "")])
            .await;
        answers.push(("a save that's refused", res.text()));
        let res = request.post("/settings/restart").await;
        answers.push(("a restart that's refused", res.text()));
        // The API takes no key. It names the field that it doesn't know, which is the
        // caller's own word, and gives nothing of the record or of what was sent.
        let res = request
            .patch("/api/settings")
            .json(&json!({
                "username": "other",
                "ssh_public_key": "ssh-ed25519 AAAAsomeone-elses",
                "ssh_private_key": "someone else's",
            }))
            .await;
        let (status, why) = refusal(&res);
        assert_eq!(status, 422);
        assert!(
            why.starts_with("unknown field `ssh_private_key`, expected "),
            "{why}"
        );
        let refused = res.text();
        let held = PRIVATE_KEY.lines().chain([PUBLIC_KEY]);
        for line in held.chain(["someone else's", "AAAAsomeone-elses"]) {
            assert!(!refused.contains(line), "{refused}");
        }
        let res = request
            .patch("/api/settings")
            .json(&json!({ "username": "other" }))
            .await;
        assert_eq!(
            answer(&res),
            (
                200,
                json!({
                    "username": "other",
                    "dotfiles_repo": "",
                    "repos_dir": "~/git",
                    "ssh_public_key": PUBLIC_KEY,
                    "fqdn": "",
                    "memory_limit_gb": null,
                    "tools_updated_at": null,
                    "restart": "",
                })
            )
        );
        answers.push(("a change", res.text()));
        let res = request
            .patch("/api/settings")
            .json(&json!({ "repos_dir": "" }))
            .await;
        assert_eq!(res.status_code(), 400);
        answers.push(("a change that's refused", res.text()));

        assert_eq!(answers.len(), 11);
        for (what, text) in answers {
            for line in PRIVATE_KEY.lines().chain(["ssh_private_key"]) {
                assert!(!text.contains(line), "{what} has {line}: {text}");
            }
        }
        // The record has the pair that it had.
        let settings = record::Model::get(db).await.unwrap();
        assert_eq!(settings.ssh_public_key, PUBLIC_KEY);
        assert_eq!(settings.ssh_private_key, PRIVATE_KEY);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_settings_are_for_a_session_or_a_token_for_everything() {
    request::<App, _, _>(|request, ctx| async move {
        let db = &ctx.db;
        keyed(db).await;
        // No scope names the settings, so no token is made for them alone.
        assert!(!tokens::RESOURCES.contains(&"settings"));
        let alone = tokens::Model::create(db, "settings", "settings").await;
        assert!(alone.unwrap().is_err());
        // A token for each resource that a scope names, a run's own token, and a guest's
        // share link.
        let each = token(&ctx, "each", &tokens::RESOURCES.join(",")).await;
        let run = queue(db, "review", "/a", "cat").await;
        let run = start(db, run, "p").await;
        let of_run = access::run_token(&ctx, run.id, 60).unwrap();
        let link = share_path(&ctx, run.id, 60);
        let guest = link.split_once("?token=").unwrap().1.to_string();
        let change = json!({
            "username": "intruder",
            "fqdn": "intruder.example.com",
            "memory_limit_gb": 1,
        });
        let form = [
            ("username", "intruder"),
            ("repos_dir", "/tmp"),
            ("fqdn", "intruder.example.com"),
            ("memory_limit_gb", "1"),
        ];

        // Nobody.
        for path in ["/settings", "/passkeys"] {
            let res = request.get(path).await;
            assert_eq!(res.status_code(), 401, "{path}");
            assert!(res.text().contains("Sign in with a code"), "{path}");
        }
        let res = request.get("/api/settings").await;
        assert_eq!(
            refusal(&res),
            (
                401,
                "You need a session, or a token: \"Authorization: Bearer <token>\".".to_string()
            )
        );
        assert_eq!(
            request
                .patch("/api/settings")
                .json(&change)
                .await
                .status_code(),
            401
        );
        assert_eq!(
            request.post("/settings").form(&form).await.status_code(),
            401
        );
        assert_eq!(request.post("/settings/restart").await.status_code(), 401);

        // A token that doesn't cover everything: whatever its scope names, and a run's.
        for (name, held) in [("each", &each), (&*format!("run {}", run.id), &of_run)] {
            let doesnt_cover = format!("The token {name} doesn't cover this.");
            let res = request.get("/settings").authorization_bearer(held).await;
            assert_eq!(res.status_code(), 403, "{name}");
            assert!(res.text().contains(&doesnt_cover), "{name}: {}", res.text());
            assert!(!res.text().contains(PUBLIC_KEY), "{name}");
            let res = request
                .get("/api/settings")
                .authorization_bearer(held)
                .await;
            assert_eq!(refusal(&res), (403, doesnt_cover.clone()), "{name}");
            let res = request
                .patch("/api/settings")
                .authorization_bearer(held)
                .json(&change)
                .await;
            assert_eq!(refusal(&res), (403, doesnt_cover), "{name}");
            let res = request
                .post("/settings")
                .authorization_bearer(held)
                .form(&form)
                .await;
            assert_eq!(res.status_code(), 403, "{name}");
            let res = request
                .post("/settings/restart")
                .authorization_bearer(held)
                .await;
            assert_eq!(res.status_code(), 403, "{name}");
        }

        // A guest's link is for its run's page.
        assert_eq!(request.get(&link).await.status_code(), 200);
        for path in ["/settings", "/api/settings"] {
            let res = request.get(&format!("{path}?token={guest}")).await;
            assert_eq!(res.status_code(), 401, "{path}");
            let res = request.get(path).authorization_bearer(&guest).await;
            assert_eq!(res.status_code(), 401, "{path}");
        }
        let res = request.get(&format!("/passkeys?token={guest}")).await;
        assert_eq!(res.status_code(), 401);
        for path in ["/settings", "/settings/restart"] {
            let res = request
                .post(&format!("{path}?token={guest}"))
                .form(&form)
                .await;
            assert_eq!(res.status_code(), 401, "{path}");
        }
        let res = request
            .patch(&format!("/api/settings?token={guest}"))
            .json(&change)
            .await;
        assert_eq!(res.status_code(), 401);

        // None of them changed anything.
        assert_eq!(
            kept(db).await,
            (String::new(), String::new(), "~/git".to_string())
        );
        assert_eq!(host(db).await, (String::new(), None));

        // A token for everything gets in, as a session does.
        let mac = token(&ctx, "mac", "all").await;
        let res = request.get("/settings").authorization_bearer(&mac).await;
        assert_eq!(res.status_code(), 200);
        assert!(res.text().contains(PUBLIC_KEY));
        let res = request
            .get("/api/settings")
            .authorization_bearer(&mac)
            .await;
        assert_eq!(res.json::<Value>()["ssh_public_key"], PUBLIC_KEY);
        let res = request
            .patch("/api/settings")
            .authorization_bearer(&mac)
            .json(&json!({ "username": "dev", "memory_limit_gb": 8 }))
            .await;
        assert_eq!(res.status_code(), 200);
        let res = request
            .post("/settings")
            .authorization_bearer(&mac)
            .form(&[
                ("username", "dev"),
                ("repos_dir", "~/src"),
                ("fqdn", "m8r.example.com"),
            ])
            .await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(
            kept(db).await,
            ("dev".to_string(), String::new(), "~/src".to_string())
        );
        assert_eq!(host(db).await, ("m8r.example.com".to_string(), Some(8)));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn on_a_session_a_change_of_the_settings_comes_from_m8rs_own_pages() {
    let config = RequestConfigBuilder::new().save_cookies(true).build();
    request_with_config::<App, _, _>(config, |request, ctx| async move {
        sign_in(&request, &ctx).await;
        let form = [
            ("username", "dev"),
            ("repos_dir", "~/src"),
            ("fqdn", "m8r.example.com"),
            ("memory_limit_gb", "8"),
        ];

        // A look needs nothing more than the session.
        assert_eq!(request.get("/settings").await.status_code(), 200);
        assert_eq!(request.get("/api/settings").await.status_code(), 200);
        // Another site's page can send the session's cookie along, so its change is none.
        for site in ["cross-site", "same-site"] {
            let res = request
                .post("/settings")
                .add_header("sec-fetch-site", site)
                .form(&form)
                .await;
            assert_eq!(res.status_code(), 403, "{site}");
            let res = request
                .post("/settings/restart")
                .add_header("sec-fetch-site", site)
                .await;
            assert_eq!(res.status_code(), 403, "{site}");
            let res = request
                .patch("/api/settings")
                .add_header("sec-fetch-site", site)
                .json(&json!({ "username": "dev", "fqdn": "m8r.example.com" }))
                .await;
            assert_eq!(res.status_code(), 403, "{site}");
        }
        assert_eq!(kept(&ctx.db).await.0, "");
        assert_eq!(host(&ctx.db).await, (String::new(), None));

        let res = request
            .post("/settings")
            .add_header("sec-fetch-site", "same-origin")
            .form(&form)
            .await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(
            kept(&ctx.db).await,
            ("dev".to_string(), String::new(), "~/src".to_string())
        );
        assert_eq!(
            host(&ctx.db).await,
            ("m8r.example.com".to_string(), Some(8))
        );
    })
    .await;
}
