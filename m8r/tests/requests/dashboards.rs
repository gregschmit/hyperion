use loco_rs::testing::prelude::*;
use m8r::app::App;
use serde_json::{json, Value};
use serial_test::serial;

use crate::support::{location, signed_in, token};

#[tokio::test]
#[serial]
async fn the_home_page_opens_the_first_dashboard_and_links_to_the_others() {
    signed_in(|request, _| async move {
        let home = request.get("/").await;
        assert_eq!(home.status_code(), 200, "{}", home.text());
        assert!(home.text().contains("Create your first dashboard"));
        let bad = request.post("/dashboards").form(&[("name", "  ")]).await;
        assert!(bad.text().contains("Give the dashboard a name"));
        for name in [" Daily ", "Daily"] {
            let res = request.post("/dashboards").form(&[("name", name)]).await;
            assert_eq!(location(&res), "/dashboards/1");
        }
        let first = request.get("/").await.text();
        assert!(first.contains("Waiting for the first artifact"), "{first}");
        assert!(first.contains("{{ m8r_prompt }}"), "{first}");
        let data = json!({"name": "Top <ten>", "dashboard": "Daily", "html": "<h1>Report</h1>"});
        let res = request.post("/api/artifacts").json(&data).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        assert_eq!(res.json::<Value>()["dashboard_id"], 1);
        let remote =
            json!({"name": "Plan", "dashboard": "Next", "url": "https://example.org/plan"});
        let res = request.post("/api/artifacts").json(&remote).await;
        let next = res.json::<Value>()["dashboard_id"].as_i64().unwrap();
        let second = format!("/dashboards/{next}");
        for path in ["/", "/dashboards", "/dashboards/1"] {
            let home = request.get(path).await.text();
            assert!(home.contains("Top &lt;ten&gt;"), "{home}");
            assert!(!home.contains("<h1>Report</h1>"), "{home}");
            assert!(home.contains(&format!("href=\"{second}\"")), "{home}");
            assert!(!home.contains("example.org/plan"));
            assert!(home.contains("Open full page"));
        }
        let page = request.get(&second).await.text();
        assert!(
            page.contains(r#"<a href="https://example.org/plan""#),
            "{page}"
        );
        assert!(page.contains("Preview from example.org"));
        assert!(page.contains(r#"data-url="https://example.org/plan""#));
        assert!(!page.contains(r#"src="https://example.org/plan""#));
        assert!(page.contains(r#"sandbox="allow-scripts""#));
        assert!(!page.contains("Top &lt;ten&gt;"));
        assert_eq!(location(&request.post("/dashboards/1/remove").await), "/");
        assert!(request.get("/").await.text().contains("Open original"));
        assert_eq!(request.get("/dashboards/1").await.status_code(), 404);
        assert_eq!(
            request.get("/dashboards/1/artifacts/1").await.status_code(),
            404
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn dashboard_publishing_is_separate_from_dashboard_access() {
    request::<App, _, _>(|request, ctx| async move {
        let publisher = token(&ctx, "publisher", "artifacts").await;
        let reader = token(&ctx, "dashboard", "dashboards").await;
        let data = json!({"name": "Report", "html": "first", "dashboard": "Daily"});
        assert_eq!(
            request
                .post("/api/artifacts")
                .json(&data)
                .await
                .status_code(),
            401
        );
        assert_eq!(
            request
                .post("/api/artifacts")
                .authorization_bearer(&reader)
                .json(&data)
                .await
                .status_code(),
            403
        );
        assert_eq!(
            request
                .get("/")
                .authorization_bearer(&publisher)
                .await
                .status_code(),
            403
        );
        let created = request
            .post("/api/artifacts")
            .authorization_bearer(&publisher)
            .json(&data)
            .await;
        assert_eq!(created.status_code(), 200);
        let invalid = json!({"name": "Report", "html": "no dashboard"});
        assert_eq!(
            request
                .post("/api/artifacts")
                .authorization_bearer(&publisher)
                .json(&invalid)
                .await
                .status_code(),
            400
        );
        let page = request.get("/").authorization_bearer(&reader).await;
        assert!(page.text().contains("Report"));
        let frame = request
            .get("/dashboards/1/artifacts/1")
            .authorization_bearer(&reader)
            .await;
        assert_eq!(frame.text(), "first");
    })
    .await;
}
