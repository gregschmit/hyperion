//! The Tools page. Here m8r manages no account, as the tests' config says: it shows what the
//! dotfiles repo's file says and whether the tools are signed in, and it clones, installs
//! and updates nothing. `tests/dotfiles` starts m8r where it manages one.

use std::fs;

use loco_rs::{
    prelude::*,
    testing::request::{request_with_config, RequestConfigBuilder},
};
use m8r::{
    app::App,
    initializers::access,
    models::{errors, settings as record, tokens},
    settings::Settings,
    terminals::Terminals,
};
use serial_test::serial;

use crate::{
    dotfiles::{file, message, settle, Origin},
    support::{self, queue, share_path, sign_in, signed_in, start, token, Sandbox},
};

const TABS: &str = r#"<nav class="tabs" aria-label="Settings">"#;

/// A page as one line of words, whatever way its template is laid out.
fn words(page: &str) -> String {
    page.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[tokio::test]
#[serial]
async fn the_tools_page_shows_what_the_file_says_and_runs_no_command_here() {
    signed_in(|request, ctx| async move {
        let db = &ctx.db;
        // The check of another test's sign-ins says nothing here.
        let _ = fs::remove_file(Settings::from_context(&ctx).unwrap().auth_check_file());
        let res = request.get("/tools").await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();

        // Tools is a tab under Settings, after Settings itself.
        let tabs = page.split_once(TABS).unwrap().1;
        let tabs: Vec<&str> = tabs.split_once("</nav>").unwrap().0.lines().collect();
        let tabs: Vec<&str> = tabs.iter().map(|tab| tab.trim()).collect();
        let tabs: Vec<&str> = tabs.into_iter().filter(|tab| !tab.is_empty()).collect();
        assert_eq!(
            tabs,
            [
                r#"<a href="/settings">Settings</a>"#,
                r#"<a href="/tools" aria-current="page">Tools</a>"#,
                r#"<a href="/passkeys">Passkeys</a>"#,
                r#"<a href="/connections">Connections</a>"#,
            ]
        );
        assert!(page.contains(r#"<a href="/settings" aria-current="page">Settings</a>"#));
        let page = words(&page);
        // With no dotfiles repo there's nothing to show, and nothing is wrong.
        for shown in [
            "The settings name no dotfiles repo, so the account",
            "doesn't manage the account here",
        ] {
            assert!(page.contains(shown), "{shown}: {page}");
        }
        for absent in ["Dotfiles repo</th>", "formaction", "<button>", "<h2>"] {
            assert!(!page.contains(absent), "{absent}: {page}");
        }

        // A dotfiles repo that isn't cloned. That's no error where the account is yours.
        let sandbox = Sandbox::new("requests-tools");
        let origin = Origin::new(&sandbox);
        let said = "install = \"./dotfiles install\"\nupdate = \"dotfiles update auto\"\n\
                    auth = \"dotfiles auth\"\n\
                    auth_check = \"test -e {at}/signed && echo dotfiles: claude: signed in\"\n\
                    tools = [\"codex\", \"claude\", \"gh\"]\n";
        // Until m8r can read the file, an agent's form offers every tool that m8r can start.
        let form = request.get("/agents/new").await.text();
        for tool in ["claude", "codex", "agy", "opencode"] {
            let option = format!(r#"<option value="{tool}""#);
            assert!(form.contains(&option), "{tool}: {form}");
        }
        origin.say(&file(&sandbox, said));
        let repos_dir = sandbox.path("git");
        settle(db, &origin.source(), &repos_dir).await;
        let page = words(&request.get("/tools").await.text());
        assert!(page.contains(&origin.source()), "{page}");
        assert!(
            page.contains(r#"<small id="not-cloned">not cloned yet</small>"#),
            "{page}"
        );
        // m8r doesn't know what the file says until the checkout is there.
        assert!(!page.contains(r#"<th scope="row">Install</th>"#), "{page}");
        assert!(!page.contains("<button>"), "{page}");
        assert!(!repos_dir.exists());
        assert_eq!(message(db, errors::DOTFILES).await, "");

        // You cloned it. The page shows the checkout, and what the file says by the name
        // of each key. It checks the sign-ins, and offers no command to run.
        let checkout = repos_dir.join("dotfiles");
        origin.clone_to(&checkout);
        let page = words(&request.get("/tools").await.text());
        let marks = sandbox.path("marks");
        for shown in [
            &*format!(
                r#"<span class="mono address">{}</span>"#,
                checkout.display()
            ),
            r#"<small id="commit">at "#,
            "Change the dotfiles",
            &*format!(
                r#"<th scope="row">Repos dir</th> <td class="mono" id="repos_dir">{}</td>"#,
                repos_dir.display()
            ),
            r#"<th scope="row">Install</th> <td id="install"><code>./dotfiles install</code></td>"#,
            r#"<th scope="row">Update</th> <td id="update"><code>dotfiles update auto</code></td>"#,
            r#"<th scope="row">Auth</th> <td id="auth"><code>dotfiles auth</code></td>"#,
            &*format!(
                r#"<th scope="row">Auth check</th> <td id="auth_check"><code>test -e {}/signed"#,
                marks.display()
            ),
            r#"<td class="mono" id="file-tools">codex, claude, gh</td>"#,
            "<button>Auth check</button>",
            r#"<span class="status failed">exit status 1</span>"#,
        ] {
            assert!(page.contains(shown), "{shown}: {page}");
        }
        assert!(!page.contains("formaction"), "{page}");
        assert!(!page.contains("What m8r ran"), "{page}");
        // The check failed, and that's an error, which leads here.
        let why = message(db, errors::AUTH).await;
        assert!(why.starts_with("The auth check of the dotfiles repo fails"));
        let list = words(&request.get("/errors").await.text());
        assert!(list.contains(r#"<a href="/tools">auth</a>"#), "{list}");
        // An agent's form offers the file's tools, of those that m8r can start: the first
        // of them for a new agent.
        let form = request.get("/agents/new").await.text();
        assert!(
            form.contains(r#"<option value="claude" selected>claude</option>"#),
            "{form}"
        );
        assert!(form.contains(r#"<option value="codex">codex</option>"#), "{form}");
        for tool in ["agy", "opencode", "gh"] {
            let option = format!(r#"<option value="{tool}""#);
            assert!(!form.contains(&option), "{tool}: {form}");
        }
        // An agent keeps the tool that it has, whatever the file names now.
        let agy = m8r::models::agents::Params {
            name: "agy".to_string(),
            tool: "agy".to_string(),
            ..m8r::models::agents::Params::default()
        };
        let made = m8r::models::agents::Model::create(db, &agy).await;
        let form = request
            .get(&format!("/agents/{}", made.unwrap().unwrap().id))
            .await
            .text();
        assert!(
            form.contains(r#"<option value="agy" selected>agy</option>"#),
            "{form}"
        );

        // A command's button is for an account of m8r's own: here a post of one starts
        // nothing, and says why.
        for command in ["install", "update", "auth"] {
            let res = request.post(&format!("/tools/{command}")).await;
            assert_eq!(res.status_code(), 200, "{command}");
            let page = words(&res.text());
            assert!(
                page.contains("only where it manages its account (M8R_MANAGED)"),
                "{command}: {page}"
            );
        }
        assert!(Terminals::of(&ctx).unwrap().list().is_empty());
        // The file has no other command for a person to run.
        for path in ["/tools/auth_check", "/tools/claude", "/tools/claude/login"] {
            assert_eq!(request.post(path).await.status_code(), 404, "{path}");
        }

        // The person signs in, by a shell of their own. A page that's loaded soon after
        // the last check shows that one, and "Auth check" checks now.
        fs::write(marks.join("signed"), "").unwrap();
        let page = words(&request.get("/tools").await.text());
        assert!(page.contains("exit status 1"), "{page}");
        let res = request.post("/tools/check").await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(support::location(&res), "/tools");
        let page = words(&request.get("/tools").await.text());
        for shown in [
            r#"<span class="status done">signed in</span>"#,
            r#"<pre id="auth-check-said">dotfiles: claude: signed in</pre>"#,
        ] {
            assert!(page.contains(shown), "{shown}: {page}");
        }
        assert_eq!(message(db, errors::AUTH).await, "");

        // A file that m8r can't use: the page says why, and shows nothing of it.
        fs::write(checkout.join("m8r.toml"), "install = \"./install\"\n").unwrap();
        let page = words(&request.get("/tools").await.text());
        assert!(
            page.contains(r#"<div class="problem" id="dotfiles-problem">It doesn&#39;t say where the repos are"#),
            "{page}"
        );
        assert!(!page.contains(r#"<th scope="row">Install</th>"#), "{page}");
        assert!(!page.contains("<button>"), "{page}");
        // The record keeps the place that the file last said.
        let record = record::Model::get(db).await.unwrap();
        assert_eq!(record.repos_dir, repos_dir.to_string_lossy());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_tools_are_for_a_session_or_a_token_for_everything() {
    request::<App, _, _>(|request, ctx| async move {
        let db = &ctx.db;
        // No scope names the tools: the file's commands run as the account.
        assert!(!tokens::RESOURCES.contains(&"tools"));
        assert!(tokens::Model::create(db, "tools", "tools")
            .await
            .unwrap()
            .is_err());
        let each = token(&ctx, "each", &tokens::RESOURCES.join(",")).await;
        let run = queue(db, "review", "/a", "cat").await;
        let run = start(db, run, "p").await;
        let of_run = access::run_token(&ctx, run.id, 60).unwrap();
        let link = share_path(&ctx, run.id, 60);
        let guest = link.split_once("?token=").unwrap().1.to_string();
        let changes = [
            "/tools/check",
            "/tools/install",
            "/tools/update",
            "/tools/auth",
            "/terminals/clone",
        ];

        // Nobody.
        let res = request.get("/tools").await;
        assert_eq!(res.status_code(), 401);
        assert!(res.text().contains("Sign in with a code"));
        for path in changes {
            assert_eq!(request.post(path).await.status_code(), 401, "{path}");
        }
        // A guest's link opens its run, and nothing of the tools.
        let res = request.get(&format!("/tools?token={guest}")).await;
        assert!([401, 403].contains(&res.status_code().as_u16()));
        assert!(!res.text().contains("m8r.toml"));
        // A token that doesn't cover everything: whatever its scope names, and a run's.
        for (name, held) in [("each", &each), (&*format!("run {}", run.id), &of_run)] {
            let res = request.get("/tools").authorization_bearer(held).await;
            assert_eq!(res.status_code(), 403, "{name}");
            let doesnt_cover = format!("The token {name} doesn't cover this.");
            assert!(res.text().contains(&doesnt_cover), "{name}: {}", res.text());
            for path in changes {
                let res = request.post(path).authorization_bearer(held).await;
                assert_eq!(res.status_code(), 403, "{name} {path}");
            }
        }
        // A token that covers the repos sees their page, with no way to clone one.
        let res = request.get("/repos").authorization_bearer(&each).await;
        assert_eq!(res.status_code(), 200);
        assert!(!res.text().contains("/terminals/clone"));

        // A token for everything.
        let all = token(&ctx, "mac", tokens::ALL).await;
        let res = request.get("/tools").authorization_bearer(&all).await;
        assert_eq!(res.status_code(), 200);
        let res = request
            .post("/tools/check")
            .authorization_bearer(&all)
            .await;
        assert_eq!(res.status_code(), 303);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn on_a_session_a_tools_command_comes_from_m8rs_own_pages() {
    let config = RequestConfigBuilder::new().save_cookies(true).build();
    request_with_config::<App, _, _>(config, |request, ctx| async move {
        sign_in(&request, &ctx).await;
        assert_eq!(request.get("/tools").await.status_code(), 200);
        let changes = [
            "/tools/check",
            "/tools/update",
            "/tools/auth",
            "/terminals/clone",
        ];
        // Another site's page can send the session's cookie along, so it starts nothing.
        for site in ["cross-site", "same-site"] {
            for path in changes {
                let res = request.post(path).add_header("sec-fetch-site", site).await;
                assert_eq!(res.status_code(), 403, "{site} {path}");
            }
        }
        let res = request
            .post("/tools/check")
            .add_header("sec-fetch-site", "same-origin")
            .await;
        assert_eq!(res.status_code(), 303);
    })
    .await;
}
