//! The connections' page.

use loco_rs::{prelude::*, testing::request::request_with_config};
use m8r::{app::App, initializers::access, models::connections};
use serial_test::serial;

use super::oauth::{connect, keeps_cookies, list_tools, refresh, site, tools};
use crate::support::{location, queue, share_path, sign_in, signed_in, start, token};

/// The id of the connection that covers `scope`.
async fn id_of(db: &DatabaseConnection, scope: &str) -> i64 {
    let found = connections::Entity::find()
        .filter(connections::Column::Scope.eq(scope))
        .one(db)
        .await
        .unwrap();
    found.unwrap().id
}

#[tokio::test]
#[serial]
async fn the_page_lists_the_connections_and_the_owner_revokes_one() {
    signed_in(|request, ctx| async move {
        let res = request.get("/connections").await;
        assert_eq!(res.status_code(), 200);
        // Who gets in is nothing to keep, or to show in another site's frame.
        assert_eq!(res.header("cache-control"), "no-store");
        assert_eq!(
            res.header("content-security-policy"),
            "frame-ancestors 'none'"
        );
        let page = res.text();
        // The page is a tab under Settings.
        let tab = r#"<a href="/connections" aria-current="page">Connections</a>"#;
        assert!(page.contains(tab), "{page}");
        // The address that the owner gives a client.
        assert!(
            page.contains("<code>http://localhost:5150/mcp</code>"),
            "{page}"
        );
        assert!(
            page.contains(r#"<td colspan="5" class="muted">No connections.</td>"#),
            "{page}"
        );
        // The settings' tab row has the way here, so the header has none.
        let (header, _) = page.split_once("</header>").unwrap();
        assert!(!header.contains(r#"<a href="/connections""#), "{page}");

        let site = site(&ctx).await;
        let scopes = ["git_items", "repos"];
        let first = connect(&request, &site, "/first.json", &scopes).await;
        let second = connect(&request, &site, "/second.json", &["agent_task_runs"]).await;
        let page = request.get("/connections").await.text();
        // A column goes by its name.
        let head = "<th>Client name</th><th>Scope</th><th>Created at</th>\
                    <th>Last used at</th><th></th>";
        assert!(page.contains(head), "{page}");
        assert_eq!(
            page.matches(r#"<button class="danger">Revoke</button>"#)
                .count(),
            2
        );
        assert_eq!(page.matches("Example<br>").count(), 2, "{page}");
        // Under the name: the host of the client's document, and where its browser went.
        assert_eq!(
            page.matches("localhost · https://app.example.com/callback")
                .count(),
            2,
            "{page}"
        );
        // On a narrow screen a row has no head over it, so each cell says its column's name.
        let scope = r#"<td class="mono" data-label="Scope">git_items, repos</td>"#;
        assert!(page.contains(scope), "{page}");
        for label in ["Created at", "Last used at"] {
            let cell = format!(r#"<td class="nowrap" data-label="{label}">"#);
            assert_eq!(page.matches(&cell).count(), 2, "{page}");
        }
        // The newest first.
        let (runs, repos) = (
            page.find(">agent_task_runs<").unwrap(),
            page.find(", repos<").unwrap(),
        );
        assert!(runs < repos, "{page}");
        assert_eq!(
            page.matches(r#"<span class="muted">never</span>"#).count(),
            2
        );

        // A use shows.
        assert_eq!(
            tools(&request, &second.access_token).await,
            ["list_agent_task_runs", "get_agent_task_run"]
        );
        let page = request.get("/connections").await.text();
        assert_eq!(
            page.matches(r#"<span class="muted">never</span>"#).count(),
            1
        );

        // Revoke the first: its tokens stop at once, and the other connection goes on.
        let id = id_of(&ctx.db, "git_items,repos").await;
        assert!(
            page.contains(&format!(r#"action="/connections/{id}/revoke""#)),
            "{page}"
        );
        let res = request.post(&format!("/connections/{id}/revoke")).await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(location(&res), "/connections");
        assert_eq!(
            list_tools(&request, &first.access_token)
                .await
                .status_code(),
            401
        );
        let res = refresh(&request, &first.refresh_token).await;
        assert_eq!(res.json::<serde_json::Value>()["error"], "invalid_grant");
        let page = request.get("/connections").await.text();
        assert_eq!(
            page.matches(r#"<button class="danger">Revoke</button>"#)
                .count(),
            1
        );
        assert_eq!(tools(&request, &second.access_token).await.len(), 2);

        // It's gone, so there's nothing more to revoke.
        let res = request.post(&format!("/connections/{id}/revoke")).await;
        assert_eq!(res.status_code(), 404);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_page_takes_a_session_or_a_token_that_covers_everything() {
    request_with_config::<App, _, _>(keeps_cookies(), |mut request, ctx| async move {
        sign_in(&request, &ctx).await;
        request.add_header("sec-fetch-site", "same-origin");
        let site = site(&ctx).await;
        let connected = connect(&request, &site, "/client.json", &["repos"]).await;
        let id = id_of(&ctx.db, "repos").await;
        let revoke = format!("/connections/{id}/revoke");
        request.clear_cookies();
        request.clear_headers();

        assert_eq!(request.get("/connections").await.status_code(), 401);
        assert_eq!(request.post(&revoke).await.status_code(), 401);

        // Every resource that a scope can name, and still not this one.
        let named = token(
            &ctx,
            "named",
            "git_items,repos,agent_tasks,agent_task_runs,dashboards,artifacts",
        )
        .await;
        // A run's own token, while the run is in progress.
        let run = queue(&ctx.db, "triage", "/clones/o/r", "cat").await;
        let run = start(&ctx.db, run, "prompt").await;
        let run_token = access::run_token(&ctx, run.id, 60).unwrap();
        for token in [&named, &run_token, &connected.access_token] {
            let res = request
                .get("/connections")
                .authorization_bearer(token)
                .await;
            assert!([401, 403].contains(&res.status_code().as_u16()));
            assert!(!res.text().contains("Revoke"));
            let res = request.post(&revoke).authorization_bearer(token).await;
            assert!([401, 403].contains(&res.status_code().as_u16()));
        }
        let res = request
            .get("/connections")
            .authorization_bearer(&named)
            .await;
        assert_eq!(res.status_code(), 403);
        assert!(res.text().contains("The token named doesn't cover this."));
        // A guest reads one run, and this isn't it.
        let share = share_path(&ctx, run.id, 60);
        let (_, share_token) = share.split_once("?token=").unwrap();
        let res = request
            .get(&format!("/connections?token={share_token}"))
            .await;
        assert_eq!(res.status_code(), 401);
        assert_eq!(
            tools(&request, &connected.access_token).await,
            ["list_repos"]
        );

        let all = token(&ctx, "mac", "all").await;
        let res = request.get("/connections").authorization_bearer(&all).await;
        assert_eq!(res.status_code(), 200);
        assert!(res.text().contains("Revoke"));
        let res = request.post(&revoke).authorization_bearer(&all).await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(
            list_tools(&request, &connected.access_token)
                .await
                .status_code(),
            401
        );
    })
    .await;
}
