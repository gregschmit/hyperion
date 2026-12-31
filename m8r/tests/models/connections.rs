use chrono::{Duration, Utc};
use loco_rs::prelude::*;
use m8r::{
    app::App,
    models::{
        connections::{
            self, is_challenge, is_resource, is_token, offered, Approval, Exchange, Model, Problem,
            Refresh, Tokens, ACCESS_LIFETIME, CODE_LIFETIME, REFRESH_LIFETIME,
        },
        oauth_clients,
    },
};
use serde_json::json;
use serial_test::serial;

/// The MCP endpoint's address in these tests.
const RESOURCE: &str = "https://m8r.example.com/mcp";
const REDIRECT_URI: &str = "https://app.example.com/callback";
/// m8r's secret in these tests, which seals the refresh tokens.
const SECRET: &str = "a secret of these tests";

/// A PKCE verifier and its challenge: the example of RFC 7636, appendix B.
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

/// One more client: m8r read its document, which is at an address of its own.
async fn client(db: &DatabaseConnection) -> oauth_clients::Model {
    let known = oauth_clients::Entity::find().all(db).await.unwrap();
    let address = format!("https://app.example.com/client-{}.json", known.len());
    let said = json!({
        "client_id": address,
        "client_name": "Example",
        "redirect_uris": [REDIRECT_URI],
    });
    let kept = oauth_clients::Model::fetched(db, &address, said.to_string().as_bytes()).await;
    kept.unwrap().unwrap()
}

/// The owner approves `scopes` of all that the client could get, and m8r gives the code.
async fn approve(
    db: &DatabaseConnection,
    client: &oauth_clients::Model,
    scopes: &[&str],
) -> String {
    let granted: Vec<String> = scopes.iter().map(ToString::to_string).collect();
    let approval = Approval {
        client,
        requested: None,
        granted: &granted,
        resource: RESOURCE,
        redirect_uri: REDIRECT_URI,
        code_challenge: CHALLENGE,
    };
    Model::approve(db, &approval).await.unwrap().unwrap()
}

/// A code as its client sends it back, for a test to change.
fn exchange<'a>(client: &'a oauth_clients::Model, code: &'a str) -> Exchange<'a> {
    Exchange {
        code,
        client_id: &client.client_id,
        code_verifier: VERIFIER,
        resource: Some(RESOURCE),
    }
}

/// A connection with its tokens: approved, and its code exchanged.
async fn connect(db: &DatabaseConnection, scopes: &[&str]) -> (oauth_clients::Model, Tokens) {
    let client = client(db).await;
    let code = approve(db, &client, scopes).await;
    let tokens = Model::exchange(db, RESOURCE, SECRET, &exchange(&client, &code)).await;
    (client, tokens.unwrap().unwrap())
}

fn refresh(refresh_token: &str) -> Refresh<'_> {
    Refresh {
        refresh_token,
        client_id: None,
        scope: None,
        resource: None,
    }
}

/// The `error` that a token request gets.
fn error(answer: ModelResult<Result<Tokens, Problem>>) -> &'static str {
    match answer.unwrap() {
        Ok(_) => "",
        Err(problem) => problem.error,
    }
}

async fn all(db: &DatabaseConnection) -> Vec<Model> {
    connections::Entity::find().all(db).await.unwrap()
}

/// The only connection there is.
async fn only(db: &DatabaseConnection) -> Model {
    let mut all = all(db).await;
    assert_eq!(all.len(), 1);
    all.remove(0)
}

#[test]
fn a_request_gets_the_scopes_that_it_names_of_those_that_m8r_has() {
    assert_eq!(offered(None), ["git_items", "repos", "agent_task_runs"]);
    assert_eq!(offered(Some("")), ["git_items", "repos", "agent_task_runs"]);
    assert_eq!(
        offered(Some("  ")),
        ["git_items", "repos", "agent_task_runs"]
    );
    // In m8r's order, whatever the client's.
    assert_eq!(
        offered(Some("agent_task_runs repos")),
        ["repos", "agent_task_runs"]
    );
    // A word that m8r doesn't have counts for nothing: a client may ask every server for it.
    assert_eq!(offered(Some("repos offline_access openid")), ["repos"]);
    assert!(offered(Some("offline_access")).is_empty());
    // A scope is a whole word, as OAuth writes it: with spaces.
    assert!(offered(Some("repos,agent_task_runs")).is_empty());
    assert!(offered(Some("repo")).is_empty());
    // What only a session or a token of m8r's own covers is no scope of a connection.
    assert!(offered(Some("agent_tasks dashboards artifacts all")).is_empty());
}

#[test]
fn a_challenge_is_a_sha256_in_base64url_and_a_resource_is_the_mcp_endpoint() {
    assert!(is_challenge(CHALLENGE));
    assert!(!is_challenge(&CHALLENGE[1..]));
    assert!(!is_challenge(&format!("{CHALLENGE}A")));
    assert!(!is_challenge(&CHALLENGE.replace('-', "+")));
    assert!(!is_challenge(""));

    assert!(is_resource(RESOURCE, RESOURCE));
    // The same address, as a client may write it.
    assert!(is_resource(RESOURCE, "https://m8r.example.com/mcp/"));
    assert!(is_resource(RESOURCE, "https://M8R.example.com/mcp"));
    assert!(is_resource(RESOURCE, "https://m8r.example.com:443/mcp"));
    for other in [
        "https://m8r.example.com",
        "https://m8r.example.com/",
        "https://m8r.example.com/mcp/x",
        "https://m8r.example.com/mcp?x=1",
        "http://m8r.example.com/mcp",
        "https://evil.example.com/mcp",
        "https://m8r.example.com.evil.example.com/mcp",
        "/mcp",
        "",
    ] {
        assert!(!is_resource(RESOURCE, other), "{other}");
    }
}

#[tokio::test]
#[serial]
async fn the_owner_can_narrow_what_a_client_asked_for_and_nothing_more() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let client = client(db).await;
    let approval = |requested, granted: &[&str]| {
        let client = client.clone();
        let granted: Vec<String> = granted.iter().map(ToString::to_string).collect();
        async move {
            let approval = Approval {
                client: &client,
                requested,
                granted: &granted,
                resource: RESOURCE,
                redirect_uri: REDIRECT_URI,
                code_challenge: CHALLENGE,
            };
            Model::approve(db, &approval).await.unwrap()
        }
    };

    // Nothing checked is no approval: Deny says that.
    let problem = approval(None, &[]).await.unwrap_err();
    assert!(problem.contains("at least one scope"), "{problem}");
    let problem = approval(Some("repos"), &["agent_task_runs"])
        .await
        .unwrap_err();
    assert!(problem.contains("at least one scope"), "{problem}");
    assert!(all(db).await.is_empty());

    let code = approval(
        Some("repos agent_task_runs"),
        &["agent_task_runs", "git_items", "agent_tasks", "all"],
    )
    .await;
    let code = code.unwrap();
    assert_eq!(code.len(), 40);
    let connection = only(db).await;
    // Only what was both asked for and checked, as a token's scope is written.
    assert_eq!(connection.scope, "agent_task_runs");
    assert_eq!(connection.resource, RESOURCE);
    assert_eq!(connection.redirect_uri, REDIRECT_URI);
    assert_eq!(connection.oauth_client_id, client.id);
    // m8r keeps the code's digest, and no token yet.
    assert_eq!(connection.code_digest.len(), 64);
    assert_ne!(connection.code_digest, code);
    assert!(!connection.is_open());
    assert_eq!(connection.access_digest, "");
    let left = connection.code_expires_at.to_utc() - Utc::now();
    assert!(left <= CODE_LIFETIME && left > CODE_LIFETIME - Duration::seconds(10));
    // It's on the list before a client opened it, for the owner to revoke.
    let listed = Model::list(db).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0.id, connection.id);

    approval(None, &["repos", "git_items"]).await.unwrap();
    let scopes: Vec<String> = all(db).await.into_iter().map(|c| c.scope).collect();
    assert_eq!(scopes, ["agent_task_runs", "git_items,repos"]);
}

#[tokio::test]
#[serial]
async fn a_code_gives_tokens_that_m8r_keeps_as_digests() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let (client, tokens) = connect(db, &["git_items", "agent_task_runs"]).await;

    // Each kind of token starts in its own way, which isn't how a token of `tokens` starts.
    assert!(tokens.access_token.starts_with("m8r_access_"));
    assert_eq!(tokens.access_token.len(), 51);
    assert!(tokens.refresh_token.starts_with("m8r_refresh_"));
    // The prefix, the family, the random part, and the seal of 16 bytes.
    assert_eq!(tokens.refresh_token.len(), 12 + 24 + 1 + 40 + 1 + 22);
    assert_eq!(tokens.refresh_token.find('.'), Some(77));
    assert!(is_token(&tokens.access_token) && is_token(&tokens.refresh_token));
    assert!(!is_token("m8r_AbCdEfGhIjKlMnOpQrStUvWxYz0123456789AbCd"));
    assert_eq!(tokens.expires_in, ACCESS_LIFETIME.num_seconds());
    assert_eq!(tokens.expires_in, 3600);
    // As OAuth writes a scope.
    assert_eq!(tokens.scope, "git_items agent_task_runs");

    let connection = only(db).await;
    assert!(connection.is_open());
    let row = serde_json::to_string(&connection).unwrap();
    for secret in [&tokens.access_token[11..], &tokens.refresh_token[37..77]] {
        assert_eq!(secret.len(), 40);
        assert!(!row.contains(secret));
    }
    for digest in [
        &connection.access_digest,
        &connection.refresh_digest,
        &connection.family_digest,
    ] {
        assert_eq!(digest.len(), 64);
    }
    let now = Utc::now();
    let access = connection.access_expires_at.unwrap().to_utc() - now;
    assert!(access <= ACCESS_LIFETIME && access > ACCESS_LIFETIME - Duration::seconds(10));
    let refresh = connection.refresh_expires_at.unwrap().to_utc() - now;
    assert!(refresh <= REFRESH_LIFETIME && refresh > REFRESH_LIFETIME - Duration::seconds(10));
    assert_eq!(REFRESH_LIFETIME.num_days(), 90);
    assert!(connection.last_used_at.is_none());

    // Now it's on the list, with its client.
    let listed = Model::list(db).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].1.client_id, client.client_id);
}

#[tokio::test]
#[serial]
async fn a_code_works_once_and_a_second_use_ends_its_connection() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let client = client(db).await;
    let code = approve(db, &client, &["repos"]).await;

    let tokens = Model::exchange(db, RESOURCE, SECRET, &exchange(&client, &code)).await;
    let tokens = tokens.unwrap().unwrap();
    let found = Model::of_access(db, RESOURCE, &tokens.access_token).await;
    assert!(found.unwrap().is_some());

    // Whoever comes second may be a thief, or the first was. So the tokens end too.
    let again = Model::exchange(db, RESOURCE, SECRET, &exchange(&client, &code)).await;
    assert_eq!(error(again), "invalid_grant");
    assert!(all(db).await.is_empty());
    let found = Model::of_access(db, RESOURCE, &tokens.access_token).await;
    assert!(found.unwrap().is_none());
    let next = Model::refresh(db, RESOURCE, SECRET, &refresh(&tokens.refresh_token)).await;
    assert_eq!(error(next), "invalid_grant");
    // And the code is gone with them.
    let again = Model::exchange(db, RESOURCE, SECRET, &exchange(&client, &code)).await;
    assert_eq!(error(again), "invalid_grant");
}

#[tokio::test]
#[serial]
async fn a_code_needs_its_own_client_verifier_and_resource() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let client = client(db).await;
    let other = self::client(db).await;
    let code = approve(db, &client, &["repos"]).await;
    let good = || exchange(&client, &code);

    let wrong: [(&str, Exchange); 12] = [
        (
            "invalid_grant",
            Exchange {
                code: "nope",
                ..good()
            },
        ),
        (
            "invalid_grant",
            Exchange {
                code: &code[1..],
                ..good()
            },
        ),
        // Another client's code, and a client that m8r doesn't know.
        (
            "invalid_grant",
            Exchange {
                client_id: &other.client_id,
                ..good()
            },
        ),
        // An address that m8r read no document at, or forgot.
        (
            "invalid_grant",
            Exchange {
                client_id: "https://app.example.com/never.json",
                ..good()
            },
        ),
        // No client's address at all.
        (
            "invalid_client",
            Exchange {
                client_id: "nobody",
                ..good()
            },
        ),
        (
            "invalid_client",
            Exchange {
                client_id: "http://app.example.com/client.json",
                ..good()
            },
        ),
        // The verifier isn't the one whose challenge the request had.
        (
            "invalid_grant",
            Exchange {
                code_verifier: &VERIFIER[1..],
                ..good()
            },
        ),
        (
            "invalid_grant",
            Exchange {
                code_verifier: CHALLENGE,
                ..good()
            },
        ),
        (
            "invalid_grant",
            Exchange {
                code_verifier: "",
                ..good()
            },
        ),
        // Tokens are for the MCP endpoint and nothing else.
        (
            "invalid_target",
            Exchange {
                resource: Some("https://evil.example.com/mcp"),
                ..good()
            },
        ),
        (
            "invalid_target",
            Exchange {
                resource: Some("https://m8r.example.com/api"),
                ..good()
            },
        ),
        (
            "invalid_target",
            Exchange {
                resource: Some("nope"),
                ..good()
            },
        ),
    ];
    for (want, request) in &wrong {
        let answer = Model::exchange(db, RESOURCE, SECRET, request).await;
        assert_eq!(error(answer), *want, "{:?}", request.code_verifier);
    }
    // m8r has moved since the owner approved: the code was for another address.
    let answer = Model::exchange(db, "https://moved.example.com/mcp", SECRET, &good()).await;
    assert_eq!(error(answer), "invalid_target");

    // None of that opened the connection, and none of it used the code up: a stranger who
    // sees a code can't take it from its client.
    assert!(!only(db).await.is_open());
    // A client may leave the resource out. The code still names it.
    let request = Exchange {
        resource: None,
        ..good()
    };
    let tokens = Model::exchange(db, RESOURCE, SECRET, &request).await;
    assert_eq!(error(tokens), "");
    assert!(only(db).await.is_open());
}

#[tokio::test]
#[serial]
async fn a_code_expires_in_a_minute() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let client = client(db).await;
    let code = approve(db, &client, &["repos"]).await;
    assert_eq!(CODE_LIFETIME.num_seconds(), 60);

    let mut row = only(db).await.into_active_model();
    row.code_expires_at = Set((Utc::now() - Duration::seconds(1)).into());
    row.update(db).await.unwrap();

    let answer = Model::exchange(db, RESOURCE, SECRET, &exchange(&client, &code)).await;
    assert_eq!(error(answer), "invalid_grant");
    assert!(!only(db).await.is_open());
    // The next look forgets it.
    Model::prune(db).await.unwrap();
    assert!(all(db).await.is_empty());
}

#[tokio::test]
#[serial]
async fn an_access_token_works_for_an_hour_at_the_address_it_was_approved_for() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let (_, tokens) = connect(db, &["repos", "agent_task_runs"]).await;
    let of = |token: String| async move { Model::of_access(db, RESOURCE, &token).await.unwrap() };

    let connection = of(tokens.access_token.clone()).await.unwrap();
    assert_eq!(connection.scope, "repos,agent_task_runs");
    // The use is written down.
    let used = only(db).await.last_used_at.unwrap();
    assert!(Utc::now() - used.to_utc() < Duration::seconds(10));
    // And not again within the minute: a client calls many times in a row.
    of(tokens.access_token.clone()).await.unwrap();
    assert_eq!(only(db).await.last_used_at.unwrap(), used);
    let mut row = only(db).await.into_active_model();
    row.last_used_at = Set(Some((Utc::now() - Duration::minutes(2)).into()));
    row.update(db).await.unwrap();
    of(tokens.access_token.clone()).await.unwrap();
    assert!(Utc::now() - only(db).await.last_used_at.unwrap().to_utc() < Duration::seconds(10));

    // Only the access token itself opens the endpoint.
    for other in [
        tokens.refresh_token.clone(),
        tokens.access_token[..50].to_string(),
        format!("{}x", tokens.access_token),
        tokens.access_token.replace("m8r_access_", "m8r_"),
        tokens.access_token.replace("m8r_access_", ""),
        "m8r_access_".to_string(),
        String::new(),
    ] {
        assert!(of(other).await.is_none());
    }
    // m8r has moved: the token was for the old address.
    let moved = Model::of_access(db, "https://moved.example.com/mcp", &tokens.access_token).await;
    assert!(moved.unwrap().is_none());

    // An hour later.
    let mut row = only(db).await.into_active_model();
    row.access_expires_at = Set(Some((Utc::now() - Duration::seconds(1)).into()));
    row.update(db).await.unwrap();
    assert!(of(tokens.access_token.clone()).await.is_none());
    // The connection is still there: its refresh token gets the next access token.
    let next = Model::refresh(db, RESOURCE, SECRET, &refresh(&tokens.refresh_token)).await;
    let next = next.unwrap().unwrap();
    assert!(of(next.access_token).await.is_some());
    assert!(of(tokens.access_token).await.is_none());
}

#[tokio::test]
#[serial]
async fn a_refresh_token_gives_the_next_pair_and_is_then_used_up() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let (client, first) = connect(db, &["git_items", "repos"]).await;
    // The connection has a day left when its client comes back.
    let mut row = only(db).await.into_active_model();
    row.refresh_expires_at = Set(Some((Utc::now() + Duration::days(1)).into()));
    let before = row.update(db).await.unwrap();

    let request = Refresh {
        client_id: Some(&client.client_id),
        resource: Some(RESOURCE),
        // A client may ask for less than it has. It gets what the connection has.
        scope: Some("repos"),
        ..refresh(&first.refresh_token)
    };
    let second = Model::refresh(db, RESOURCE, SECRET, &request).await;
    let second = second.unwrap().unwrap();
    assert_eq!(second.scope, "git_items repos");
    assert_eq!(second.expires_in, 3600);
    assert_ne!(second.access_token, first.access_token);
    assert_ne!(second.refresh_token, first.refresh_token);
    // The same connection, and the same family of refresh tokens.
    let after = only(db).await;
    assert_eq!(after.id, before.id);
    assert_eq!(after.family_digest, before.family_digest);
    assert_eq!(first.refresh_token[..37], second.refresh_token[..37]);
    assert_ne!(after.refresh_digest, before.refresh_digest);
    assert_ne!(after.access_digest, before.access_digest);
    // A refresh gives the connection its 90 days anew.
    let left = after.refresh_expires_at.unwrap().to_utc() - Utc::now();
    assert!(left <= REFRESH_LIFETIME && left > REFRESH_LIFETIME - Duration::seconds(10));
    // The first access token stopped with the first refresh token.
    let found = Model::of_access(db, RESOURCE, &first.access_token).await;
    assert!(found.unwrap().is_none());
    let found = Model::of_access(db, RESOURCE, &second.access_token).await;
    assert!(found.unwrap().is_some());

    let third = Model::refresh(db, RESOURCE, SECRET, &refresh(&second.refresh_token)).await;
    let third = third.unwrap().unwrap();

    // A used one comes back: someone else has it, or had it. The connection ends, and the
    // newest tokens end with it.
    let stolen = Model::refresh(db, RESOURCE, SECRET, &refresh(&first.refresh_token)).await;
    assert_eq!(error(stolen), "invalid_grant");
    assert!(all(db).await.is_empty());
    let found = Model::of_access(db, RESOURCE, &third.access_token).await;
    assert!(found.unwrap().is_none());
    let next = Model::refresh(db, RESOURCE, SECRET, &refresh(&third.refresh_token)).await;
    assert_eq!(error(next), "invalid_grant");
    // The client is still a client: it can ask the owner again.
    let known = oauth_clients::Model::of(db, &client.client_id).await;
    assert!(known.unwrap().is_some());
}

#[tokio::test]
#[serial]
async fn a_refresh_token_that_m8r_did_not_make_ends_nothing() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let (_, first) = connect(db, &["repos"]).await;
    let second = Model::refresh(db, RESOURCE, SECRET, &refresh(&first.refresh_token)).await;
    let second = second.unwrap().unwrap();
    let before = only(db).await;

    // Each has the family, which finds the connection, and none is a token that m8r made.
    let token = &second.refresh_token;
    let other = if &token[40..41] == "A" { "B" } else { "A" };
    let last = if token.ends_with('A') { "B" } else { "A" };
    let damaged = [
        // Cut short: after the family, in the random part, and in the seal.
        token[..37].to_string(),
        token[..60].to_string(),
        token[..77].to_string(),
        token[..99].to_string(),
        // One letter changed: in the random part, and in the seal.
        format!("{}{other}{}", &token[..40], &token[41..]),
        format!("{}{last}", &token[..99]),
        // Made up, with a seal's shape.
        format!("{}{}.{}", &token[..37], "x".repeat(40), "A".repeat(22)),
        // Something after it.
        format!("{token}A"),
        format!("{token}.{}", &token[78..]),
    ];
    for damaged in &damaged {
        let answer = Model::refresh(db, RESOURCE, SECRET, &refresh(damaged)).await;
        assert_eq!(error(answer), "invalid_grant", "{}", damaged.len());
        assert_eq!(only(db).await, before, "{}", damaged.len());
    }
    // A used token is one that m8r made with its secret. Under another secret it's none, so
    // it ends nothing either.
    let used = refresh(&first.refresh_token);
    let answer = Model::refresh(db, RESOURCE, "another secret", &used).await;
    assert_eq!(error(answer), "invalid_grant");
    assert_eq!(only(db).await, before);

    // The connection's own token still gives the next pair. Then the used one ends it.
    let third = Model::refresh(db, RESOURCE, SECRET, &refresh(token)).await;
    assert_eq!(error(third), "");
    let answer = Model::refresh(db, RESOURCE, SECRET, &used).await;
    assert_eq!(error(answer), "invalid_grant");
    assert!(all(db).await.is_empty());
}

#[tokio::test]
#[serial]
async fn a_connection_ends_at_its_next_refresh_when_the_secret_changed() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let (_, tokens) = connect(db, &["repos"]).await;

    // The connection's own token, with the seal of the secret that m8r had. If it gave a next
    // token, m8r couldn't tell this one from other text when it came back, and whoever used it
    // first would keep the connection. So it gives none, whoever sends it.
    let changed = "a secret that m8r has now";
    let answer = Model::refresh(db, RESOURCE, changed, &refresh(&tokens.refresh_token)).await;
    let problem = answer.unwrap().err().unwrap();
    assert_eq!(problem.error, "invalid_grant");
    assert!(problem.description.contains("m8r's secret changed"));
    assert!(all(db).await.is_empty());
    let found = Model::of_access(db, RESOURCE, &tokens.access_token).await;
    assert!(found.unwrap().is_none());
    // The second party that sends it gets nothing either.
    for secret in [changed, SECRET] {
        let again = Model::refresh(db, RESOURCE, secret, &refresh(&tokens.refresh_token)).await;
        assert_eq!(error(again), "invalid_grant");
    }

    // A connection that's made after the change works as any other.
    let client = client(db).await;
    let code = approve(db, &client, &["repos"]).await;
    let first = Model::exchange(db, RESOURCE, changed, &exchange(&client, &code)).await;
    let first = first.unwrap().unwrap();
    let second = Model::refresh(db, RESOURCE, changed, &refresh(&first.refresh_token)).await;
    assert_eq!(error(second), "");
    let replayed = Model::refresh(db, RESOURCE, changed, &refresh(&first.refresh_token)).await;
    assert_eq!(error(replayed), "invalid_grant");
    assert!(all(db).await.is_empty());
}

#[tokio::test]
#[serial]
async fn a_refresh_token_needs_its_own_client_scope_and_resource() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let (_, tokens) = connect(db, &["repos"]).await;
    let other = client(db).await;
    let good = || refresh(&tokens.refresh_token);

    let wrong: [(&str, Refresh); 11] = [
        (
            "invalid_grant",
            Refresh {
                client_id: Some(&other.client_id),
                ..good()
            },
        ),
        // An address that m8r read no document at, or forgot.
        (
            "invalid_grant",
            Refresh {
                client_id: Some("https://app.example.com/never.json"),
                ..good()
            },
        ),
        // No client's address at all.
        (
            "invalid_client",
            Refresh {
                client_id: Some("nobody"),
                ..good()
            },
        ),
        // More than the owner approved.
        (
            "invalid_scope",
            Refresh {
                scope: Some("repos agent_task_runs"),
                ..good()
            },
        ),
        // A scope that m8r doesn't have is more, too.
        (
            "invalid_scope",
            Refresh {
                scope: Some("agent_tasks"),
                ..good()
            },
        ),
        (
            "invalid_scope",
            Refresh {
                scope: Some("repos agent_tasks"),
                ..good()
            },
        ),
        (
            "invalid_scope",
            Refresh {
                scope: Some("all"),
                ..good()
            },
        ),
        (
            "invalid_scope",
            Refresh {
                scope: Some("git_items"),
                ..good()
            },
        ),
        (
            "invalid_target",
            Refresh {
                resource: Some("https://evil.example.com/mcp"),
                ..good()
            },
        ),
        // No refresh token of m8r's at all: nothing names a connection.
        (
            "invalid_grant",
            refresh("m8r_refresh_AbCdEfGhIjKlMnOpQrStUvWx_nope"),
        ),
        ("invalid_grant", refresh(&tokens.access_token)),
    ];
    for (want, request) in &wrong {
        let answer = Model::refresh(db, RESOURCE, SECRET, request).await;
        assert_eq!(error(answer), *want, "{:?}", request.scope);
    }
    for garbage in [
        "",
        "nope",
        "m8r_refresh_",
        "m8r_refresh_nope",
        "m8r_refresh__",
    ] {
        let answer = Model::refresh(db, RESOURCE, SECRET, &refresh(garbage)).await;
        assert_eq!(error(answer), "invalid_grant", "{garbage}");
    }
    let moved = Model::refresh(db, "https://moved.example.com/mcp", SECRET, &good()).await;
    assert_eq!(error(moved), "invalid_target");

    // No client's address gets that answer, whatever the token is.
    let nobody = Refresh {
        client_id: Some("nobody"),
        ..refresh("nope")
    };
    let answer = Model::refresh(db, RESOURCE, SECRET, &nobody).await;
    assert_eq!(error(answer), "invalid_client");

    // None of that used the token up, or ended the connection. What the connection has is
    // no more than it has, in any order and with spaces to spare.
    let same = Refresh {
        scope: Some(" repos "),
        ..good()
    };
    let next = Model::refresh(db, RESOURCE, SECRET, &same).await;
    assert_eq!(error(next), "");
}

#[tokio::test]
#[serial]
async fn a_connection_ends_when_its_client_stays_away_or_the_owner_revokes_it() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let (client, tokens) = connect(db, &["repos"]).await;
    let (_, kept) = connect(db, &["agent_task_runs"]).await;
    let stale = Model::list(db).await.unwrap();
    assert_eq!(stale.len(), 2);
    // The newest first.
    assert_eq!(stale[0].0.scope, "agent_task_runs");
    let stale = stale[1].0.clone();

    // Ninety days with no refresh.
    let mut row = stale.clone().into_active_model();
    row.refresh_expires_at = Set(Some((Utc::now() - Duration::seconds(1)).into()));
    row.update(db).await.unwrap();
    let answer = Model::refresh(db, RESOURCE, SECRET, &refresh(&tokens.refresh_token)).await;
    assert_eq!(error(answer), "invalid_grant");
    assert_eq!(only(db).await.scope, "agent_task_runs");

    // The owner revokes the other one: its tokens stop at once.
    let id = only(db).await.id;
    Model::revoke(db, id).await.unwrap();
    assert!(all(db).await.is_empty());
    let found = Model::of_access(db, RESOURCE, &kept.access_token).await;
    assert!(found.unwrap().is_none());
    let answer = Model::refresh(db, RESOURCE, SECRET, &refresh(&kept.refresh_token)).await;
    assert_eq!(error(answer), "invalid_grant");
    assert!(matches!(
        Model::revoke(db, id).await,
        Err(ModelError::EntityNotFound)
    ));

    // A look at the list forgets what's over, too.
    let code = approve(db, &client, &["repos"]).await;
    let tokens = Model::exchange(db, RESOURCE, SECRET, &exchange(&client, &code)).await;
    assert_eq!(error(tokens), "");
    let mut row = only(db).await.into_active_model();
    row.refresh_expires_at = Set(Some((Utc::now() - Duration::seconds(1)).into()));
    row.update(db).await.unwrap();
    assert!(Model::list(db).await.unwrap().is_empty());
    assert!(all(db).await.is_empty());

    // The owner revokes an approval before its client came for the tokens: the code is
    // over.
    let code = approve(db, &client, &["repos"]).await;
    let listed = Model::list(db).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].0.is_open());
    Model::revoke(db, listed[0].0.id).await.unwrap();
    let tokens = Model::exchange(db, RESOURCE, SECRET, &exchange(&client, &code)).await;
    assert_eq!(error(tokens), "invalid_grant");

    // A client whose connection ended, and that m8r forgot by now, learns that its refresh
    // token is over: it has nothing else wrong.
    let (client, tokens) = connect(db, &["repos"]).await;
    let mut row = client.clone().into_active_model();
    row.updated_at = Set((Utc::now() - Duration::hours(25)).into());
    row.update(db).await.unwrap();
    Model::revoke(db, only(db).await.id).await.unwrap();
    assert!(Model::list(db).await.unwrap().is_empty());
    let forgotten = oauth_clients::Model::of(db, &client.client_id).await;
    assert!(forgotten.unwrap().is_none());
    let request = Refresh {
        client_id: Some(&client.client_id),
        ..refresh(&tokens.refresh_token)
    };
    let answer = Model::refresh(db, RESOURCE, SECRET, &request).await;
    assert_eq!(error(answer), "invalid_grant");
}

#[tokio::test]
#[serial]
async fn a_client_that_goes_takes_its_connections_with_it() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let (client, tokens) = connect(db, &["repos"]).await;

    client.delete(db).await.unwrap();
    assert!(all(db).await.is_empty());
    let found = Model::of_access(db, RESOURCE, &tokens.access_token).await;
    assert!(found.unwrap().is_none());
}
