//! The Tools page. Here m8r manages no account, as the tests' config says: it shows what the
//! dotfiles declare and how each tool is, and it clones, installs and updates nothing.
//! `tests/dotfiles` starts m8r where it manages one.

use std::fs;

use loco_rs::{
    prelude::*,
    testing::request::{request_with_config, RequestConfigBuilder},
};
use m8r::{
    app::App,
    initializers::access,
    models::{repos, settings as record, tokens, tools as rows},
    terminals::Terminals,
};
use serial_test::serial;

use crate::{
    dotfiles::{settle, tool, Origin},
    support::{location, queue, share_path, sign_in, signed_in, start, token, Sandbox},
};

const TABS: &str = r#"<nav class="tabs" aria-label="Settings">"#;

/// A page as one line of words, whatever way its template is laid out.
fn words(page: &str) -> String {
    page.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[tokio::test]
#[serial]
async fn the_tools_page_shows_the_dotfiles_and_each_tool_and_changes_nothing_here() {
    signed_in(|request, ctx| async move {
        let db = &ctx.db;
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
        // With no dotfiles repo, and no tools of m8r's own, there's nothing to show, and
        // nothing is wrong.
        for shown in [
            "The settings name no dotfiles repo, so m8r has no tools to show.",
            "m8r doesn't manage the account here",
            r#"<td colspan="5" class="muted">None.</td>"#,
            r#"<td id="schedule"><span class="muted">m8r updates nothing here</span> </td>"#,
            "<button>Check now</button>",
        ] {
            assert!(page.contains(shown), "{shown}: {page}");
        }
        let absent = [
            "Dotfiles repo</th>",
            "Update now",
            "dotfiles</a>:",
            r#"<a href="/tools/"#,
        ];
        for absent in absent {
            assert!(!page.contains(absent), "{absent}: {page}");
        }

        // A dotfiles repo that isn't cloned. That's no error where the account is yours.
        let sandbox = Sandbox::new("requests-tools");
        let origin = Origin::new(&sandbox);
        let marks = sandbox.path("marks");
        fs::create_dir_all(&marks).unwrap();
        let file = format!(
            "repos_dir = \"~/elsewhere\"\ninstall = \"./install\"\n\
             \n[[tasks]]\nname = \"update tools\"\nschedule = \"every day at 05:30\"\n\n\
             {}[[tools]]\nname = \"plain\"\n",
            tool(&marks, "alpha")
        );
        origin.commit(&[("m8r.toml", &file)]);
        let repos_dir = sandbox.path("git");
        let source = origin.bare.to_string_lossy().into_owned();
        settle(db, &source, &repos_dir).await;
        let page = words(&request.get("/tools").await.text());
        assert!(page.contains(&source), "{page}");
        assert!(page.contains(r#"<small id="not-cloned">not cloned yet</small>"#), "{page}");
        assert!(page.contains("None yet: the dotfiles repo isn't cloned."), "{page}");
        assert!(!page.contains("dotfiles</a>:"), "{page}");
        // m8r doesn't know what the file says until the checkout is there.
        assert!(!page.contains(r#"<th scope="row">Install</th>"#), "{page}");
        assert!(!repos_dir.exists());

        // You cloned it. The page shows the checkout, what the file says for m8r, and each
        // tool as it is now. It offers no command to run.
        fs::create_dir_all(&repos_dir).unwrap();
        origin.git(&repos_dir, &["clone", "--quiet", &source, "dotfiles"]);
        let page = words(&request.get("/tools").await.text());
        let checkout = repos_dir.join("dotfiles");
        for shown in [
            &*format!(r#"<span class="mono address">{}</span>"#, checkout.display()),
            r#"<small id="commit">at "#,
            "Change the dotfiles",
            r#"<th scope="row">Repos dir</th> <td class="mono">~/elsewhere</td>"#,
            "<code>./install</code>",
            // The file's tasks by name. Their schedules are on the Tasks page.
            r#"<td id="file-tasks"><div>update tools</div></td>"#,
            r#"<td id="tools_updated_at"><span class="muted">never</span></td>"#,
            r#"<td class="mono"><a href="/tools/alpha">alpha</a></td>"#,
            r#"<td data-label="Version"><span class="status failed">not installed</span></td>"#,
            // A tool with a name and no command: m8r can't ask it anything, and says why.
            r#"<td class="mono"><a href="/tools/plain">plain</a></td> <td data-label="Version"><span class="muted">no version command</span></td> <td data-label="Status"><span class="muted">no status command</span></td>"#,
            // One that isn't installed has no login to ask about.
            r#"<span class="status failed">not installed</span></td> <td data-label="Status"><span class="muted">not asked</span></td>"#,
            r#"<strong><a href="/tools/alpha">tool alpha</a>:</strong> It isn&#39;t installed"#,
            "<button>Check now</button>",
            "The last update</h2> <p class=\"muted\">None yet.</p>",
        ] {
            assert!(page.contains(shown), "{shown}: {page}");
        }
        for absent in ["Update now", "/tools/alpha/", "<button>Install", "<button>Sign in"] {
            assert!(!page.contains(absent), "{absent}: {page}");
        }
        // The file's repos dir wins only where m8r applies it, so the record keeps its own.
        assert_eq!(
            record::Model::get(db).await.unwrap().repos_dir,
            repos_dir.to_string_lossy()
        );
        let settings = words(&request.get("/settings").await.text());
        assert!(settings.contains("It clones nothing here."), "{settings}");
        assert!(settings.contains(r#"see <a href="/tools">Tools</a>"#), "{settings}");
        assert!(!settings.contains("repos-dir-from-file"), "{settings}");

        // You installed the tool and signed it in. The page asks again only after a while,
        // and "Check now" asks at once.
        fs::write(marks.join("alpha"), "").unwrap();
        fs::write(marks.join("alpha.signed"), "").unwrap();
        let page = words(&request.get("/tools").await.text());
        assert!(page.contains("not installed"), "{page}");
        let res = request.post("/tools/check").await;
        assert_eq!((res.status_code().as_u16(), &*location(&res)), (303, "/tools"));
        let page = words(&request.get("/tools").await.text());
        assert!(page.contains(r#"<td data-label="Version">alpha 1.2.3</td>"#), "{page}");
        assert!(
            page.contains(
                r#"<details><summary><span class="status done">signed in</span></summary><pre>Signed in as dev</pre></details>"#
            ),
            "{page}"
        );
        assert!(!page.contains("tool alpha</a>:"), "{page}");

        // A `status` command that gave no answer in time says nothing of the login: the
        // page says that m8r can't tell, and that's no error.
        let no_answer = rows::Answer {
            version: "alpha 1.2.3".to_string(),
            installed: Some(true),
            status: "gave no answer in time".to_string(),
            signed_in: None,
        };
        let now = chrono::Utc::now();
        rows::Model::answered(db, "alpha", &no_answer, now).await.unwrap();
        let page = words(&request.get("/tools").await.text());
        let cant_tell = r#"<td data-label="Status"><span class="muted">m8r can't tell</span></td>"#;
        assert!(page.contains(cant_tell), "{page}");
        assert!(!page.contains("tool alpha</a>:"), "{page}");

        // m8r runs none of the commands here, whatever asks.
        let not_here = "m8r installs and updates only where it manages its account";
        for path in ["/tools/update", "/tools/alpha/install", "/tools/alpha/login"] {
            let res = request.post(path).await;
            assert_eq!(res.status_code(), 200, "{path}");
            let page = words(&res.text());
            assert!(page.contains(&format!(r#"<div class="problem">{not_here}"#)), "{path}: {page}");
        }
        assert_eq!(request.post("/tools/alpha/version").await.status_code(), 404);
        // A tool's own page shows how it is, and offers nothing to run either.
        let res = request.get("/tools/alpha").await;
        assert_eq!(res.status_code(), 200);
        let page = words(&res.text());
        for shown in [
            r#"<h2 class="mono">alpha</h2>"#,
            r#"<th scope="row">Version</th> <td>alpha 1.2.3</td>"#,
            "m8r runs none of the tool's commands here",
        ] {
            assert!(page.contains(shown), "{shown}: {page}");
        }
        assert!(!page.contains("<button"), "{page}");
        let form = [("host", "gitlab.com"), ("token", "glpat-not-a-real-one")];
        let res = request.post("/tools/alpha/token").form(&form).await;
        assert_eq!(res.status_code(), 200);
        let page = words(&res.text());
        assert!(page.contains(&format!(r#"<div class="problem">{not_here}"#)), "{page}");
        assert!(!page.contains("glpat-not-a-real-one"), "{page}");
        assert_eq!(request.get("/tools/nothing").await.status_code(), 404);
        // Nor does it clone a repo: the Repos page offers no such button, and refuses.
        let page = request.get("/repos").await.text();
        assert!(!page.contains("Clone</button>"), "{page}");
        assert!(page.contains("Clone it first, as the account that m8r runs as."), "{page}");
        let form = [("path", "group/project"), ("url", &*source)];
        let res = request.post("/terminals/clone").form(&form).await;
        assert_eq!(res.status_code(), 200);
        let page = words(&res.text());
        assert!(page.contains("m8r clones only where it manages its account"), "{page}");
        // What was typed is still in the form.
        assert!(page.contains(r#"name="path" class="mono" value="group/project""#), "{page}");
        assert!(!repos_dir.join("group").exists());
        assert_eq!(repos::Entity::find().count(db).await.unwrap(), 0);
        assert!(Terminals::of(&ctx).unwrap().list().is_empty());
        assert_eq!(fs::read_to_string(marks.join("alpha.log")).unwrap_or_default(), "");

        // A checkout with no file: the page says so, and it's an error.
        fs::remove_file(checkout.join("m8r.toml")).unwrap();
        let page = words(&request.get("/tools").await.text());
        let no_file = r#"<div class="problem" id="dotfiles-problem">The dotfiles repo has no m8r.toml: "#;
        assert!(page.contains(no_file), "{page}");
        let alert = r#"<strong><a href="/tools">m8r.toml</a>:</strong> The dotfiles repo has no"#;
        assert!(page.contains(alert), "{page}");
        assert!(page.contains(r#"<a href="/tools/alpha">alpha</a>"#), "{page}");
        origin.git(&checkout, &["checkout", "--quiet", "m8r.toml"]);

        // The settings name another repo, whose checkout has the same name. The clone that's
        // there isn't its checkout: the page shows none, says what's there, and shows
        // nothing of that clone's file.
        let other = sandbox.path("elsewhere/dotfiles.git");
        settle(db, &other.to_string_lossy(), &repos_dir).await;
        let page = words(&request.get("/tools").await.text());
        let something_else = "Something else is at the place of the dotfiles repo&#39;s checkout: ";
        for shown in [
            &*format!(r#"<div class="problem" id="dotfiles-problem">{something_else}"#),
            &*format!(r#"<strong><a href="/tools">dotfiles</a>:</strong> {something_else}"#),
            r#"<span class="muted" id="no-checkout">none</span>"#,
        ] {
            assert!(page.contains(shown), "{shown}: {page}");
        }
        for absent in [r#"<th scope="row">Install</th>"#, "not-cloned", "~/elsewhere"] {
            assert!(!page.contains(absent), "{absent}: {page}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_tools_are_for_a_session_or_a_token_for_everything() {
    request::<App, _, _>(|request, ctx| async move {
        let db = &ctx.db;
        // No scope names the tools: their commands run as the account.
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
            "/tools/update",
            "/tools/check",
            "/tools/claude/install",
            "/tools/claude/login",
            "/tools/claude/token",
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
        assert_eq!(rows::Entity::find().count(db).await.unwrap(), 0);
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
            "/tools/update",
            "/tools/check",
            "/tools/claude/login",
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
