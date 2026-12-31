//! Agents, as the pages and the API have them: a tool with its model, its effort and a
//! prompt of its own.

use loco_rs::prelude::*;
use m8r::models::{agent_tasks, agents};
use serde_json::{json, Value};
use serial_test::serial;

use crate::support::{self, location, signed_in, token};

/// The line of an agent that's `claude` with the model `opus` and the effort `high`.
const OPUS_HIGH: &str = "claude -p --dangerously-skip-permissions --model opus --effort high \
                         --output-format stream-json --verbose --include-partial-messages";

/// What an agent's form sends.
fn sent<'a>(name: &'a str, tool: &'a str, model: &'a str) -> [(&'a str, &'a str); 5] {
    [
        ("name", name),
        ("tool", tool),
        ("model", model),
        ("effort", "high"),
        ("prompt", "{{ m8r_prompt }}\nAnswer briefly."),
    ]
}

/// The agents in the order of their ids: each one's name, and whether it's the default.
async fn defaults(db: &DatabaseConnection) -> Vec<(String, bool)> {
    let all = agents::Entity::find()
        .order_by_asc(agents::Column::Id)
        .all(db)
        .await
        .unwrap();
    all.into_iter()
        .map(|agent| (agent.name, agent.default))
        .collect()
}

#[tokio::test]
#[serial]
async fn agents_are_added_changed_and_removed() {
    signed_in(|request, ctx| async move {
        let db = &ctx.db;
        let page = request.get("/agents").await.text();
        assert!(page.contains("<title>Agents · m8r</title>"), "{page}");
        assert!(
            page.contains(r#"colspan="6" class="muted">No agents yet."#),
            "{page}"
        );

        // A new agent's form: each tool that m8r can start, the first of them chosen, and
        // m8r's part for its prompt. It has no box that starts a session: the agent isn't
        // saved.
        let page = request.get("/agents/new").await.text();
        for part in [
            "<h1>New agent</h1>",
            r#"<form method="post" action="/agents">"#,
            // A field goes by the name of its column.
            r#"<label for="name">Name "#,
            r#"<label for="tool">Tool "#,
            r#"<label for="model">Model "#,
            r#"<label for="effort">Effort "#,
            r#"<label for="default">Default "#,
            r#"<label for="prompt">Prompt "#,
            r#"<option value="claude" selected>claude</option>"#,
            r#"<option value="codex">codex</option>"#,
            r#"<option value="agy">agy</option>"#,
            r#"<option value="opencode">opencode</option>"#,
            r#"<option value="" selected>the tool's own</option>"#,
            r#"<option value="xhigh">xhigh</option>"#,
            "{{ m8r_prompt }}\n</textarea>",
        ] {
            assert!(page.contains(part), "{part}: {page}");
        }
        assert!(!page.contains(r#"<form class="start""#), "{page}");
        assert!(!page.contains("/remove"), "{page}");

        // What m8r can't save comes back with why, and with what was typed.
        for (name, tool, model, why) in [
            ("", "claude", "opus", "Give the agent a name."),
            (
                "opus high",
                "vim",
                "opus",
                "An agent&#39;s tool is one of: claude, codex, agy, opencode.",
            ),
            (
                "opus high",
                "claude",
                "opus; rm -rf",
                "An agent&#39;s model is one word, as its tool names it.",
            ),
        ] {
            let res = request.post("/agents").form(&sent(name, tool, model)).await;
            assert_eq!(res.status_code(), 200, "{why}");
            let page = res.text();
            assert!(page.contains(why), "{why}: {page}");
            assert!(page.contains("Answer briefly.</textarea>"), "{page}");
        }
        assert!(defaults(db).await.is_empty());

        // The first agent is the default one, whatever its form said.
        let res = request
            .post("/agents")
            .form(&sent("opus high", "claude", "opus"))
            .await;
        assert_eq!(location(&res), "/agents/1");
        assert_eq!(defaults(db).await, [("opus high".to_string(), true)]);

        // Its page starts with a box for a prompt, which starts a session with it. Then its
        // fields, the line that m8r starts it with, and its prompt as a session gets it.
        let page = request.get("/agents/1").await.text();
        let (start, fields) = (
            page.find(r#"<form class="start" method="post" action="/agent_sessions">"#),
            page.find(r#"<form method="post" action="/agents/1">"#),
        );
        assert!(start.is_some() && start < fields, "{page}");
        for part in [
            "<title>opus high · m8r</title>",
            "<h1>opus high</h1>",
            r#"<input type="hidden" name="agent_id" value="1">"#,
            r#"placeholder="Ask opus high something."#,
            r#"<p><a href="/agent_sessions?agent_id=1">Sessions</a></p>"#,
            r#"value="opus high""#,
            r#"<option value="high" selected>high</option>"#,
            r#"name="default" value="true" checked>"#,
            &*format!("<pre>{OPUS_HIGH}</pre>"),
            "(What you type comes here.)</pre>",
            r#"<form method="post" action="/agents/1/remove""#,
        ] {
            assert!(page.contains(part), "{part}: {page}");
        }
        // The compiled prompt starts with m8r's part, as a session has it.
        let compiled = page.split_once("<h2>Compiled</h2>").unwrap().1;
        assert!(
            compiled.contains("<pre>You are running in m8r"),
            "{compiled}"
        );
        assert!(
            compiled.contains("Answer briefly.\n\n(What you type"),
            "{compiled}"
        );
        // With no repo, the box asks for none.
        assert!(!page.contains(r#"name="repo_id""#), "{page}");

        // One agent is the default: a second one that says so takes it.
        let mut second = sent("codex", "codex", "").to_vec();
        second.push(("default", "true"));
        let res = request.post("/agents").form(&second).await;
        assert_eq!(location(&res), "/agents/2");
        assert_eq!(
            defaults(db).await,
            [
                ("opus high".to_string(), false),
                ("codex".to_string(), true)
            ]
        );
        let page = request.get("/agents/2").await.text();
        assert!(
            page.contains(
                "<pre>codex exec --dangerously-bypass-approvals-and-sandbox \
                 --skip-git-repo-check --json --effort high -</pre>"
            ),
            "{page}"
        );
        // A form with the box clear leaves the default where it is.
        let res = request
            .post("/agents/2")
            .form(&sent("codex", "codex", "gpt-5"))
            .await;
        assert_eq!(location(&res), "/agents/2");
        let codex = agents::Model::find(db, 2).await.unwrap();
        assert_eq!((codex.model.as_str(), codex.default), ("gpt-5", true));
        // Two agents don't have one name.
        let res = request
            .post("/agents/2")
            .form(&sent("opus high", "codex", "gpt-5"))
            .await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(page.contains("already an agent"), "{page}");
        assert_eq!(agents::Model::find(db, 2).await.unwrap().name, "codex");

        // The list: each agent with its tool, its model and its effort, the default one
        // marked, and the tasks that it's the agent of. An agent's sessions are a link from
        // here, and no page of the menu lists them.
        let nightly = agent_tasks::Params {
            name: "nightly review".to_string(),
            agent_id: 1,
            ..support::task_params(&std::env::current_dir().unwrap(), "Hello.")
        };
        support::task(&ctx, &nightly).await;
        let page = request.get("/agents").await.text();
        let rows: Vec<&str> = page.split("<tr>").skip(2).collect();
        assert_eq!(rows.len(), 2, "{page}");
        // The default one is first.
        for part in [
            r#"<a href="/agents/2">codex</a> <small>default</small></td>"#,
            r#"<td data-label="Model">gpt-5</td>"#,
            r#"<td data-label="Tasks"><span class="muted">none</span></td>"#,
        ] {
            assert!(rows[0].contains(part), "{part}: {}", rows[0]);
        }
        for part in [
            r#"<a href="/agents/1">opus high</a></td>"#,
            r#"<td data-label="Tool">claude</td>"#,
            r#"<td data-label="Model">opus</td>"#,
            r#"<td data-label="Effort">high</td>"#,
            r#"<td data-label="Tasks"><div>nightly review</div></td>"#,
            r#"<form method="get" action="/agent_sessions"><input type="hidden" name="agent_id" value="1"><button>Sessions</button></form>"#,
            r#"<form method="get" action="/agents/1"><button>Edit</button></form>"#,
        ] {
            assert!(rows[1].contains(part), "{part}: {}", rows[1]);
        }

        // An agent that a task has stays, and its page says which task.
        let res = request.post("/agents/1/remove").await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(
            page.contains(
                "is in use: by &quot;nightly review&quot;. Give that task another agent first."
            ),
            "{page}"
        );
        // One that no task has goes. It was the default, so the oldest of the rest is now.
        let res = request.post("/agents/2/remove").await;
        assert_eq!(location(&res), "/agents");
        assert_eq!(defaults(db).await, [("opus high".to_string(), true)]);

        for (path, post) in [
            ("/agents/9", false),
            ("/agent_sessions?agent_id=9", false),
            ("/agents/9", true),
            ("/agents/9/remove", true),
        ] {
            let res = if post {
                request
                    .post(path)
                    .form(&sent("opus", "claude", "opus"))
                    .await
            } else {
                request.get(path).await
            };
            assert_eq!(res.status_code(), 404, "{path}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_api_keeps_the_agents() {
    signed_in(|request, ctx| async move {
        let db = &ctx.db;
        let own = token(&ctx, "agents", "agents").await;
        let other = token(&ctx, "tasks", "agent_tasks,agent_sessions").await;
        let api = "/api/agents";
        let answer = |res: &axum_test::TestResponse| -> (u16, Value) {
            (res.status_code().as_u16(), res.json())
        };
        let refused = |why: &str| (400, json!({ "error": "Bad Request", "description": why }));
        let post = |token: &str, body: Value| {
            let request = request.post(api).clear_cookies();
            request.authorization_bearer(token).json(&body)
        };
        let patch = |id: i64, body: Value| {
            let request = request.patch(&format!("{api}/{id}")).clear_cookies();
            request.authorization_bearer(&own).json(&body)
        };
        let get = |path: String, token: &str| {
            let request = request.get(&path).clear_cookies();
            request.authorization_bearer(token)
        };
        let delete = |id: i64| {
            let request = request.delete(&format!("{api}/{id}")).clear_cookies();
            request.authorization_bearer(&own)
        };

        // A token covers the agents by their own name.
        assert_eq!(get(api.into(), &other).await.status_code(), 403);
        let res = post(&other, json!({ "name": "opus", "tool": "claude" })).await;
        assert_eq!(res.status_code(), 403);
        assert_eq!(answer(&get(api.into(), &own).await), (200, json!([])));

        // An agent has a name and a tool that m8r knows. What's left out is blank: the
        // tool's own model and effort, and no prompt.
        for (body, why) in [
            (json!({ "tool": "claude" }), "Give the agent a name."),
            (
                json!({ "name": "opus" }),
                "An agent's tool is one of: claude, codex, agy, opencode.",
            ),
            (
                json!({ "name": "opus", "tool": "claude", "effort": "very high" }),
                "An agent's effort is one word, as its tool names it. Blank: the tool's own.",
            ),
        ] {
            assert_eq!(
                answer(&post(&own, body.clone()).await),
                refused(why),
                "{body}"
            );
        }
        let res = post(&own, json!({ "name": "opus", "tool": "claude" })).await;
        let first = json!({
            "id": 1, "name": "opus", "tool": "claude", "model": "", "effort": "",
            "prompt": "", "default": true,
        });
        assert_eq!(answer(&res), (200, first.clone()));
        let body = json!({
            "name": "agy pro", "tool": "agy", "model": "gemini-3-pro", "effort": "high",
            "prompt": "{{ m8r_prompt }}", "default": false,
        });
        let (status, second) = answer(&post(&own, body).await);
        assert_eq!(
            (status, &second["id"], &second["default"]),
            (200, &json!(2), &json!(false))
        );
        assert_eq!(
            answer(&get(format!("{api}/2"), &own).await),
            (200, second.clone())
        );
        assert_eq!(
            answer(&get(api.into(), &own).await),
            (200, json!([first, second]))
        );

        // A change says only what changes.
        let (status, changed) = answer(&patch(2, json!({ "effort": "" })).await);
        assert_eq!(
            (
                status,
                &changed["effort"],
                &changed["model"],
                &changed["name"]
            ),
            (200, &json!(""), &json!("gemini-3-pro"), &json!("agy pro"))
        );
        let res = patch(2, json!({ "name": "opus" })).await;
        assert_eq!(answer(&res), refused("There's already an agent \"opus\"."));
        let res = patch(2, json!({ "tool": "vim" })).await;
        assert_eq!(
            answer(&res),
            refused("An agent's tool is one of: claude, codex, agy, opencode.")
        );
        // The default moves to the agent that takes it, and no change takes it from one.
        let (_, changed) = answer(&patch(2, json!({ "default": true })).await);
        assert_eq!(changed["default"], json!(true));
        assert!(!agents::Model::find(db, 1).await.unwrap().default);
        let (_, changed) = answer(&patch(2, json!({ "default": false })).await);
        assert_eq!(changed["default"], json!(true));
        assert_eq!(patch(9, json!({ "name": "x" })).await.status_code(), 404);

        // An agent that a task has stays.
        let nightly = agent_tasks::Params {
            name: "nightly review".to_string(),
            agent_id: 2,
            ..support::task_params(&std::env::current_dir().unwrap(), "Hello.")
        };
        let task = support::task(&ctx, &nightly).await;
        assert_eq!(
            answer(&delete(2).await),
            refused(
                "\"agy pro\" is in use: by \"nightly review\". Give that task another agent first."
            )
        );
        let moved = agent_tasks::Changes {
            agent_id: Some(1),
            ..agent_tasks::Changes::default()
        };
        let moved = agent_tasks::Model::change(db, task.id, moved).await;
        moved.unwrap().unwrap();
        assert_eq!(answer(&delete(2).await), (200, json!({})));
        assert_eq!(get(format!("{api}/2"), &own).await.status_code(), 404);
        assert_eq!(delete(2).await.status_code(), 404);
        // The one that's left is the default again.
        assert!(agents::Model::find(db, 1).await.unwrap().default);
    })
    .await;
}
