use std::fs;

use loco_rs::{boot::run_task, prelude::*, task};
use m8r::{
    app::App,
    initializers::access,
    models::{
        artifacts::{Model, Owner},
        dashboards, runs,
    },
};
use serde_json::{json, Value};
use serial_test::serial;

use crate::support::{location, queue, share_path, signed_in, start, token, Sandbox};

#[tokio::test]
#[serial]
async fn a_run_publishes_only_for_itself_and_dashboards() {
    request::<App, _, _>(|request, ctx| async move {
        let run = queue(&ctx.db, "review", "/repo", "cat").await;
        let run = start(&ctx.db, run, "").await;
        let bearer = access::run_token(&ctx, run.id, 120).unwrap();
        let post = || request.post("/api/artifacts").authorization_bearer(&bearer);
        let html = json!({"name": "Plan", "html": "<p>Private design</p>"});
        let res = post().json(&html).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let saved: Value = res.json();
        assert_eq!(saved["run_id"], run.id);
        assert!(saved["dashboard_id"].is_null());
        let path = format!("/runs/{}/artifacts/{}", run.id, saved["id"]);
        let other = json!({"name":"Plan", "html":"x", "run_id": run.id + 1});
        assert!(post().json(&other).await.status_code().is_client_error());
        let report = json!({"name": "Plan", "dashboard": "Daily", "url": "https://example.org/"});
        let saved: Value = post().json(&report).await.json();
        assert!(saved["run_id"].is_null());
        assert_eq!(saved["dashboard_id"], 1);
        for path in ["/", "/runs/1", "/dashboards/1", &path] {
            assert_eq!(
                request
                    .get(path)
                    .authorization_bearer(&bearer)
                    .await
                    .status_code(),
                403
            );
        }

        let share = share_path(&ctx, run.id, 60);
        let guest = request.get(&share).await.text();
        assert!(
            !guest.contains("Plan") && !guest.contains("iframe src"),
            "{guest}"
        );
        let query = share.split_once('?').unwrap().1;
        assert_eq!(
            request.get(&format!("{path}?{query}")).await.status_code(),
            401
        );
        let reader = token(&ctx, "reader", "runs").await;
        let page = request
            .get("/runs/1")
            .authorization_bearer(&reader)
            .await
            .text();
        assert!(!page.contains("Plan"));
        assert_eq!(
            request
                .get(&path)
                .authorization_bearer(&reader)
                .await
                .status_code(),
            404
        );
        let full = token(&ctx, "owner", "runs,artifacts").await;
        let page = request
            .get("/runs/1")
            .authorization_bearer(&full)
            .await
            .text();
        assert!(
            page.contains("Private artifacts") && page.contains(&path),
            "{page}"
        );
        assert!(!page.contains("Private design"));
        assert_eq!(
            request.get(&path).authorization_bearer(&full).await.text(),
            "<p>Private design</p>"
        );
        let finished = run
            .into_active_model()
            .finished(&ctx.db, runs::Status::Done, String::new(), String::new())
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
        assert_eq!(request.get("/runs/1/artifacts/1").await.status_code(), 404);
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
    let mut params = crate::support::schedule_params(&sandbox.repo(), "{{ m8r_prompt }}");
    params.command = "publish".into();
    let schedule = crate::support::schedule(&ctx, &params).await;
    let run = crate::support::queue_one(&ctx.db, &schedule).await;
    run_task::<App>(&ctx, Some(&"tick".to_string()), &task::Vars::default())
        .await
        .unwrap();
    let run = runs::Model::find(&ctx.db, run.id).await.unwrap();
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
