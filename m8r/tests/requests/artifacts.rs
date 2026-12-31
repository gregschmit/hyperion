use std::fs;

use loco_rs::{boot::run_task, prelude::*};
use m8r::{
    app::App,
    initializers::access,
    models::{
        agent_task_runs,
        artifacts::{Model, Owner},
        dashboards,
    },
};
use serde_json::{json, Value};
use serial_test::serial;

use crate::support::{location, queue, share_from_page, signed_in, start, token, Sandbox};

#[tokio::test]
#[serial]
async fn a_run_publishes_only_for_itself_and_dashboards() {
    request::<App, _, _>(|request, ctx| async move {
        let run = queue(&ctx.db, "review", "/repo", "cat").await;
        let run = start(&ctx.db, run, "").await;
        let bearer = access::run_token(&ctx, run.id, 120).unwrap();
        let post = || request.post("/api/artifacts").authorization_bearer(&bearer);
        let html = json!({"name": "Plan", "html": "<p>Design</p>"});
        let res = post().json(&html).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let saved: Value = res.json();
        assert_eq!(saved["agent_task_run_id"], run.id);
        assert!(saved["dashboard_id"].is_null());
        let path = format!("/agent_task_runs/{}/artifacts/{}", run.id, saved["id"]);
        let other = json!({"name":"Plan", "html":"x", "agent_task_run_id": run.id + 1});
        assert!(post().json(&other).await.status_code().is_client_error());
        let report = json!({"name": "Plan", "dashboard": "Daily", "url": "https://example.org/"});
        let saved: Value = post().json(&report).await.json();
        assert!(saved["agent_task_run_id"].is_null());
        assert_eq!(saved["dashboard_id"], 1);
        for path in ["/", "/agent_task_runs/1", "/dashboards/1", &path] {
            assert_eq!(
                request
                    .get(path)
                    .authorization_bearer(&bearer)
                    .await
                    .status_code(),
                403
            );
        }

        let reader = token(&ctx, "reader", "agent_task_runs").await;
        let page = request
            .get("/agent_task_runs/1")
            .authorization_bearer(&reader)
            .await
            .text();
        assert!(!page.contains("Plan"));
        assert!(!page.contains("Share link") && !page.contains("?token="));
        assert_eq!(
            request
                .get(&path)
                .authorization_bearer(&reader)
                .await
                .status_code(),
            404
        );
        let full = token(&ctx, "owner", "agent_task_runs,artifacts").await;
        let page = request
            .get("/agent_task_runs/1")
            .authorization_bearer(&full)
            .await
            .text();
        assert!(
            page.contains("<h2>Artifacts</h2>") && page.contains(&path),
            "{page}"
        );
        assert!(!page.contains("<p>Design</p>"));
        assert_eq!(
            request.get(&path).authorization_bearer(&full).await.text(),
            "<p>Design</p>"
        );
        let finished = run
            .into_active_model()
            .finished(
                &ctx.db,
                agent_task_runs::Status::Done,
                String::new(),
                String::new(),
            )
            .await
            .unwrap();
        assert_eq!(post().json(&html).await.status_code(), 401);
        assert_eq!(
            Model::list(&ctx.db, Owner::Run(finished.id))
                .await
                .unwrap()
                .len(),
            1
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_share_link_includes_only_its_runs_artifacts_and_allows_no_changes() {
    request::<App, _, _>(|request, ctx| async move {
        let run = queue(&ctx.db, "review", "/repo", "cat").await;
        let run = start(&ctx.db, run, "Review this").await;
        let other = queue(&ctx.db, "other", "/elsewhere", "cat").await;
        let other = start(&ctx.db, other, "").await;

        // Copy the link from Share before the agent has published anything.
        let full = token(&ctx, "owner", "agent_task_runs,artifacts").await;
        let page = request
            .get("/agent_task_runs/1")
            .authorization_bearer(&full)
            .await
            .text();
        assert!(page.contains("all artifacts attached to this run"));
        let link = share_from_page(&ctx, &page);
        let query = link.split_once('?').unwrap().1;
        let live = request.get(link).await.text();
        assert!(live.contains(r#"<div id="run-artifacts">"#));
        assert!(live.contains("'run-error', 'output', 'run-artifacts'"));

        let publish = |id| {
            let bearer = access::run_token(&ctx, id, 120).unwrap();
            request.post("/api/artifacts").authorization_bearer(&bearer)
        };
        let design = json!({"name": "Design", "html": "<p>Diagram</p>"});
        let saved = publish(run.id).json(&design).await.json::<Value>();
        let path = format!("/agent_task_runs/1/artifacts/{}", saved["id"]);
        let hosted = json!({"name": "Demo", "url": "https://example.org/demo"});
        assert_eq!(publish(run.id).json(&hosted).await.status_code(), 200);
        let daily = json!({"dashboard": "Daily", "name": "Stats", "html": "Dashboard only"});
        let board = publish(run.id).json(&daily).await.json::<Value>();
        let unrelated = json!({"name": "Another report", "html": "Another run"});
        let second = publish(other.id).json(&unrelated).await.json::<Value>();
        run.into_active_model()
            .finished(
                &ctx.db,
                agent_task_runs::Status::Done,
                "Reviewed".into(),
                String::new(),
            )
            .await
            .unwrap();

        let guest = request.get(link).await.text();
        assert!(guest.contains("Reviewed") && guest.contains("Review this"));
        assert!(guest.contains(r#"<div id="run-artifacts">"#));
        assert!(guest.contains("<h3>Design</h3>") && guest.contains("<h3>Demo</h3>"));
        assert!(!guest.contains("<form") && !guest.contains("/remove"));
        assert!(!guest.contains("Stats") && !guest.contains("Another report"));
        assert!(guest.contains(r#"href="https://example.org/demo""#));
        assert!(guest.contains(r#"data-url="https://example.org/demo""#));
        let document = format!("{path}?{query}");
        assert!(guest.contains(&format!(r#"iframe src="{document}""#)));
        assert!(guest.contains(&format!(r#"href="{document}""#)));
        let response = request.get(&document).await;
        assert_eq!(response.text(), "<p>Diagram</p>");
        assert_eq!(response.header("cache-control"), "no-store");
        assert_eq!(response.header("referrer-policy"), "no-referrer");
        assert!(response
            .header("content-security-policy")
            .to_str()
            .unwrap()
            .contains("sandbox"));

        // The same link cannot read another owner's content, even under this run's path.
        for id in [&second["id"], &board["id"]] {
            let wrong = format!("/agent_task_runs/1/artifacts/{id}?{query}");
            assert_eq!(request.get(&wrong).await.status_code(), 404);
        }
        for wrong in [
            path.clone(),
            format!("/agent_task_runs/2/artifacts/{}?{query}", second["id"]),
            format!("/dashboards/1/artifacts/{}?{query}", board["id"]),
            format!("{path}/remove?{query}"),
        ] {
            assert_eq!(request.get(&wrong).await.status_code(), 401);
        }
        let remove = format!("{path}/remove?{query}");
        assert_eq!(request.post(&remove).await.status_code(), 401);
        assert_eq!(request.get(&document).await.status_code(), 200);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_page_is_sandboxed_even_when_opened_directly() {
    signed_in(|request, _| async move {
        let content = "<script>alert(1)</script><b>Report</b>";
        let mut data = json!({"dashboard": "Daily", "name": "Example", "html": content});
        let post = || request.post("/api/artifacts");
        let saved: Value = post().json(&data).await.json();
        let page = request.get("/").await.text();
        assert!(!page.contains(content));
        assert!(page.contains(r#"sandbox="allow-popups allow-popups-to-escape-sandbox""#));
        let path = format!("/dashboards/1/artifacts/{}", saved["id"]);
        let res = request.get(&path).await;
        assert_eq!(res.text(), content);
        let csp = res.header("content-security-policy");
        let policy = csp.to_str().unwrap();
        assert!(policy.starts_with(
            "sandbox allow-popups allow-popups-to-escape-sandbox; default-src 'none';"
        ));
        assert!(policy.contains("img-src data:"));
        assert!(!policy.contains("allow-scripts") && !policy.contains("allow-same-origin"));
        assert_eq!(res.header("referrer-policy"), "no-referrer");
        assert_eq!(res.header("cache-control"), "no-store");
        assert_eq!(
            request
                .get("/agent_task_runs/1/artifacts/1")
                .await
                .status_code(),
            404
        );
        assert_eq!(
            request
                .post("/dashboards/2/artifacts/1/remove")
                .await
                .status_code(),
            404
        );
        data["html"] = json!("Replaced");
        assert_eq!(post().json(&data).await.json::<Value>()["id"], saved["id"]);
        assert_eq!(request.get(&path).await.text(), "Replaced");
        let gone = request.post(&format!("{path}/remove")).await;
        assert_eq!(location(&gone), "/dashboards/1");
        assert_eq!(request.get(&path).await.status_code(), 404);
        // Larger than the usual body limit, smaller than an artifact's.
        data["html"] = json!("x".repeat(3 * 1024 * 1024));
        assert_eq!(post().json(&data).await.status_code(), 200);
        data["html"] = json!("x".repeat(8 * 1024 * 1024));
        assert_eq!(post().json(&data).await.status_code(), 413);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_run_can_publish_the_examples_from_its_prompt() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("artifact-agent");
    sandbox.serve(boot.router.clone().unwrap());
    sandbox.tool(
        "publish",
        r#"
set -eu
cat >prompt
echo '<p>For this run only</p>' >design.html
mkdir -p report/img
echo '<link rel="stylesheet" href="style.css"><h1>Daily</h1>
<a href="https://example.org/1">Review</a>
<img alt="A &amp; B" src="./img/plot.svg"/>' >report/index.html
echo 'h1 { color: blue }' >report/style.css
echo '<svg xmlns="http://www.w3.org/2000/svg"></svg>' >report/img/plot.svg
grep '^    "$M8R_ARTIFACT"' prompt | sh -e
"$M8R_ARTIFACT" 'Link' 'https://example.org/board' --dashboard 'Daily'
ln -s ../design.html report/escape.svg
echo '<img src="escape.svg">' >report/index.html
if "$M8R_ARTIFACT" 'Outside' report/; then exit 2; fi
"#,
    );
    let ctx = sandbox.context(&boot.app_context, "publish");
    let params = crate::support::task_params(&sandbox.repo(), "{{ m8r_prompt }}");
    let task = crate::support::task(&ctx, &params).await;
    let run = crate::support::queue_one(&ctx.db, &task).await;
    // Loco's command-line task, by its path: `task` alone is one of m8r's here.
    run_task::<App>(
        &ctx,
        Some(&"tick".to_string()),
        &loco_rs::task::Vars::default(),
    )
    .await
    .unwrap();
    let run = agent_task_runs::Model::find(&ctx.db, run.id).await.unwrap();
    assert_eq!(run.status, "done", "{}", run.output);
    let private = Owner::Run(run.id);
    let design = Model::list(&ctx.db, private).await.unwrap();
    assert_eq!(design.len(), 1, "{}", run.output);
    assert_eq!(design[0].name, "Design");
    assert_eq!(
        Model::find(&ctx.db, private, design[0].id)
            .await
            .unwrap()
            .html,
        fs::read_to_string(sandbox.repo().join("design.html")).unwrap()
    );
    let boards = dashboards::Model::list(&ctx.db).await.unwrap();
    assert_eq!(boards.len(), 1);
    assert_eq!(boards[0].name, "Daily");
    let daily = Owner::Dashboard(boards[0].id);
    let reports = Model::list(&ctx.db, daily).await.unwrap();
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[1].url, "https://example.org/board");
    let html = Model::find(&ctx.db, daily, reports[0].id)
        .await
        .unwrap()
        .html;
    assert!(html.contains("data:image/svg+xml;base64,"), "{html}");
    assert!(html.contains("data:text/css;base64,") && html.contains("A &amp; B"));
    assert!(html.contains(r#"target="_blank" rel="noopener noreferrer">Review</a>"#));
}
