use loco_rs::prelude::*;
use m8r::{
    app::App,
    models::{
        agent_task_runs,
        artifacts::{Model, Owner, Params},
        dashboards,
    },
};
use serial_test::serial;

use crate::support::queue;

#[tokio::test]
#[serial]
async fn publishing_is_atomic_and_names_are_local_to_the_owner() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let run = queue(db, "test", "/repo", "cat").await;
    let page = |board: Option<&str>| Params {
        name: " Results ".into(),
        dashboard: board.map(str::to_string),
        html: Some("<p>Ready</p>".into()),
        url: None,
    };
    let publish = |board| Model::publish(db, Some(run.id), page(board));
    let private = publish(None).await.unwrap().unwrap();
    let first = publish(Some("Daily")).await.unwrap().unwrap();
    let other = publish(Some("Weekly")).await.unwrap().unwrap();
    let daily = first.dashboard_id.unwrap();
    assert_eq!(private.agent_task_run_id, Some(run.id));
    assert_eq!(first.agent_task_run_id, None);
    assert_eq!(private.dashboard_id, None);
    assert_ne!(other.id, first.id);
    let link = Params {
        html: None,
        url: Some("https://example.com/report".into()),
        ..page(Some("Daily"))
    };
    let refreshed = Model::publish(db, None, link).await.unwrap().unwrap();
    assert_eq!(refreshed.id, first.id);
    assert_eq!(refreshed.name, "Results");
    assert_eq!(refreshed.html, "");
    assert_eq!(refreshed.url, "https://example.com/report");
    let run_owner = Owner::Run(run.id);
    let board = Owner::Dashboard(daily);
    assert_eq!(Model::list(db, board).await.unwrap().len(), 1);
    assert!(Model::find(db, run_owner, first.id).await.is_err());
    assert!(Model::remove(db, board, private.id).await.is_err());

    dashboards::Model::remove(db, daily).await.unwrap();
    assert!(Model::list(db, board).await.unwrap().is_empty());
    assert_eq!(
        Model::find(db, run_owner, private.id).await.unwrap(),
        private
    );
    agent_task_runs::Entity::delete_by_id(run.id)
        .exec(db)
        .await
        .unwrap();
    assert!(Model::list(db, run_owner).await.unwrap().is_empty());
    assert_eq!(
        Model::list(db, Owner::Dashboard(other.dashboard_id.unwrap()))
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
#[serial]
async fn invalid_publications_leave_no_dashboard() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    for url in [
        "",
        "data:text/html,hello",
        "javascript:alert(1)",
        "http://example.org",
        "https://user:password@example.org",
        "/somewhere",
    ] {
        let params = Params {
            name: "a".into(),
            url: Some(url.into()),
            html: None,
            dashboard: Some("b".into()),
        };
        assert!(
            Model::publish(db, None, params).await.unwrap().is_err(),
            "{url}"
        );
    }
    for (name, dashboard, html, url) in [
        (" ", Some("b"), Some("a"), None),
        ("a", None, Some("a"), None),
        ("a", Some(" "), Some("a"), None),
        ("a", Some("b"), Some(" "), None),
        ("a", Some("b"), None, None),
        ("a", Some("b"), Some("a"), Some("https://example.org")),
    ] {
        let params = Params {
            name: name.into(),
            dashboard: dashboard.map(str::to_string),
            html: html.map(str::to_string),
            url: url.map(str::to_string),
        };
        assert!(Model::publish(db, None, params).await.unwrap().is_err());
    }
    assert!(dashboards::Model::list(db).await.unwrap().is_empty());
}

#[tokio::test]
#[serial]
async fn limits_prevent_new_publications_but_still_allow_refreshes() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let report = |name: u64, board: u64| Params {
        name: name.to_string(),
        dashboard: Some(board.to_string()),
        html: Some("Daily".into()),
        url: None,
    };
    let limit = m8r::models::artifacts::PER_OWNER;
    for id in 1..=limit {
        Model::publish(db, None, report(id, 1))
            .await
            .unwrap()
            .unwrap();
    }
    for id in 2..=dashboards::LIMIT {
        dashboards::Model::open(db, &id.to_string())
            .await
            .unwrap()
            .unwrap();
    }
    for invalid in [report(limit + 1, 1), report(1, dashboards::LIMIT + 1)] {
        assert!(Model::publish(db, None, invalid).await.unwrap().is_err());
    }
    assert!(dashboards::Model::open(db, "extra").await.unwrap().is_err());
    assert_eq!(
        dashboards::Entity::find().count(db).await.unwrap(),
        dashboards::LIMIT
    );
    let saved = Model::publish(db, None, report(1, 1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.id, 1);
    assert_eq!(
        Model::list(db, Owner::Dashboard(1)).await.unwrap().len() as u64,
        limit
    );
}
