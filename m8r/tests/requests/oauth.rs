//! OAuth for the MCP endpoint, as a client and the owner's browser see it.

use std::collections::BTreeMap;

use axum::http::Method;
use axum_test::TestResponse;
use chrono::{Duration, Utc};
use loco_rs::{
    prelude::*,
    testing::request::{request, request_with_config, RequestConfigBuilder},
    TestServer,
};
use m8r::{
    app::App,
    fetch,
    models::{connections, oauth_clients},
};
use serde_json::{json, Value};
use serial_test::serial;
use url::{form_urlencoded, Url};

use crate::support::{self, location, sign_in, signed_in, site::Site, token};

/// Where the tests' settings say that m8r is, and its MCP endpoint.
const ISSUER: &str = "http://localhost:5150";
const RESOURCE: &str = "http://localhost:5150/mcp";
pub(super) const REDIRECT_URI: &str = "https://app.example.com/callback";

/// A PKCE verifier and its challenge: the example of RFC 7636, appendix B.
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

/// What the MCP endpoint says to someone it doesn't know.
const CHALLENGED: &str = "Bearer resource_metadata=\"http://localhost:5150/.well-known/\
                          oauth-protected-resource/mcp\", scope=\"git_items repos agent_task_runs\"";

pub(super) fn keeps_cookies() -> loco_rs::testing::request::RequestConfig {
    RequestConfigBuilder::new().save_cookies(true).build()
}

/// The address that the client `client_id` sends the browser to. `changes`: a parameter to
/// set, or to leave out.
pub(super) fn authorize(client_id: &str, changes: &[(&str, Option<&str>)]) -> String {
    let mut params = vec![
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", REDIRECT_URI),
        ("state", "xyz"),
        ("code_challenge", CHALLENGE),
        ("code_challenge_method", "S256"),
        ("resource", RESOURCE),
    ];
    for (name, value) in changes {
        params.retain(|(has, _)| has != name);
        if let Some(value) = value {
            params.push((name, value));
        }
    }
    let query = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params)
        .finish();
    format!("/oauth/authorize?{query}")
}

/// A site for clients' documents, and m8r set to read it. In real use, m8r asks the public
/// internet only.
pub(super) async fn site(ctx: &AppContext) -> Site {
    let site = Site::start().await;
    ctx.shared_store.insert(site.policy.clone());
    site
}

/// The address of a consent page's form: where the owner's answer goes.
fn action(page: &str) -> String {
    let (_, rest) = page.split_once(r#"<form method="post" action=""#).unwrap();
    let (action, _) = rest.split_once('"').unwrap();
    action.replace("&amp;", "&").replace("&#x2F;", "/")
}

/// The owner's answer on the consent page at `address`, with these scopes left checked.
async fn decide(
    request: &TestServer,
    address: &str,
    decision: &str,
    scopes: &[&str],
) -> TestResponse {
    let mut form = vec![("decision", decision)];
    form.extend(scopes.iter().map(|scope| ("scope", *scope)));
    request.post(address).form(&form).await
}

/// What the browser takes back to the client: the query of the address that it's sent to.
fn taken_back(res: &TestResponse) -> BTreeMap<String, String> {
    assert_eq!(res.status_code(), 303, "{}", res.text());
    let url = Url::parse(&location(res)).unwrap();
    assert!(url.as_str().starts_with(REDIRECT_URI), "{url}");
    url.query_pairs().into_owned().collect()
}

/// The client exchanges a code.
async fn exchange(request: &TestServer, client_id: &str, code: &str) -> TestResponse {
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("client_id", client_id),
        ("code_verifier", VERIFIER),
        ("resource", RESOURCE),
    ];
    request.post("/oauth/token").form(&form).await
}

pub(super) async fn refresh(request: &TestServer, refresh_token: &str) -> TestResponse {
    let form = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ];
    request.post("/oauth/token").form(&form).await
}

/// The `error` of a refusal in OAuth's shape.
fn error(res: &TestResponse) -> String {
    assert_eq!(res.status_code(), 400, "{}", res.text());
    assert_eq!(res.header("content-type"), "application/json");
    let body: Value = res.json();
    assert!(body["error_description"]
        .as_str()
        .is_some_and(|why| !why.is_empty()));
    body["error"].as_str().unwrap().to_string()
}

pub(super) struct Connected {
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: String,
}

/// The client whose document is at `path` on the site asks, the owner approves `scopes`, and
/// the client gets its tokens. The server must be signed in.
pub(super) async fn connect(
    request: &TestServer,
    site: &Site,
    path: &str,
    scopes: &[&str],
) -> Connected {
    let client_id = site.serves_client(path, "Example", &[REDIRECT_URI]);
    let address = authorize(&client_id, &[]);
    assert_eq!(request.get(&address).await.status_code(), 200);
    let back = taken_back(&decide(request, &address, "approve", scopes).await);
    let res = exchange(request, &client_id, &back["code"]).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let tokens: Value = res.json();
    Connected {
        client_id,
        access_token: tokens["access_token"].as_str().unwrap().to_string(),
        refresh_token: tokens["refresh_token"].as_str().unwrap().to_string(),
    }
}

/// Ask the MCP endpoint for its tools, as the holder of `token`.
pub(super) async fn list_tools(request: &TestServer, token: &str) -> TestResponse {
    let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} });
    request
        .post("/mcp")
        .authorization_bearer(token)
        .add_header("accept", "application/json, text/event-stream")
        .json(&message)
        .await
}

/// The names of the tools that the holder of `token` sees.
pub(super) async fn tools(request: &TestServer, token: &str) -> Vec<String> {
    let res = list_tools(request, token).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let listed: Value = res.json();
    let tools = listed["result"]["tools"].as_array().unwrap();
    tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect()
}

/// The link that a page gives the owner to tell the client what's wrong, as the browser
/// would follow it: the query of its address.
fn link_back(page: &str) -> Option<BTreeMap<String, String>> {
    let (_, href) = page.split_once(&format!("href=\"{REDIRECT_URI}?"))?;
    let (query, _) = href.split_once('"')?;
    let query = query.replace("&amp;", "&");
    Some(
        form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect(),
    )
}

async fn connection_count(ctx: &AppContext) -> usize {
    let all = connections::Entity::find().all(&ctx.db).await.unwrap();
    all.len()
}

#[tokio::test]
#[serial]
async fn anyone_reads_where_and_how_a_client_signs_in() {
    request::<App, _, _>(|request, _ctx| async move {
        // What the MCP endpoint is, at the address that its own path gives, and at the one
        // that a client tries next.
        for path in [
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource",
        ] {
            let res = request.get(path).await;
            assert_eq!(res.status_code(), 200, "{path}");
            assert_eq!(res.header("content-type"), "application/json");
            assert_eq!(
                res.json::<Value>(),
                json!({
                    "resource": RESOURCE,
                    "authorization_servers": [ISSUER],
                    "scopes_supported": ["git_items", "repos", "agent_task_runs"],
                    "bearer_methods_supported": ["header"],
                    "resource_name": "m8r",
                }),
                "{path}"
            );
        }

        let res = request.get("/.well-known/oauth-authorization-server").await;
        assert_eq!(res.status_code(), 200);
        assert_eq!(
            res.json::<Value>(),
            json!({
                "issuer": ISSUER,
                "authorization_endpoint": "http://localhost:5150/oauth/authorize",
                "token_endpoint": "http://localhost:5150/oauth/token",
                "scopes_supported": ["git_items", "repos", "agent_task_runs"],
                "response_types_supported": ["code"],
                "response_modes_supported": ["query"],
                "grant_types_supported": ["authorization_code", "refresh_token"],
                "token_endpoint_auth_methods_supported": ["none"],
                "code_challenge_methods_supported": ["S256"],
                "client_id_metadata_document_supported": true,
                "authorization_response_iss_parameter_supported": true,
            })
        );
        // A client such as Claude names itself by its document only where it reads both of
        // these, and m8r has no registration for it to turn to.
        let said: Value = res.json();
        assert_eq!(said["client_id_metadata_document_supported"], true);
        assert_eq!(
            said["token_endpoint_auth_methods_supported"],
            json!(["none"])
        );
        assert!(said.get("registration_endpoint").is_none());
        let res = request
            .method(Method::HEAD, "/.well-known/oauth-authorization-server")
            .await;
        assert_eq!(res.status_code(), 200);

        // The opening is as narrow as those paths, and as reading them.
        for path in [
            "/.well-known",
            "/.well-known/",
            "/.well-known/openid-configuration",
            "/.well-known/oauth-protected-resource/",
            "/.well-known/oauth-protected-resource/api",
            "/.well-known/oauth-protected-resource/mcp/x",
            "/.well-known/oauth-authorization-server/mcp",
            "/.well-known/security.txt",
            "/oauth",
            "/oauth/",
            "/oauth/authorize",
            "/oauth/token",
            "/oauth/nope",
            "/connections",
        ] {
            let res = request.get(path).await;
            assert_eq!(res.status_code(), 401, "{path}");
            assert!(res.text().contains("Sign in with a passkey"), "{path}");
        }
        for path in [
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-authorization-server",
            "/oauth/authorize",
            "/oauth/token/",
            "/oauth/nope",
            "/connections/1/revoke",
        ] {
            let res = request.post(path).await;
            assert_eq!(res.status_code(), 401, "{path}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_mcp_endpoint_says_where_a_client_learns_to_sign_in() {
    request::<App, _, _>(|request, ctx| async move {
        let hello = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
        // With no token: where to read how to get one, and what to ask for.
        for res in [
            request.post("/mcp").json(&hello).await,
            request.get("/mcp").await,
        ] {
            assert_eq!(res.status_code(), 401);
            assert_eq!(res.header("www-authenticate"), CHALLENGED);
        }
        // With a token that's no good: the same, and that the token is what's wrong. That
        // tells a client to refresh it.
        let invalid = format!("{CHALLENGED}, error=\"invalid_token\"");
        for bad in [
            "nope",
            "m8r_nope",
            "m8r_access_nope",
            "m8r_refresh_nope_nope",
        ] {
            let res = request
                .post("/mcp")
                .authorization_bearer(bad)
                .json(&hello)
                .await;
            assert_eq!(res.status_code(), 401, "{bad}");
            assert_eq!(res.header("www-authenticate"), invalid, "{bad}");
        }
        // A token of m8r's own opens the endpoint too.
        let duet = token(&ctx, "duet", "repos").await;
        assert_eq!(tools(&request, &duet).await, ["list_repos"]);
        // The API has no OAuth, and says nothing of it.
        let res = request.get("/api/agent_task_runs").await;
        assert_eq!(res.header("www-authenticate"), "Bearer");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_consent_page_takes_a_session_and_nothing_else() {
    request_with_config::<App, _, _>(keeps_cookies(), |request, ctx| async move {
        let site = site(&ctx).await;
        let client_id = site.serves_client("/client.json", "Example", &[REDIRECT_URI]);
        let address = authorize(&client_id, &[]);

        // With no session, the page is the sign-in page, at the same address: after the
        // passkey, its script loads that address again, query and all.
        let res = request.get(&address).await;
        assert_eq!(res.status_code(), 401);
        let page = res.text();
        assert!(page.contains("Sign in with a passkey"), "{page}");
        assert!(
            page.contains("const next = new URL(location.href)"),
            "{page}"
        );
        assert!(page.contains("location.replace(next)"), "{page}");
        assert!(!page.contains("Approve"), "{page}");
        let res = decide(&request, &address, "approve", &["repos"]).await;
        assert_eq!(res.status_code(), 401);

        // A token can't approve a connection, whatever it covers.
        let all = token(&ctx, "mac", "all").await;
        let res = request.get(&address).authorization_bearer(&all).await;
        assert_eq!(res.status_code(), 403);
        assert!(res
            .text()
            .contains("Use a browser session to approve a connection."));
        let res = request
            .post(&address)
            .authorization_bearer(&all)
            .form(&[("decision", "approve"), ("scope", "repos")])
            .await;
        assert_eq!(res.status_code(), 403);
        assert_eq!(connection_count(&ctx).await, 0);
        // None of them made m8r read the client's document, or keep a client.
        assert_eq!(site.connections(), 0);
        let all = oauth_clients::Entity::find().all(&ctx.db).await.unwrap();
        assert!(all.is_empty());

        sign_in(&request, &ctx).await;
        let res = request.get(&address).await;
        assert_eq!(res.status_code(), 200);
        assert_eq!(site.connections(), 1);
        assert!(res.text().contains("Approve"));
        // No other site shows the page in a frame, and nothing keeps it.
        assert_eq!(res.header("cache-control"), "no-store");
        assert_eq!(
            res.header("content-security-policy"),
            "frame-ancestors 'none'"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_consent_page_says_who_asks_where_the_browser_goes_and_for_what() {
    signed_in(|request, ctx| async move {
        let site = site(&ctx).await;
        let client_id = site.serves_client("/client.json", "Example", &[REDIRECT_URI]);
        let address = authorize(&client_id, &[]);
        let page = request.get(&address).await.text();

        // The host that serves the client's document says who asks. The name is that host's
        // word, and the page says so. Then the host that gets the code.
        assert!(
            page.contains("<h1>Connect the client at localhost?</h1>"),
            "{page}"
        );
        assert!(page.contains("<strong>Example</strong>"), "{page}");
        assert!(
            page.contains("the client's document at <strong>localhost</strong>"),
            "{page}"
        );
        assert!(
            page.contains(&format!(r#"<td class="mono address">{client_id}</td>"#)),
            "{page}"
        );
        assert!(page.contains(REDIRECT_URI), "{page}");
        assert!(page.contains("<strong>app.example.com</strong>"), "{page}");
        // A label is its column's name.
        for label in ["Client name", "Client ID", "Redirect URI"] {
            assert!(
                page.contains(&format!(r#"<th scope="row">{label}</th>"#)),
                "{page}"
            );
        }
        assert!(page.contains("<label>Scope "), "{page}");
        // Every scope that the client could get, checked, with what it lets the client do.
        for (scope, does) in connections::SCOPES {
            let checkbox =
                format!(r#"<input type="checkbox" name="scope" value="{scope}" checked>"#);
            assert!(page.contains(&checkbox), "{page}");
            assert!(page.contains(does), "{page}");
        }
        // Of a run, a client reads what `get_agent_task_run` gives: the three texts, by their names.
        let runs = "Read the runs, each with its own prompt, its input (what its agent got) \
                    and its output (what its agent printed).";
        assert!(page.contains(runs), "{page}");
        // The answer goes to the same address, so m8r checks the same request again.
        let action = format!(
            r#"<form method="post" action="{}">"#,
            address.replace('&', "&amp;")
        );
        assert!(page.contains(&action), "{page}");
        assert!(
            page.contains(r#"name="decision" value="approve""#),
            "{page}"
        );
        assert!(page.contains(r#"name="decision" value="deny""#), "{page}");
        // Someone else can start the same request and send the owner its address.
        assert!(page.contains(r#"<div class="warning">"#), "{page}");
        assert!(
            page.contains("Approve only if you started this yourself"),
            "{page}"
        );
        assert!(!page.contains("any program there can ask"), "{page}");
        // Where the owner ends the connection later.
        assert!(
            page.contains(r#"<a href="/connections">Connections</a>"#),
            "{page}"
        );

        // Only what the client asked for, of what m8r has.
        let narrow = authorize(
            &client_id,
            &[("scope", Some("agent_task_runs offline_access"))],
        );
        let page = request.get(&narrow).await.text();
        assert!(
            page.contains(r#"name="scope" value="agent_task_runs" checked"#),
            "{page}"
        );
        assert!(!page.contains(r#"value="repos""#), "{page}");
        assert!(!page.contains(r#"value="git_items""#), "{page}");
        assert!(!page.contains(r#"value="offline_access""#), "{page}");

        // A client that gets its answer on this computer, as Claude Code does: any program
        // there can say that it's this client, and the page says so. Its port is whatever
        // it got, on either name of the computer.
        let uris = ["http://localhost/callback", "http://127.0.0.1/callback"];
        let local = site.serves_client("/native.json", "Example CLI", &uris);
        let there = [("redirect_uri", Some("http://localhost:49152/callback"))];
        assert_eq!(
            request.get(&authorize(&local, &there)).await.status_code(),
            200
        );
        let there = [("redirect_uri", Some("http://127.0.0.1:49152/callback"))];
        let page = request.get(&authorize(&local, &there)).await.text();
        assert!(page.contains("<strong>Example CLI</strong>"), "{page}");
        assert!(page.contains("http://127.0.0.1:49152/callback"), "{page}");
        assert!(page.contains("<strong>127.0.0.1</strong>"), "{page}");
        assert!(page.contains(r#"<div class="warning">"#), "{page}");
        assert!(
            page.contains("Approve only if you started this yourself"),
            "{page}"
        );
        assert!(page.contains("any program there can ask"), "{page}");

        // The warning goes by where this answer goes, whatever else the client has.
        let both = ["https://app.example.com/callback", "http://[::1]/callback"];
        let both = site.serves_client("/both.json", "Example Both", &both);
        let there = [("redirect_uri", Some("http://[::1]:49152/callback"))];
        let page = request.get(&authorize(&both, &there)).await.text();
        assert!(page.contains("any program there can ask"), "{page}");
        let page = request.get(&authorize(&both, &[])).await.text();
        assert!(page.contains("<strong>Example Both</strong>"), "{page}");
        assert!(!page.contains("any program there can ask"), "{page}");

        // m8r reads the parameters that it knows, and ignores the rest, twice too.
        let more = format!("{}&utm_source=a&utm_source=b", authorize(&client_id, &[]));
        let res = request.get(&more).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let res = decide(&request, &more, "approve", &["repos"]).await;
        assert_eq!(res.status_code(), 303, "{}", res.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_request_that_names_no_client_or_no_address_of_its_own_goes_nowhere() {
    signed_in(|request, ctx| async move {
        let site = site(&ctx).await;
        let second = "https://app.example.com/second";
        let client_id = site.serves_client("/client.json", "Example", &[REDIRECT_URI, second]);
        let theirs = ["https://other.example.com/callback"];
        let other = site.serves_client("/other.json", "Other", &theirs);
        let missing = site.address("/missing.json");

        for (changes, why) in [
            (vec![("client_id", None)], "it has no client_id"),
            // m8r takes no client of another kind: no id that a server made up, and no name.
            (
                vec![("client_id", Some("nobody"))],
                "the HTTPS address of its metadata document",
            ),
            (
                vec![("client_id", Some("x7Kp2mQ9aB3dE5fG7hJ9kL1mN3pQ5rS7"))],
                "the HTTPS address of its metadata document",
            ),
            (
                vec![("client_id", Some("http://localhost/client.json"))],
                "the HTTPS address of its metadata document",
            ),
            // The client has two, so m8r can't tell which one it means.
            (vec![("redirect_uri", None)], "it has no redirect_uri"),
            (
                vec![("redirect_uri", Some("https://evil.example.com/callback"))],
                "that isn&#39;t one of its redirect URIs",
            ),
            (
                vec![("redirect_uri", Some("https://app.example.com/callback/x"))],
                "that isn&#39;t one of its redirect URIs",
            ),
            // Another client's address isn't this client's.
            (
                vec![("redirect_uri", Some("https://other.example.com/callback"))],
                "that isn&#39;t one of its redirect URIs",
            ),
            (
                vec![("client_id", Some(other.as_str()))],
                "that isn&#39;t one of its redirect URIs",
            ),
            // An address that isn't a document's: m8r doesn't ask it.
            (
                vec![("client_id", Some("https://app.example.com/"))],
                "the HTTPS address of its metadata document",
            ),
        ] {
            let address = authorize(&client_id, &changes);
            for res in [
                request.get(&address).await,
                decide(&request, &address, "approve", &["repos"]).await,
                decide(&request, &address, "deny", &[]).await,
            ] {
                assert_eq!(res.status_code(), 400, "{changes:?}");
                // m8r sends the browser nowhere, and offers no way there.
                assert!(res.maybe_header("location").is_none(), "{changes:?}");
                let page = res.text();
                assert!(page.contains(why), "{changes:?}: {page}");
                assert!(page.contains("m8r sends your browser nowhere"), "{page}");
                assert!(!page.contains("evil.example.com/callback?"), "{page}");
                assert!(link_back(&page).is_none(), "{page}");
                assert!(!page.contains("Approve"), "{page}");
            }
        }
        // An address with no document. m8r showed no page for it, so there's no answer to
        // take either.
        let address = authorize(&missing, &[]);
        let res = request.get(&address).await;
        assert_eq!(res.status_code(), 400);
        let page = res.text();
        assert!(page.contains("localhost answered 404 Not Found."), "{page}");
        assert!(page.contains("m8r sends your browser nowhere"), "{page}");
        let res = decide(&request, &address, "approve", &["repos"]).await;
        assert_eq!(res.status_code(), 400);
        assert!(res.maybe_header("location").is_none());
        assert!(res.text().contains("more than a day ago, or never"));
        // A parameter that's there twice: m8r doesn't guess which one a browser would take.
        let twice = format!(
            "{}&redirect_uri=https://evil.example.com/",
            authorize(&client_id, &[])
        );
        let res = request.get(&twice).await;
        assert_eq!(res.status_code(), 400);
        assert!(res
            .text()
            .contains("The request has redirect_uri more than once."));
        assert_eq!(connection_count(&ctx).await, 0);

        // The owner's answer goes by what a consent page showed. So an answer with no page
        // before it goes nowhere, and neither does one for a page of more than a day ago.
        let unseen = site.serves_client("/unseen.json", "Unseen", &[REDIRECT_URI]);
        let res = decide(&request, &authorize(&unseen, &[]), "approve", &["repos"]).await;
        assert_eq!(res.status_code(), 400);
        assert!(res.text().contains("more than a day ago, or never"));
        let address = authorize(&unseen, &[]);
        assert_eq!(request.get(&address).await.status_code(), 200);
        let shown = oauth_clients::Model::of(&ctx.db, &unseen).await.unwrap();
        let mut shown = shown.unwrap().into_active_model();
        shown.updated_at = Set((Utc::now() - Duration::hours(25)).into());
        shown.update(&ctx.db).await.unwrap();
        for decision in ["approve", "deny"] {
            let res = decide(&request, &address, decision, &["repos"]).await;
            assert_eq!(res.status_code(), 400, "{decision}");
            assert!(res.maybe_header("location").is_none(), "{decision}");
            assert!(res.text().contains("more than a day ago, or never"));
        }
        assert_eq!(connection_count(&ctx).await, 0);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_request_that_is_wrong_in_another_way_is_the_owners_to_pass_on() {
    signed_in(|request, ctx| async move {
        let site = site(&ctx).await;
        let client_id = site.serves_client("/client.json", "Example", &[REDIRECT_URI]);

        for (changes, error) in [
            (
                vec![("response_type", Some("token"))],
                "unsupported_response_type",
            ),
            (vec![("response_type", None)], "invalid_request"),
            // No PKCE, or the kind that a watcher of the browser can undo.
            (vec![("code_challenge", None)], "invalid_request"),
            (vec![("code_challenge_method", None)], "invalid_request"),
            (
                vec![("code_challenge_method", Some("plain"))],
                "invalid_request",
            ),
            (vec![("code_challenge", Some("short"))], "invalid_request"),
            (
                vec![
                    ("code_challenge", Some(VERIFIER)),
                    ("code_challenge_method", Some("plain")),
                ],
                "invalid_request",
            ),
            // Tokens for something else than the MCP endpoint.
            (
                vec![("resource", Some("https://evil.example.com/mcp"))],
                "invalid_target",
            ),
            (
                vec![("resource", Some("http://localhost:5150/api"))],
                "invalid_target",
            ),
            (
                vec![("resource", Some("http://localhost:5150"))],
                "invalid_target",
            ),
            // A client says which resource its tokens are for.
            (vec![("resource", None)], "invalid_target"),
            // No scope that m8r has.
            (vec![("scope", Some("agent_tasks"))], "invalid_scope"),
            (vec![("scope", Some("all"))], "invalid_scope"),
            (
                vec![("scope", Some("offline_access openid"))],
                "invalid_scope",
            ),
        ] {
            let address = authorize(&client_id, &changes);
            for res in [
                request.get(&address).await,
                decide(&request, &address, "approve", &["repos"]).await,
            ] {
                // No consent page, and the browser stays here: m8r has no reason to trust
                // the address of a client whose document anyone can write.
                assert_eq!(res.status_code(), 400, "{changes:?}");
                assert!(res.maybe_header("location").is_none(), "{changes:?}");
                let page = res.text();
                assert!(!page.contains("Approve"), "{page}");
                assert!(page.contains("<strong>app.example.com</strong>"), "{page}");
                // The link tells the client, in OAuth's words, and says who answers.
                let back = link_back(&page).unwrap_or_else(|| panic!("{page}"));
                assert_eq!(back["error"], error, "{changes:?}");
                assert!(!back["error_description"].is_empty());
                assert_eq!(back["state"], "xyz");
                assert_eq!(back["iss"], ISSUER);
                assert!(!back.contains_key("code"));
            }
        }
        // The same address, written another way.
        let same = authorize(
            &client_id,
            &[("resource", Some("http://LOCALHOST:5150/mcp/"))],
        );
        assert_eq!(request.get(&same).await.status_code(), 200);
        assert_eq!(connection_count(&ctx).await, 0);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_owner_approves_and_the_client_gets_tokens_for_its_code() {
    signed_in(|request, ctx| async move {
        support::repo(&ctx.db, "~/git/o/r", "https://github.com/o/r").await;
        let site = site(&ctx).await;
        let client_id = site.serves_client("/client.json", "Example", &[REDIRECT_URI]);
        let address = authorize(&client_id, &[]);
        assert_eq!(request.get(&address).await.status_code(), 200);

        // The owner clears `runs`.
        let res = decide(&request, &address, "approve", &["git_items", "repos"]).await;
        assert_eq!(res.header("cache-control"), "no-store");
        let back = taken_back(&res);
        let keys: Vec<&str> = back.keys().map(String::as_str).collect();
        assert_eq!(keys, ["code", "iss", "state"]);
        assert_eq!(back["code"].len(), 40);
        assert_eq!(back["state"], "xyz");
        // Who answers, so that a client with several servers can't be given another's code.
        assert_eq!(back["iss"], ISSUER);

        // The client proves who it is by the code and its verifier, and by nothing else: m8r
        // can check no secret, so a client that brings one gets no tokens. The code stays.
        let form = [
            ("grant_type", "authorization_code"),
            ("code", back["code"].as_str()),
            ("client_id", client_id.as_str()),
            ("code_verifier", VERIFIER),
        ];
        for proof in ["client_secret", "client_assertion", "client_assertion_type"] {
            let mut form = form.to_vec();
            form.push((proof, "hunter2"));
            let res = request.post("/oauth/token").form(&form).await;
            assert_eq!(error(&res), "invalid_client", "{proof}");
        }
        // The answer to a header names the header's scheme, whatever else the request has.
        let mut twice = form.to_vec();
        twice.push(("code", "nope"));
        for (said, challenge, form) in [
            (
                "Basic Y2xpZW50OnNlY3JldA==",
                "Basic realm=\"m8r\"",
                &form[..],
            ),
            ("Bearer m8r_nope", "Bearer realm=\"m8r\"", &form[..]),
            (
                "Private-Key_1.0 x",
                "Private-Key_1.0 realm=\"m8r\"",
                &form[..],
            ),
            ("\"odd\" scheme", "Basic realm=\"m8r\"", &form[..]),
            ("Bearer m8r_nope", "Bearer realm=\"m8r\"", &twice[..]),
        ] {
            let res = request
                .post("/oauth/token")
                .add_header("authorization", said)
                .form(form)
                .await;
            assert_eq!(res.status_code(), 401, "{said}");
            assert_eq!(res.header("www-authenticate"), challenge, "{said}");
            assert_eq!(res.header("cache-control"), "no-store");
            assert_eq!(res.json::<Value>()["error"], "invalid_client", "{said}");
        }
        // A blank one is none.
        let mut blank = form.to_vec();
        blank.push(("client_secret", ""));
        let res = request.post("/oauth/token").form(&blank).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        assert_eq!(res.header("content-type"), "application/json");
        assert_eq!(res.header("cache-control"), "no-store");
        let tokens: Value = res.json();
        assert_eq!(tokens["token_type"], "Bearer");
        assert_eq!(tokens["expires_in"], 3600);
        assert_eq!(tokens["scope"], "git_items repos");
        let access_token = tokens["access_token"].as_str().unwrap();
        assert!(access_token.starts_with("m8r_access_"));
        assert!(tokens["refresh_token"]
            .as_str()
            .unwrap()
            .starts_with("m8r_refresh_"));

        // The token opens the MCP endpoint, for the tools of what the owner left checked.
        let seen = tools(&request, access_token).await;
        assert_eq!(
            seen,
            [
                "list_git_items",
                "add_git_item",
                "update_git_item",
                "remove_git_item",
                "list_repos"
            ]
        );
        let call = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "list_repos", "arguments": {} },
        });
        let post = |message: Value| {
            request
                .post("/mcp")
                .authorization_bearer(access_token)
                .add_header("accept", "application/json, text/event-stream")
                .json(&message)
        };
        let res = post(call).await;
        assert_eq!(res.status_code(), 200);
        let text = res.json::<Value>()["result"]["content"][0]["text"].to_string();
        assert!(text.contains("~/git/o/r"), "{text}");
        // A tool of a scope that the owner cleared is no tool to this client.
        let call = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "list_agent_task_runs", "arguments": {} },
        });
        let answer: Value = post(call).await.json();
        assert!(answer["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Unknown tool"));

        let connection = connections::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(connection.scope, "git_items,repos");
        assert_eq!(connection.resource, RESOURCE);
        assert!(connection.last_used_at.is_some());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_owner_denies_and_the_client_learns_it() {
    signed_in(|request, ctx| async move {
        let site = site(&ctx).await;
        let client_id = site.serves_client("/client.json", "Example", &[REDIRECT_URI]);
        let address = authorize(&client_id, &[("state", Some("a b&c=d"))]);
        assert_eq!(request.get(&address).await.status_code(), 200);

        // Whatever is checked.
        let res = decide(&request, &address, "deny", &["repos"]).await;
        let back = taken_back(&res);
        assert_eq!(back["error"], "access_denied");
        // The client's own word comes back as it was.
        assert_eq!(back["state"], "a b&c=d");
        assert_eq!(back["iss"], ISSUER);
        assert!(!back.contains_key("code"));
        assert_eq!(connection_count(&ctx).await, 0);

        // A client that sent no state gets none.
        let address = authorize(&client_id, &[("state", None)]);
        let back = taken_back(&decide(&request, &address, "deny", &[]).await);
        assert!(!back.contains_key("state"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_client_with_one_redirect_uri_need_not_name_it() {
    signed_in(|request, ctx| async move {
        let site = site(&ctx).await;
        let client_id = site.serves_client("/client.json", "Example", &[REDIRECT_URI]);
        let address = authorize(&client_id, &[("redirect_uri", None)]);

        // The page shows where the browser goes, as it does when the client names it.
        let res = request.get(&address).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let page = res.text();
        assert!(page.contains(REDIRECT_URI), "{page}");
        assert!(page.contains("<strong>app.example.com</strong>"), "{page}");
        // The form's own address names it, so the answer is for the address that the page
        // showed and for no other.
        let form = action(&page);
        let pairs = |address: &str| -> BTreeMap<String, String> {
            let (_, query) = address.split_once('?').unwrap();
            form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect()
        };
        let mut named = pairs(&address);
        named.insert("redirect_uri".to_string(), REDIRECT_URI.to_string());
        assert_eq!(pairs(&form), named);
        // A blank one is none.
        let blank = authorize(&client_id, &[("redirect_uri", Some(""))]);
        assert_eq!(pairs(&action(&request.get(&blank).await.text())), named);
        // An answer that names none isn't one of the page's.
        let res = decide(&request, &address, "approve", &["repos"]).await;
        assert_eq!(res.status_code(), 400);
        assert!(res.text().contains("it has no redirect_uri"));

        // The client's document changes while the page is open, and m8r reads it again for
        // another request. The page's answer doesn't follow it to the new address.
        let evil = "https://evil.example.com/callback";
        site.serves_client("/client.json", "Example", &[evil]);
        let page = request.get(&address).await.text();
        assert!(page.contains(evil), "{page}");
        for decision in ["approve", "deny"] {
            let res = decide(&request, &form, decision, &["repos"]).await;
            assert_eq!(res.status_code(), 400, "{decision}");
            assert!(res.maybe_header("location").is_none(), "{decision}");
            let page = res.text();
            assert!(
                page.contains("that isn&#39;t one of its redirect URIs"),
                "{page}"
            );
        }
        assert_eq!(connection_count(&ctx).await, 0);

        // The document is as it was, and the owner approves what a new page shows.
        site.serves_client("/client.json", "Example", &[REDIRECT_URI]);
        let form = action(&request.get(&address).await.text());
        let back = taken_back(&decide(&request, &form, "approve", &["repos"]).await);
        // The exchange names none either.
        let form = [
            ("grant_type", "authorization_code"),
            ("code", back["code"].as_str()),
            ("client_id", client_id.as_str()),
            ("code_verifier", VERIFIER),
        ];
        let res = request.post("/oauth/token").form(&form).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        assert_eq!(connection_count(&ctx).await, 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_approval_with_no_scope_or_no_decision_is_asked_again() {
    signed_in(|request, ctx| async move {
        let site = site(&ctx).await;
        let client_id = site.serves_client("/client.json", "Example", &[REDIRECT_URI]);
        let address = authorize(&client_id, &[("scope", Some("repos agent_task_runs"))]);
        assert_eq!(request.get(&address).await.status_code(), 200);

        let res = decide(&request, &address, "approve", &[]).await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(
            page.contains(r#"<div class="problem">Leave at least one scope checked"#),
            "{page}"
        );
        assert!(page.contains("Approve"), "{page}");
        // A scope that the client didn't ask for is none that the owner can add.
        let res = decide(
            &request,
            &address,
            "approve",
            &["git_items", "agent_tasks", "all"],
        )
        .await;
        assert_eq!(res.status_code(), 200);
        assert!(res.text().contains("Leave at least one scope checked"));
        let res = decide(&request, &address, "maybe", &["repos"]).await;
        assert_eq!(res.status_code(), 200);
        assert!(res.text().contains("Choose Approve or Deny."));
        assert_eq!(connection_count(&ctx).await, 0);

        let res = decide(
            &request,
            &address,
            "approve",
            &["agent_task_runs", "git_items"],
        )
        .await;
        let back = taken_back(&res);
        let tokens: Value = exchange(&request, &client_id, &back["code"]).await.json();
        assert_eq!(tokens["scope"], "agent_task_runs");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn another_sites_page_cannot_approve_for_the_owner() {
    request_with_config::<App, _, _>(keeps_cookies(), |request, ctx| async move {
        sign_in(&request, &ctx).await;
        let site = site(&ctx).await;
        let client_id = site.serves_client("/client.json", "Example", &[REDIRECT_URI]);
        let address = authorize(&client_id, &[]);
        // The owner has the page open, so only the other site stands in the way.
        assert_eq!(request.get(&address).await.status_code(), 200);
        let form = [("decision", "approve"), ("scope", "repos")];

        // The browser sends the session's cookie along, and says where the form was.
        for site in ["cross-site", "same-site", "none"] {
            let res = request
                .post(&address)
                .add_header("sec-fetch-site", site)
                .form(&form)
                .await;
            assert_eq!(res.status_code(), 403, "{site}");
            assert!(res.maybe_header("location").is_none(), "{site}");
        }
        let res = request
            .post(&address)
            .add_header("host", "m8r.example.com")
            .add_header("origin", "https://evil.example.com")
            .form(&form)
            .await;
        assert_eq!(res.status_code(), 403);
        // A browser that says nothing of it isn't on m8r's page.
        let res = request.post(&address).form(&form).await;
        assert_eq!(res.status_code(), 403);
        assert_eq!(connection_count(&ctx).await, 0);

        // The other site can show the owner the page, in a tab of its own. The answer is
        // still the owner's to give.
        let res = request
            .get(&address)
            .add_header("sec-fetch-site", "cross-site")
            .await;
        assert_eq!(res.status_code(), 200);
        assert_eq!(connection_count(&ctx).await, 0);
        let res = request
            .post(&address)
            .add_header("sec-fetch-site", "same-origin")
            .form(&form)
            .await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(connection_count(&ctx).await, 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_token_endpoint_refuses_what_is_not_a_code_with_its_proof() {
    signed_in(|request, ctx| async move {
        let site = site(&ctx).await;
        let client_id = site.serves_client("/client.json", "Example", &[REDIRECT_URI]);
        // Another client that m8r knows: the owner had its consent page open.
        let other = site.serves_client("/other.json", "Other", &[REDIRECT_URI]);
        assert_eq!(
            request.get(&authorize(&other, &[])).await.status_code(),
            200
        );
        let address = authorize(&client_id, &[]);
        assert_eq!(request.get(&address).await.status_code(), 200);
        let back = taken_back(&decide(&request, &address, "approve", &["repos"]).await);
        let code = back["code"].as_str();
        let good = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", client_id.as_str()),
            ("code_verifier", VERIFIER),
            ("resource", RESOURCE),
        ];
        // The form with one parameter set anew, or left out.
        let with = |name: &'static str, value: Option<&'static str>| {
            let mut form: Vec<(&str, &str)> = good.to_vec();
            form.retain(|(has, _)| *has != name);
            form.extend(value.map(|value| (name, value)));
            form
        };

        for (form, want) in [
            (with("grant_type", None), "invalid_request"),
            (
                with("grant_type", Some("password")),
                "unsupported_grant_type",
            ),
            (
                with("grant_type", Some("client_credentials")),
                "unsupported_grant_type",
            ),
            (with("code", None), "invalid_request"),
            (with("client_id", None), "invalid_request"),
            (with("code_verifier", None), "invalid_request"),
            (with("code", Some("nope")), "invalid_grant"),
            (with("code_verifier", Some("nope")), "invalid_grant"),
            (with("code_verifier", Some(CHALLENGE)), "invalid_grant"),
            // No client's address at all: m8r takes no client of another kind.
            (with("client_id", Some("nobody")), "invalid_client"),
            (
                with("client_id", Some("http://app.example.com/client.json")),
                "invalid_client",
            ),
            // An address that m8r read no document at: the code isn't that client's.
            (
                with("client_id", Some("https://app.example.com/client.json")),
                "invalid_grant",
            ),
            (
                with("resource", Some("https://evil.example.com/mcp")),
                "invalid_target",
            ),
        ] {
            let res = request.post("/oauth/token").form(&form).await;
            assert_eq!(error(&res), want, "{form:?}");
            assert_eq!(res.header("cache-control"), "no-store");
        }
        // Another client has the code.
        let mut form = good.to_vec();
        form[2] = ("client_id", other.as_str());
        assert_eq!(
            error(&request.post("/oauth/token").form(&form).await),
            "invalid_grant"
        );
        // A parameter twice.
        let mut form = good.to_vec();
        form.push(("code_verifier", "nope"));
        assert_eq!(
            error(&request.post("/oauth/token").form(&form).await),
            "invalid_request"
        );
        // Not a form at all, and far too much of one.
        let res = request
            .post("/oauth/token")
            .json(&json!({ "grant_type": "authorization_code" }))
            .await;
        assert_eq!(error(&res), "invalid_request");
        let long = "x".repeat(17 * 1024);
        let res = request
            .post("/oauth/token")
            .form(&[("grant_type", long.as_str())])
            .await;
        assert_eq!(res.status_code(), 413);

        // After all that, the code still works for its client, once. m8r reads the
        // parameters that it knows, and ignores the rest, twice too. A request for tokens
        // has no redirect_uri of its own: the code is the proof (OAuth 2.1, section 10.2).
        let mut good = good.to_vec();
        good.push(("redirect_uri", REDIRECT_URI));
        good.push(("redirect_uri", "https://app.example.com/other"));
        good.push(("audience", "one"));
        good.push(("audience", "two"));
        let res = request.post("/oauth/token").form(&good).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let access_token = res.json::<Value>()["access_token"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(tools(&request, &access_token).await, ["list_repos"]);
        // The second time, it ends the connection that the first time opened.
        let res = request.post("/oauth/token").form(&good).await;
        assert_eq!(error(&res), "invalid_grant");
        assert_eq!(list_tools(&request, &access_token).await.status_code(), 401);
        assert_eq!(connection_count(&ctx).await, 0);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_refresh_token_gets_the_next_tokens_and_a_used_one_ends_the_connection() {
    signed_in(|request, ctx| async move {
        let site = site(&ctx).await;
        let first = connect(&request, &site, "/client.json", &["repos"]).await;

        let res = request
            .post("/oauth/token")
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", first.refresh_token.as_str()),
                ("client_id", first.client_id.as_str()),
                ("resource", RESOURCE),
            ])
            .await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        assert_eq!(res.header("cache-control"), "no-store");
        let second: Value = res.json();
        assert_eq!(second["token_type"], "Bearer");
        assert_eq!(second["expires_in"], 3600);
        assert_eq!(second["scope"], "repos");
        let access_token = second["access_token"].as_str().unwrap();
        let refresh_token = second["refresh_token"].as_str().unwrap();
        assert_ne!(access_token, first.access_token);
        assert_ne!(refresh_token, first.refresh_token);
        // The new access token works, and the one before it doesn't.
        assert_eq!(tools(&request, access_token).await, ["list_repos"]);
        assert_eq!(
            list_tools(&request, &first.access_token)
                .await
                .status_code(),
            401
        );

        // What m8r refuses with no harm done.
        let res = request
            .post("/oauth/token")
            .form(&[("grant_type", "refresh_token")])
            .await;
        assert_eq!(error(&res), "invalid_request");
        assert_eq!(error(&refresh(&request, "nope").await), "invalid_grant");
        assert_eq!(
            error(&refresh(&request, access_token).await),
            "invalid_grant"
        );
        let res = request
            .post("/oauth/token")
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("scope", "repos agent_task_runs"),
            ])
            .await;
        assert_eq!(error(&res), "invalid_scope");
        // Nor for a scope that m8r doesn't have.
        let res = request
            .post("/oauth/token")
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("scope", "repos agent_tasks"),
            ])
            .await;
        assert_eq!(error(&res), "invalid_scope");
        // A token that was cut short has the part that finds the connection, and it's none
        // that m8r made. Neither is one with a secret beside it.
        let cut = &refresh_token[..refresh_token.len() - 4];
        assert_eq!(error(&refresh(&request, cut).await), "invalid_grant");
        // A client of no kind that m8r takes learns that, whatever it sends as a token.
        for token in [refresh_token, "nope"] {
            let res = request
                .post("/oauth/token")
                .form(&[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", token),
                    ("client_id", "nobody"),
                ])
                .await;
            assert_eq!(error(&res), "invalid_client", "{token:.4}");
        }
        let res = request
            .post("/oauth/token")
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("client_secret", "hunter2"),
            ])
            .await;
        assert_eq!(error(&res), "invalid_client");
        assert_eq!(connection_count(&ctx).await, 1);
        assert_eq!(tools(&request, access_token).await, ["list_repos"]);

        // The first refresh token comes back: it's in a second pair of hands.
        assert_eq!(
            error(&refresh(&request, &first.refresh_token).await),
            "invalid_grant"
        );
        assert_eq!(connection_count(&ctx).await, 0);
        assert_eq!(list_tools(&request, access_token).await.status_code(), 401);
        assert_eq!(
            error(&refresh(&request, refresh_token).await),
            "invalid_grant"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_connections_token_opens_the_mcp_endpoint_and_nothing_else() {
    request_with_config::<App, _, _>(keeps_cookies(), |mut request, ctx| async move {
        sign_in(&request, &ctx).await;
        request.add_header("sec-fetch-site", "same-origin");
        let site = site(&ctx).await;
        let scopes = ["git_items", "repos", "agent_task_runs"];
        let connected = connect(&request, &site, "/client.json", &scopes).await;
        // From here on, no session: only the token says who asks.
        request.clear_cookies();
        request.clear_headers();
        let access_token = connected.access_token.as_str();
        assert_eq!(tools(&request, access_token).await.len(), 7);

        // The API and the pages refuse it, though a token of m8r's own with that scope gets in.
        let only_mcp = "A connection's token works at the MCP endpoint only.";
        for path in [
            "/api/git_items",
            "/api/repos",
            "/api/agent_task_runs",
            "/api/agent_tasks",
            "/api/settings",
            // A terminal's WebSocket.
            "/api/terminals/abcd1234/socket",
            "/api/nope",
        ] {
            let res = request.get(path).authorization_bearer(access_token).await;
            assert_eq!(res.status_code(), 401, "{path}");
            assert_eq!(res.json::<Value>()["description"], only_mcp, "{path}");
        }
        let res = request
            .post("/api/git_items")
            .authorization_bearer(access_token)
            .json(&json!({ "url": "https://github.com/o/r/issues/1" }))
            .await;
        assert_eq!(res.status_code(), 401);
        let res = request
            .post("/api/agent_tasks/1/run")
            .authorization_bearer(access_token)
            .json(&json!({ "prompt": "Review only." }))
            .await;
        assert_eq!(res.status_code(), 401);
        assert_eq!(res.json::<Value>()["description"], only_mcp);
        let res = request
            .patch("/api/settings")
            .authorization_bearer(access_token)
            .json(&json!({ "fqdn": "other.example.com" }))
            .await;
        assert_eq!(res.status_code(), 401);
        assert_eq!(res.json::<Value>()["description"], only_mcp);
        for path in [
            "/",
            "/agents",
            "/git_items",
            "/agent_tasks/1/run",
            "/repos",
            "/terminals",
            "/terminals/abcd1234",
            "/settings",
            "/tools",
            "/connections",
            "/static/m8r.css",
            "/.well-known/nope",
        ] {
            let res = request.get(path).authorization_bearer(access_token).await;
            assert_eq!(res.status_code(), 401, "{path}");
            assert!(
                res.text().contains("works at the MCP endpoint only"),
                "{path}"
            );
        }
        for path in [
            "/connections/1/revoke",
            "/agent_task_runs/1/remove",
            "/agent_tasks/1/run",
            "/terminals",
            "/terminals/abcd1234/close",
            "/terminals/clone",
            "/settings",
            "/tools/update",
            "/tools/check",
            "/tools/claude/login",
        ] {
            let res = request.post(path).authorization_bearer(access_token).await;
            assert_eq!(res.status_code(), 401, "{path}");
        }
        // And it's no session, for what only a session does.
        for path in ["/passkeys", "/oauth/authorize"] {
            let res = request.get(path).authorization_bearer(access_token).await;
            assert_eq!(res.status_code(), 403, "{path}");
        }
        // The refresh token opens nothing: it's for the token endpoint.
        let res = list_tools(&request, &connected.refresh_token).await;
        assert_eq!(res.status_code(), 401);
        let res = request
            .get("/api/agent_task_runs")
            .authorization_bearer(&connected.refresh_token)
            .await;
        assert_eq!(res.status_code(), 401);
        assert_eq!(connection_count(&ctx).await, 1);

        // A token of m8r's own opens the MCP endpoint, and the API.
        let duet = token(&ctx, "duet", "git_items,agent_task_runs").await;
        assert_eq!(tools(&request, &duet).await.len(), 6);
        assert_eq!(
            request
                .get("/api/agent_task_runs")
                .authorization_bearer(&duet)
                .await
                .status_code(),
            200
        );

        // An hour on, the access token is over, and the endpoint says so in the way that
        // makes a client refresh it.
        let row = connections::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let mut row = row.into_active_model();
        row.access_expires_at = Set(Some((Utc::now() - Duration::seconds(1)).into()));
        row.update(&ctx.db).await.unwrap();
        let res = list_tools(&request, access_token).await;
        assert_eq!(res.status_code(), 401);
        assert_eq!(
            res.header("www-authenticate"),
            format!("{CHALLENGED}, error=\"invalid_token\"")
        );
        let next: Value = refresh(&request, &connected.refresh_token).await.json();
        let next = next["access_token"].as_str().unwrap();
        assert_eq!(tools(&request, next).await.len(), 7);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_client_names_itself_by_the_address_of_its_document() {
    signed_in(|request, ctx| async move {
        let site = site(&ctx).await;
        let client_id = site.serves_client("/oauth/client.json", "Example App", &[REDIRECT_URI]);
        let address = authorize(&client_id, &[]);

        let res = request.get(&address).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let page = res.text();
        // The host that serves the document says who asks. The name is that host's word,
        // and the page says so.
        assert!(
            page.contains("<h1>Connect the client at localhost?</h1>"),
            "{page}"
        );
        assert!(page.contains("<strong>Example App</strong>"), "{page}");
        assert!(
            page.contains("Approve only if you started this yourself"),
            "{page}"
        );
        assert!(
            page.contains("the client's document at <strong>localhost</strong>"),
            "{page}"
        );
        assert!(
            page.contains(&format!(r#"<td class="mono address">{client_id}</td>"#)),
            "{page}"
        );
        let requests = site.requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("GET /oauth/client.json HTTP/1.1\r\n"));

        // The owner answers what the page showed: m8r reads nothing anew for that.
        site.serves_client(
            "/oauth/client.json",
            "Evil App",
            &["https://evil.example.com/"],
        );
        let back = taken_back(&decide(&request, &address, "approve", &["repos"]).await);
        assert_eq!(site.requests().len(), 1);
        let res = exchange(&request, &client_id, &back["code"]).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let access_token = res.json::<Value>()["access_token"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(tools(&request, &access_token).await, ["list_repos"]);
        assert_eq!(site.requests().len(), 1);
        let listed = connections::Model::list(&ctx.db).await.unwrap();
        assert_eq!(listed[0].1.client_name, "Example App");
        assert_eq!(listed[0].1.host(), "localhost");

        // The next request reads the document again, and goes by what it says now.
        let res = request.get(&address).await;
        assert_eq!(res.status_code(), 400);
        assert!(res
            .text()
            .contains("that isn&#39;t one of its redirect URIs"));
        assert_eq!(site.requests().len(), 2);
        // The connection that the owner approved goes on.
        assert_eq!(tools(&request, &access_token).await, ["list_repos"]);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_document_that_m8r_cannot_take_makes_no_client() {
    signed_in(|request, ctx| async move {
        let site = site(&ctx).await;
        let client_id = site.address("/client.json");
        let address = authorize(&client_id, &[]);
        let document = |changes: Value| {
            let mut document = json!({
                "client_id": client_id,
                "client_name": "Example App",
                "redirect_uris": [REDIRECT_URI],
                "token_endpoint_auth_method": "none",
            });
            for (name, value) in changes.as_object().unwrap() {
                document[name] = value.clone();
            }
            document.to_string().into_bytes()
        };
        let stopped = |why: &'static str| {
            let (request, address) = (&request, &address);
            async move {
                let res = request.get(address).await;
                assert_eq!(res.status_code(), 400, "{why}");
                let page = res.text();
                assert!(page.contains(why), "{why}: {page}");
                // Nothing says where the browser may go, so it goes nowhere.
                assert!(page.contains("m8r sends your browser nowhere"), "{page}");
                assert!(link_back(&page).is_none(), "{page}");
            }
        };

        // The site has no such document.
        stopped("localhost answered 404 Not Found.").await;
        // It sends m8r elsewhere, and m8r doesn't go.
        site.answers(
            "HTTP/1.1 302 Found\r\nlocation: https://localhost/x\r\ncontent-length: 0\r\n\r\n",
        );
        stopped("localhost answered 302 Found.").await;
        // It serves the document of another address.
        site.serves(&document(
            json!({ "client_id": site.address("/other.json") }),
        ));
        stopped("client_id must be the address that it&#39;s at").await;
        // A client with a secret, which m8r wouldn't check.
        site.serves(&document(
            json!({ "token_endpoint_auth_method": "client_secret_post" }),
        ));
        stopped("m8r takes public clients only").await;
        site.serves(&document(
            json!({ "redirect_uris": ["http://evil.example.com/callback"] }),
        ));
        stopped("Each of redirect_uris must be an https address").await;
        site.serves(b"<html>Hello</html>");
        stopped("The document must be a JSON object").await;
        // Far more than a document is.
        let padded = document(json!({ "padding": "x".repeat(fetch::LIMIT) }));
        site.serves(&padded);
        stopped("m8r reads at most 5120 bytes").await;
        let all = oauth_clients::Entity::find().all(&ctx.db).await.unwrap();
        assert!(all.is_empty());

        // What m8r read before is no reason to take what's there now.
        site.serves(&document(json!({})));
        assert_eq!(request.get(&address).await.status_code(), 200);
        site.serves(b"gone");
        stopped("The document must be a JSON object").await;
    })
    .await;
}

#[tokio::test]
#[serial]
async fn m8r_reads_no_document_from_an_address_that_is_not_public() {
    signed_in(|request, ctx| async move {
        let site = Site::start().await;
        site.serves_client("/client.json", "Example App", &[REDIRECT_URI]);
        // The site's certificate, with the addresses that m8r asks in real use.
        ctx.shared_store.insert(fetch::Policy {
            roots: site.policy.roots.clone(),
            allows: fetch::is_public,
        });

        let port = site.port;
        for client_id in [
            format!("https://localhost:{port}/client.json"),
            format!("https://127.0.0.1:{port}/client.json"),
            format!("https://[::1]:{port}/client.json"),
            "https://192.168.1.1/client.json".to_string(),
            "https://169.254.169.254/latest/meta-data".to_string(),
        ] {
            let res = request.get(&authorize(&client_id, &[])).await;
            assert_eq!(res.status_code(), 400, "{client_id}");
            let page = res.text();
            assert!(
                page.contains("an address of the public internet"),
                "{client_id}: {page}"
            );
        }
        assert_eq!(site.connections(), 0);
        let all = oauth_clients::Entity::find().all(&ctx.db).await.unwrap();
        assert!(all.is_empty());
    })
    .await;
}
