//! The JSON API, as a caller with a token for everything sees it.

use loco_rs::{prelude::*, TestServer};
use m8r::{app::App, models::tasks};
use serde_json::{json, Value};
use serial_test::serial;

use crate::support::{self, queue, start, token, ISSUES, REQUESTS};

const PR_URL: &str = "https://github.com/o/r/pull/7";
const ISSUE_URL: &str = "https://github.com/o/r/issues/8";

/// Run a test as the holder of a token for everything.
async fn with_token<F, Fut>(callback: F)
where
    F: FnOnce(TestServer, AppContext, String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    request::<App, _, _>(|request, ctx| async move {
        let token = token(&ctx, "test", "all").await;
        callback(request, ctx, token).await;
    })
    .await;
}

/// The status and the body of an answer.
fn answer(res: &axum_test::TestResponse) -> (u16, Value) {
    (res.status_code().as_u16(), res.json())
}

fn bad_request(why: &str) -> (u16, Value) {
    (400, json!({ "error": "Bad Request", "description": why }))
}

fn not_found() -> (u16, Value) {
    (
        404,
        json!({ "error": "not_found", "description": "Resource was not found" }),
    )
}

#[tokio::test]
#[serial]
async fn watchlist_items_are_listed_added_changed_and_removed() {
    with_token(|request, ctx, token| async move {
        let items = "/api/watchlist_items";
        let res = request.get(items).authorization_bearer(&token).await;
        assert_eq!(answer(&res), (200, json!([])));
        let repo = support::repo(&ctx.db, "~/git/o/r", "https://github.com/o/r").await;
        let other = support::repo(&ctx.db, "~/git/g/p", "https://git.example.com/g/p").await;

        // As m8r's prompt adds one: its URL says which repo it's in, and what it is.
        let res = request
            .post(items)
            .authorization_bearer(&token)
            .json(
                &json!({ "url": PR_URL, "priority": "high", "note": "Ships on Friday",
                "action": "review" }),
            )
            .await;
        let added = json!({
            "id": 1,
            "url": PR_URL,
            "repo_id": repo.id,
            "repo": "~/git/o/r",
            "category": REQUESTS,
            "priority": "high",
            "note": "Ships on Friday",
            "action": "review",
            "title": "",
            "checked_at": null,
        });
        assert_eq!(answer(&res), (200, added.clone()));
        // The URL is all that an item needs. A category that's sent says nothing: the URL does.
        let res = request
            .post(items)
            .authorization_bearer(&token)
            .json(&json!({ "url": ISSUE_URL, "category": "Epic" }))
            .await;
        let (status, issue) = answer(&res);
        assert_eq!(status, 200);
        assert_eq!(
            (
                &issue["id"],
                &issue["category"],
                &issue["priority"],
                &issue["note"],
                &issue["action"]
            ),
            (
                &json!(2),
                &json!(ISSUES),
                &json!("medium"),
                &json!(""),
                &json!("")
            )
        );

        // What can't be saved comes back with the reason.
        for (body, why) in [
            (
                json!({ "url": "https://example.com/" }),
                "That isn't the URL of an issue or a PR/MR on GitHub or GitLab.",
            ),
            (
                json!({ "url": "https://github.com/o/unknown/issues/1" }),
                "m8r has no repo for https://github.com/o/unknown. Add that repo first: an item \
                 is in one.",
            ),
            (
                json!({ "url": ISSUE_URL, "priority": "low" }),
                "The priority is medium, high or urgent.",
            ),
            (
                json!({ "url": ISSUE_URL, "action": "review" }),
                "Only PRs/MRs can be reviewed.",
            ),
            (
                json!({ "url": PR_URL, "action": "triage" }),
                "Only issues can be triaged.",
            ),
            (
                json!({ "url": ISSUE_URL, "action": "ship" }),
                "The action must be triage, review, work or blank.",
            ),
        ] {
            let res = request
                .post(items)
                .authorization_bearer(&token)
                .json(&body)
                .await;
            assert_eq!(answer(&res), bad_request(why), "{body}");
        }

        // A supplied action must be a string. A JSON null is ambiguous on a partial update.
        for value in [json!(null), json!(true)] {
            let res = request
                .patch(&format!("{items}/1"))
                .authorization_bearer(&token)
                .json(&json!({ "action": value }))
                .await;
            assert_eq!(res.status_code(), 422);
        }

        // The same URL again changes the action without losing the developer's note.
        let res = request
            .post(items)
            .authorization_bearer(&token)
            .json(&json!({ "url": PR_URL, "action": "work" }))
            .await;
        let (_, again) = answer(&res);
        assert_eq!(
            (
                &again["id"],
                &again["priority"],
                &again["note"],
                &again["action"]
            ),
            (
                &json!(1),
                &json!("high"),
                &json!("Ships on Friday"),
                &json!("work")
            )
        );

        let res = request
            .get(items)
            .add_query_param("action", "work")
            .add_query_param("priority", "high")
            .add_query_param("q", "friday")
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), (200, json!([again])));
        let res = request
            .get(items)
            .add_query_param("action", "")
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), (200, json!([issue])));
        let res = request
            .get(items)
            .add_query_param("action", "plan")
            .authorization_bearer(&token)
            .await;
        assert_eq!(
            answer(&res),
            bad_request("The action must be triage, review, work or blank.")
        );
        let res = request
            .patch(&format!("{items}/1"))
            .authorization_bearer(&token)
            .json(&json!({ "action": "triage" }))
            .await;
        assert_eq!(answer(&res), bad_request("Only issues can be triaged."));

        // A change names only what changes, as m8r's prompt does after a review.
        let res = request
            .patch(&format!("{items}/1"))
            .authorization_bearer(&token)
            .json(&json!({ "action": "" }))
            .await;
        let (status, changed) = answer(&res);
        assert_eq!(status, 200);
        assert_eq!(
            (&changed["action"], &changed["category"], &changed["url"]),
            (&json!(""), &json!(REQUESTS), &json!(PR_URL))
        );
        let res = request
            .patch(&format!("{items}/1"))
            .authorization_bearer(&token)
            .json(&json!({ "priority": "low" }))
            .await;
        assert_eq!(
            answer(&res),
            bad_request("The priority is medium, high or urgent.")
        );

        let res = request
            .get(&format!("{items}/1"))
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), (200, changed.clone()));
        // One category's items, one repo's, or both. The high priority PR comes first.
        let res = request
            .get(items)
            .add_query_param("category", ISSUES)
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), (200, json!([issue])));
        let res = request
            .get(items)
            .add_query_param("repo_id", repo.id)
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), (200, json!([changed, issue])));
        let res = request
            .get(items)
            .add_query_param("repo_id", other.id)
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), (200, json!([])));
        let res = request
            .get(items)
            .add_query_param("repo_id", repo.id)
            .add_query_param("category", REQUESTS)
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), (200, json!([changed])));
        let res = request
            .get(items)
            .add_query_param("category", "Epic")
            .authorization_bearer(&token)
            .await;
        assert_eq!(
            answer(&res),
            bad_request(
                "There's no category \"Epic\". The categories are: issues, pull/merge requests."
            )
        );

        let res = request
            .delete(&format!("{items}/1"))
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), (200, json!({})));
        for res in [
            request
                .delete(&format!("{items}/1"))
                .authorization_bearer(&token)
                .await,
            request
                .get(&format!("{items}/1"))
                .authorization_bearer(&token)
                .await,
            request
                .patch(&format!("{items}/1"))
                .authorization_bearer(&token)
                .json(&json!({}))
                .await,
        ] {
            assert_eq!(answer(&res), not_found());
        }
        let res = request.get(items).authorization_bearer(&token).await;
        assert_eq!(res.json::<Value>().as_array().unwrap().len(), 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn repos_are_listed_added_changed_and_removed() {
    with_token(|request, _ctx, token| async move {
        let repos = "/api/repos";
        let here = std::env::current_dir().unwrap();
        let here = here.to_string_lossy();
        let (src, tests) = (format!("{here}/src"), format!("{here}/tests"));
        let res = request.get(repos).authorization_bearer(&token).await;
        assert_eq!(answer(&res), (200, json!([])));

        // A clone that's there, and its project, however that's written.
        let res = request
            .post(repos)
            .authorization_bearer(&token)
            .json(&json!({ "path": tests, "url": "git@github.com:o/r.git" }))
            .await;
        let added = json!({ "id": 1, "path": tests, "url": "https://github.com/o/r" });
        assert_eq!(answer(&res), (200, added.clone()));
        // With no URL, the clone's origin says the project. This one is no clone, so it has
        // none.
        let res = request
            .post(repos)
            .authorization_bearer(&token)
            .json(&json!({ "path": src }))
            .await;
        assert_eq!(
            answer(&res),
            (200, json!({ "id": 2, "path": src, "url": "" }))
        );

        for (body, why) in [
            (
                json!({ "path": src }),
                format!("m8r already has that clone: {src}."),
            ),
            (
                json!({ "path": format!("{here}/no-such-clone") }),
                format!(
                    "A repo is a clone that's there, and {here}/no-such-clone isn't a directory. \
                     A path such as group/project is from the repos dir, ~/git. One that starts \
                     with / or ~ says its whole place."
                ),
            ),
            (
                json!({ "path": format!("{here}/migration"), "url": "https://github.com/O/R/" }),
                format!(
                    "https://github.com/O/R is the project of the repo {tests}, and a project \
                     has one repo."
                ),
            ),
        ] {
            let res = request
                .post(repos)
                .authorization_bearer(&token)
                .json(&body)
                .await;
            assert_eq!(answer(&res), bad_request(&why), "{body}");
        }

        // A change names only what changes. The list goes by the clones' paths.
        let res = request
            .patch(&format!("{repos}/2"))
            .authorization_bearer(&token)
            .json(&json!({ "url": "https://git.example.com/g/p" }))
            .await;
        let changed = json!({ "id": 2, "path": src, "url": "https://git.example.com/g/p" });
        assert_eq!(answer(&res), (200, changed.clone()));
        let res = request
            .get(&format!("{repos}/2"))
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), (200, changed.clone()));
        let res = request.get(repos).authorization_bearer(&token).await;
        assert_eq!(answer(&res), (200, json!([changed, added])));

        // A repo that an item is in stays.
        request
            .post("/api/watchlist_items")
            .authorization_bearer(&token)
            .json(&json!({ "url": ISSUE_URL }))
            .await;
        let res = request
            .delete(&format!("{repos}/1"))
            .authorization_bearer(&token)
            .await;
        assert_eq!(
            answer(&res),
            bad_request(&format!(
                "\"{tests}\" is in use: by 1 watchlist items and 0 tasks. Take them off it \
                 first."
            ))
        );
        request
            .delete("/api/watchlist_items/1")
            .authorization_bearer(&token)
            .await;
        let res = request
            .delete(&format!("{repos}/1"))
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), (200, json!({})));
        let res = request
            .delete(&format!("{repos}/1"))
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), not_found());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn tasks_are_listed_added_changed_run_and_removed() {
    with_token(|request, ctx, token| async move {
        let tasks = "/api/tasks";
        let here = std::env::current_dir().unwrap();
        let here = here.to_string_lossy();
        // Its repos are ones that m8r has, by their clones' paths. They and its times are
        // lists.
        let (src, tests) = (format!("{here}/src"), format!("{here}/tests"));
        let in_src = support::repo(&ctx.db, &src, "").await;
        let in_tests = support::repo(&ctx.db, &tests, "").await;
        let res = request
            .post(tasks)
            .authorization_bearer(&token)
            .json(
                &json!({ "name": "review", "category": REQUESTS, "max_items": 50,
                "repos": [tests, src], "schedule": ["0 6 * * 1-5", "every saturday at 10:00"],
                "command": "claude -p", "prompt": "{{ m8r_prompt }}\n\n{{ watchlist }}" }),
            )
            .await;
        let (status, added) = answer(&res);
        assert_eq!(status, 200, "{added}");
        // The times are in words, and the next one is a moment. A new task is enabled.
        let next = added["next"].as_str().unwrap().to_string();
        assert!(next.ends_with('Z') && next.len() == 20, "{next}");
        assert_eq!(
            added,
            json!({
                "id": 1,
                "name": "review",
                "category": REQUESTS,
                "action": "all",
                "max_items": 50,
                "repos": [src, tests],
                "schedule": ["every weekday at 06:00", "every saturday at 10:00"],
                "enabled": true,
                "builtin": false,
                "command": "claude -p",
                "prompt": "{{ m8r_prompt }}\n\n{{ watchlist }}",
                "next": next,
            })
        );
        let res = request.get(tasks).authorization_bearer(&token).await;
        assert_eq!(answer(&res), (200, json!([added.clone()])));
        let res = request
            .get(&format!("{tasks}/1"))
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), (200, added));

        for (body, why) in [
            (
                json!({ "name": "triage", "repos": [src], "schedule": ["every day at 6am"],
                "command": "claude -p" }),
                "error: unknown keyword 'am'\n  every day at 6am\n                ^^".to_string(),
            ),
            (
                json!({ "name": "review", "repos": [src], "schedule": ["every day at 6:00"],
                "command": "claude -p" }),
                "There's already a task \"review\".".to_string(),
            ),
            (
                json!({ "name": "triage", "repos": [here], "schedule": ["every day at 6:00"],
                "command": "claude -p" }),
                format!("\"{here}\" isn't one of m8r's repos. Add it to the repos first."),
            ),
        ] {
            let res = request
                .post(tasks)
                .authorization_bearer(&token)
                .json(&body)
                .await;
            assert_eq!(answer(&res), bad_request(&why), "{body}");
        }

        for (body, why) in [
            (
                json!({"action":"typo"}),
                "A task's action must be all, triage, review, work or blank.",
            ),
            (json!({"action": "triage"}), "Only issues can be triaged."),
            (
                json!({"action": "review", "category": "issues"}),
                "Only PRs/MRs can be reviewed.",
            ),
            (
                json!({"category": "", "action": "work"}),
                "Choose a watchlist category before filtering by action.",
            ),
        ] {
            let res = request
                .patch(&format!("{tasks}/1"))
                .authorization_bearer(&token)
                .json(&body)
                .await;
            assert_eq!(answer(&res), bad_request(why));
        }
        for action in ["review", "work", "", "all"] {
            let res = request
                .patch(&format!("{tasks}/1"))
                .authorization_bearer(&token)
                .json(&json!({"action":action, "enabled":true}))
                .await;
            assert_eq!(answer(&res).1["action"], action);
        }

        // A change names only what changes. A blank category is no items. A list of one can
        // be text, and so can a longer one, with a line for each.
        let res = request
            .patch(&format!("{tasks}/1"))
            .authorization_bearer(&token)
            .json(&json!({ "schedule": "every 12 hours", "category": "" }))
            .await;
        let (status, changed) = answer(&res);
        assert_eq!(status, 200);
        assert_eq!(
            (
                &changed["schedule"],
                &changed["category"],
                &changed["max_items"],
                &changed["command"],
                &changed["repos"]
            ),
            (
                &json!(["every 12 hours from 00:00 to 23:59"]),
                &json!(""),
                &json!(50),
                &json!("claude -p"),
                &json!([src, tests])
            )
        );
        let res = request
            .patch(&format!("{tasks}/1"))
            .authorization_bearer(&token)
            .json(&json!({ "repos": tests, "max_items": 0, "name": "evenings" }))
            .await;
        let (_, changed) = answer(&res);
        assert_eq!(
            (&changed["repos"], &changed["max_items"], &changed["name"]),
            (&json!([tests]), &json!(0), &json!("evenings"))
        );
        let res = request
            .patch(&format!("{tasks}/1"))
            .authorization_bearer(&token)
            .json(&json!({ "repos": format!("{tests}\n{src}") }))
            .await;
        assert_eq!(res.json::<Value>()["repos"], json!([src, tests]));
        // Off, it has no next time. On again, it has one.
        let switch = |enabled: bool| {
            let (request, token) = (&request, token.clone());
            async move {
                let res = request
                    .patch(&format!("{tasks}/1"))
                    .authorization_bearer(&token)
                    .json(&json!({ "enabled": enabled }))
                    .await;
                answer(&res).1
            }
        };
        let off = switch(false).await;
        assert_eq!(
            (&off["enabled"], &off["next"], &off["name"]),
            (&json!(false), &json!(null), &json!("evenings"))
        );
        let on = switch(true).await;
        assert_eq!(on["enabled"], json!(true));
        assert!(on["next"].is_string(), "{on}");
        let res = request
            .patch(&format!("{tasks}/1"))
            .authorization_bearer(&token)
            .json(&json!({ "repos": [] }))
            .await;
        assert_eq!(
            answer(&res),
            bad_request("Say which repos the task runs in.")
        );
        let res = request
            .patch(&format!("{tasks}/1"))
            .authorization_bearer(&token)
            .json(&json!({ "prompt": "{{ nope }}" }))
            .await;
        let (status, refused) = answer(&res);
        assert_eq!(status, 400);
        let why = refused["description"].as_str().unwrap();
        assert!(why.starts_with("The prompt doesn't compile."), "{why}");

        // m8r keeps a builtin task by its name: the dotfiles repo's file declares it. A
        // change of its schedule, or of whether it's enabled, is all that it takes, and
        // it stays.
        let assets = format!("{here}/assets");
        support::repo(&ctx.db, &assets, "").await;
        let declared = tasks::Declared {
            name: "nightly review".to_string(),
            repos: Some(vec![assets.clone()]),
            command: Some("cat".to_string()),
            ..tasks::Declared::default()
        };
        let problems = tasks::Model::declare(&ctx.db, &[declared]).await;
        assert_eq!(problems.unwrap(), Vec::<String>::new());
        let kept = tasks::Entity::find().filter(tasks::Column::Name.eq("nightly review"));
        let kept = kept.one(&ctx.db).await.unwrap().unwrap();
        let kept_path = format!("{tasks}/{}", kept.id);
        let res = request.get(&kept_path).authorization_bearer(&token).await;
        let (_, shown) = answer(&res);
        assert_eq!(
            (&shown["name"], &shown["builtin"], &shown["schedule"]),
            (&json!("nightly review"), &json!(true), &json!([]))
        );
        assert_eq!(
            (&shown["command"], &shown["repos"]),
            (&json!("cat"), &json!([assets]))
        );
        let res = request
            .patch(&kept_path)
            .authorization_bearer(&token)
            .json(&json!({ "schedule": ["every sunday at 03:00"], "enabled": false }))
            .await;
        let (status, changed) = answer(&res);
        assert_eq!(status, 200, "{changed}");
        assert_eq!(
            (
                &changed["schedule"],
                &changed["enabled"],
                &changed["builtin"]
            ),
            (
                &json!(["every sunday at 03:00"]),
                &json!(false),
                &json!(true)
            )
        );
        let builtin = "\"nightly review\" is a builtin task: the dotfiles repo's m8r.toml \
                       declares it, and m8r keeps it by its name. Only its schedule, and \
                       whether it's enabled, change here.";
        for change in [
            json!({ "name": "nightly" }),
            json!({ "command": "apt upgrade" }),
            json!({ "max_items": 3 }),
            json!({ "schedule": [], "prompt": "Do more." }),
        ] {
            let res = request
                .patch(&kept_path)
                .authorization_bearer(&token)
                .json(&change)
                .await;
            assert_eq!(answer(&res), bad_request(builtin), "{change}");
        }
        let res = request
            .delete(&kept_path)
            .authorization_bearer(&token)
            .await;
        let stays = "\"nightly review\" is a builtin task, and m8r keeps it. Take it out of \
                     m8r.toml first, or turn it off to stop it.";
        assert_eq!(answer(&res), bad_request(stays));
        let (kept, _) = tasks::Model::find(&ctx.db, kept.id).await.unwrap();
        assert_eq!(kept.schedule, "every sunday at 03:00");
        // "Run", with nothing more: the answer is the runs that wait, one for each repo, and
        // again the same ones.
        let res = request
            .post(&format!("{tasks}/1/run"))
            .authorization_bearer(&token)
            .await;
        let (status, runs) = answer(&res);
        assert_eq!(status, 200);
        let queued: Vec<_> = runs
            .as_array()
            .unwrap()
            .iter()
            .map(|run| {
                (
                    &run["id"],
                    &run["task_id"],
                    &run["name"],
                    &run["repo_id"],
                    &run["repo"],
                    &run["status"],
                    &run["command"],
                )
            })
            .collect();
        let (one, name) = (json!(1), json!("evenings"));
        let (queued_status, command) = (json!("queued"), json!("claude -p"));
        assert_eq!(
            queued,
            [
                (
                    &json!(1),
                    &one,
                    &name,
                    &json!(in_src.id),
                    &json!(src),
                    &queued_status,
                    &command
                ),
                (
                    &json!(2),
                    &one,
                    &name,
                    &json!(in_tests.id),
                    &json!(tests),
                    &queued_status,
                    &command
                ),
            ]
        );
        let res = request
            .post(&format!("{tasks}/1/run"))
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), (200, runs));

        // A repo that a task runs in stays.
        let res = request
            .delete(&format!("/api/repos/{}", in_src.id))
            .authorization_bearer(&token)
            .await;
        assert_eq!(
            answer(&res),
            bad_request(&format!(
                "\"{src}\" is in use: by 0 watchlist items and 1 tasks. Take them off it \
                 first."
            ))
        );

        // One of its runs starts, and the other waits.
        let first = m8r::models::runs::Model::find(&ctx.db, 1).await.unwrap();
        start(&ctx.db, first, "The input.").await;
        let res = request
            .delete(&format!("{tasks}/1"))
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), (200, json!({})));
        let res = request
            .post(&format!("{tasks}/1/run"))
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), not_found());
        // The run that had started stays in the history, with no task. The one that waited
        // went with its task.
        let res = request
            .get("/api/runs/1")
            .authorization_bearer(&token)
            .await;
        let (status, kept) = answer(&res);
        assert_eq!(
            (status, &kept["status"], &kept["task_id"]),
            (200, &json!("running"), &json!(null))
        );
        let res = request
            .get("/api/runs/2")
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), not_found());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_task_with_no_times_runs_when_the_api_asks() {
    with_token(|request, ctx, token| async move {
        let here = std::env::current_dir().unwrap();
        let repo = support::repo(&ctx.db, &here.to_string_lossy(), "").await;
        // A task needs no `when`. Without one it's on, and it has no next time.
        let res = request
            .post("/api/tasks")
            .authorization_bearer(&token)
            .json(&json!({ "name": "deploy", "repos": [repo.path], "command": "cat" }))
            .await;
        let (status, added) = answer(&res);
        assert_eq!(status, 200, "{added}");
        assert_eq!(
            (&added["schedule"], &added["next"], &added["enabled"]),
            (&json!([]), &json!(null), &json!(true))
        );

        // It runs when it's asked to.
        let res = request
            .post("/api/tasks/1/run")
            .authorization_bearer(&token)
            .await;
        let (status, runs) = answer(&res);
        assert_eq!(status, 200, "{runs}");
        assert_eq!(
            (&runs[0]["task_id"], &runs[0]["name"], &runs[0]["status"]),
            (&json!(1), &json!("deploy"), &json!("queued"))
        );

        // It can get times, and lose them again.
        for (when, has_next) in [(json!(["every day at 9:00"]), true), (json!([]), false)] {
            let res = request
                .patch("/api/tasks/1")
                .authorization_bearer(&token)
                .json(&json!({ "schedule": when }))
                .await;
            let (status, changed) = answer(&res);
            assert_eq!(status, 200, "{changed}");
            assert_eq!(changed["next"].is_string(), has_next, "{changed}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_tasks_run_takes_a_prompt_of_its_own_and_a_choice_of_repos() {
    with_token(|request, ctx, token| async move {
        let here = std::env::current_dir().unwrap();
        let here = here.to_string_lossy();
        let (src, tests) = (format!("{here}/src"), format!("{here}/tests"));
        support::unchecked(&ctx.db, "ad hoc", &format!("{src}\n{tests}"), "cat").await;
        // Ask for the task's runs, with a body or with none. The answer's status, and of
        // each run its id, the path of its repo and its own prompt. Or why there are none.
        let run = |body: Option<Value>| {
            let (request, token) = (&request, token.clone());
            async move {
                let asked = request
                    .post("/api/tasks/1/run")
                    .authorization_bearer(&token);
                let res = match body {
                    Some(body) => asked.json(&body).await,
                    None => asked.await,
                };
                let (status, answer) = answer(&res);
                let Some(runs) = answer.as_array() else {
                    return (status, answer["description"].clone());
                };
                let runs: Vec<_> = runs
                    .iter()
                    .map(|run| json!([run["id"], run["repo"], run["prompt"], run["status"]]))
                    .collect();
                (status, json!(runs))
            }
        };

        // Nothing more: a run in each repo, with no prompt of its own. An empty body says
        // the same, and so does one whose `repos` is null, so it's those runs again.
        let blank = json!([[1, src, "", "queued"], [2, tests, "", "queued"]]);
        assert_eq!(run(None).await, (200, blank.clone()));
        assert_eq!(run(Some(json!({}))).await, (200, blank.clone()));
        assert_eq!(run(Some(json!({ "repos": null }))).await, (200, blank));

        // A prompt is the runs' own. They wait behind the others.
        let fix = "Fix the flaky test.\nThen say why it was flaky.";
        let asked = json!([[3, src, fix, "queued"], [4, tests, fix, "queued"]]);
        assert_eq!(
            run(Some(json!({ "prompt": fix }))).await,
            (200, asked.clone())
        );
        // The same prompt again, while they wait, is a retry: the answer is those runs. The
        // blank lines before a prompt and the space after it don't count.
        let spaced = format!(" \n{fix}\n\n");
        assert_eq!(run(Some(json!({ "prompt": spaced }))).await, (200, asked));
        // Another prompt is another run. `repos` chooses where: a list, or text.
        assert_eq!(
            run(Some(
                json!({ "prompt": "Update the changelog.", "repos": [tests] })
            ))
            .await,
            (200, json!([[5, tests, "Update the changelog.", "queued"]]))
        );
        assert_eq!(
            run(Some(json!({ "repos": src }))).await,
            (200, json!([[1, src, "", "queued"]]))
        );

        // A choice of no repo, or of one that isn't the task's, queues nothing.
        assert_eq!(
            run(Some(json!({ "prompt": "Nowhere.", "repos": [] }))).await,
            (400, json!("Choose a repo to run in."))
        );
        assert_eq!(
            run(Some(
                json!({ "prompt": "Elsewhere.", "repos": [src, here] })
            ))
            .await,
            (
                400,
                json!(format!("\"{here}\" isn't one of the task's repos."))
            )
        );
        // Neither does a body that isn't what a run takes. That's also one with a field
        // that m8r doesn't know: `repo` for `repos` would else run the task in each repo.
        let (status, _) = run(Some(json!({ "prompt": 5 }))).await;
        assert_eq!(status, 422);
        let (status, _) = run(Some(json!({ "prompt": "Deploy.", "repo": tests }))).await;
        assert_eq!(status, 422);
        // And one that's no object: a list isn't the fields in their order, and not "all".
        for body in [json!([tests]), json!([]), json!("Deploy."), json!(null)] {
            let (status, _) = run(Some(body.clone())).await;
            assert_eq!(status, 422, "{body}");
        }
        let all = m8r::models::runs::Model::recent(&ctx.db, 10).await.unwrap();
        assert_eq!(all.len(), 5);

        // One run, whole: its own prompt, and no input until it starts.
        let res = request
            .get("/api/runs/5")
            .authorization_bearer(&token)
            .await;
        let (_, whole) = answer(&res);
        assert_eq!(
            (&whole["prompt"], &whole["input"], &whole["output"]),
            (&json!("Update the changelog."), &json!(""), &json!(""))
        );
        // No task, no run.
        let res = request
            .post("/api/tasks/9/run")
            .authorization_bearer(&token)
            .json(&json!({ "prompt": fix }))
            .await;
        assert_eq!(answer(&res), not_found());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_who_covers_the_tasks_asks_for_a_run() {
    request::<App, _, _>(|request, ctx| async move {
        let task = support::unchecked(&ctx.db, "ad hoc", "/a", "cat").await;
        let waits = support::ask(&ctx.db, &task, "The first.").await;
        let running = queue(&ctx.db, "review", "/b", "cat").await;
        let running = start(&ctx.db, running, "").await;
        let body = json!({ "prompt": "Fix the flaky test." });
        let status = |bearer: Option<String>| {
            let (request, body) = (&request, body.clone());
            async move {
                let asked = request.post("/api/tasks/1/run").json(&body);
                let res = match bearer {
                    Some(bearer) => asked.authorization_bearer(bearer).await,
                    None => asked.await,
                };
                res.status_code().as_u16()
            }
        };

        // Nobody, and the tokens for other things: the runs, a run's own, a share link's.
        assert_eq!(status(None).await, 401);
        let reader = token(&ctx, "reader", "runs,repos,watchlist_items").await;
        assert_eq!(status(Some(reader)).await, 403);
        let own = m8r::initializers::access::run_token(&ctx, running.id, 60).unwrap();
        assert_eq!(status(Some(own)).await, 403);
        let share = support::share_path(&ctx, waits.id, 60);
        let share = share.split_once("token=").unwrap().1.to_string();
        assert_eq!(status(Some(share.clone())).await, 401);
        let res = request
            .post("/api/tasks/1/run")
            .add_query_param("token", &share)
            .json(&body)
            .await;
        assert_eq!(res.status_code(), 401);
        assert_eq!(
            m8r::models::runs::Model::recent(&ctx.db, 10)
                .await
                .unwrap()
                .len(),
            2
        );

        // The token for the tasks, and no other scope with it.
        let tasks = token(&ctx, "phone", "tasks").await;
        assert_eq!(status(Some(tasks)).await, 200);
        let queued = m8r::models::runs::Model::find(&ctx.db, 3).await.unwrap();
        assert_eq!(
            (queued.prompt.as_str(), queued.status.as_str()),
            ("Fix the flaky test.", "queued")
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn runs_are_listed_and_shown() {
    with_token(|request, ctx, token| async move {
        let review = support::unchecked(&ctx.db, "review", "/home/m8r/git/rxg", "claude -p").await;
        let first = support::ask(&ctx.db, &review, "Start with MR 7.").await;
        let first = start(&ctx.db, first, "The input.").await;
        let first = first
            .into_active_model()
            .finished(
                &ctx.db,
                m8r::models::runs::Status::Done,
                "What it printed.".to_string(),
                String::new(),
            )
            .await
            .unwrap();
        queue(&ctx.db, "triage", "/home/m8r/git/rxg", "claude -p").await;

        // Newest first, and no more than asked for.
        let res = request.get("/api/runs").authorization_bearer(&token).await;
        let (status, runs) = answer(&res);
        assert_eq!(status, 200);
        let ids: Vec<_> = runs
            .as_array()
            .unwrap()
            .iter()
            .map(|run| &run["id"])
            .collect();
        assert_eq!(ids, [&json!(2), &json!(1)]);
        let res = request
            .get("/api/runs")
            .add_query_param("limit", 1)
            .authorization_bearer(&token)
            .await;
        assert_eq!(res.json::<Value>().as_array().unwrap().len(), 1);

        // A list has each run's own prompt, which is blank for a run that has none. It leaves
        // out what the command got and what it printed. One run has them.
        let listed = &runs[1];
        assert_eq!(listed["prompt"], json!("Start with MR 7."));
        assert_eq!(runs[0]["prompt"], json!(""));
        assert_eq!(listed.get("input"), None);
        assert_eq!(listed.get("output"), None);
        assert_eq!(listed["status"], json!("done"));
        assert_eq!(
            (&listed["name"], &listed["repo"], &listed["command"]),
            (
                &json!("review"),
                &json!("/home/m8r/git/rxg"),
                &json!("claude -p")
            )
        );
        let res = request
            .get(&format!("/api/runs/{}", first.id))
            .authorization_bearer(&token)
            .await;
        let (status, whole) = answer(&res);
        assert_eq!(status, 200);
        assert_eq!(
            (&whole["prompt"], &whole["input"], &whole["output"]),
            (
                &json!("Start with MR 7."),
                &json!("The input."),
                &json!("What it printed.")
            )
        );
        // Its times are moments, by the names of their columns.
        for time in ["created_at", "started_at", "finished_at"] {
            assert!(whole[time].as_str().unwrap().contains('T'), "{time}");
        }

        let res = request
            .get("/api/runs/9")
            .authorization_bearer(&token)
            .await;
        assert_eq!(answer(&res), not_found());
        // The history isn't the API's to change.
        let res = request
            .delete("/api/runs/1")
            .authorization_bearer(&token)
            .await;
        assert_eq!(res.status_code(), 405);
    })
    .await;
}
