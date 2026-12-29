use chrono::{Duration, Utc};
use loco_rs::prelude::*;
use m8r::{
    app::App,
    models::{
        connections::{self, Approval},
        oauth_clients::{self, document, Metadata, Model, UNUSED},
    },
};
use serde_json::{json, Value};
use serial_test::serial;

/// Where the client's document is in these tests: its `client_id`.
const ADDRESS: &str = "https://app.example.com/client.json";

/// What the document at `address` says, with these redirect URIs.
fn said(address: &str, redirect_uris: &[&str]) -> Value {
    json!({
        "client_id": address,
        "client_name": "Example",
        "redirect_uris": redirect_uris,
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    })
}

/// m8r reads `said` at `address`: the client that it keeps, or why it keeps none.
async fn fetched(db: &DatabaseConnection, address: &str, said: &Value) -> Result<Model, String> {
    let kept = Model::fetched(db, address, said.to_string().as_bytes()).await;
    kept.unwrap()
}

/// The client whose document at `address` has these redirect URIs.
async fn client(db: &DatabaseConnection, address: &str, redirect_uris: &[&str]) -> Model {
    let kept = fetched(db, address, &said(address, redirect_uris)).await;
    kept.unwrap()
}

/// Give a client a connection, as the owner's approval does.
async fn connect(db: &DatabaseConnection, client: &Model) {
    let approval = Approval {
        client,
        requested: None,
        granted: &["repos".to_string()],
        resource: "https://m8r.example.com/mcp",
        redirect_uri: client.redirect_uris().next().unwrap(),
        code_challenge: "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
    };
    connections::Model::approve(db, &approval)
        .await
        .unwrap()
        .unwrap();
}

/// Make m8r's last read of a client's document older.
async fn age(db: &DatabaseConnection, client: &Model, by: Duration) {
    let mut row = client.clone().into_active_model();
    row.updated_at = Set((Utc::now() - by).into());
    row.update(db).await.unwrap();
}

async fn client_ids(db: &DatabaseConnection) -> Vec<String> {
    let all = oauth_clients::Entity::find()
        .order_by_asc(oauth_clients::Column::Id)
        .all(db)
        .await
        .unwrap();
    all.into_iter().map(|client| client.client_id).collect()
}

#[tokio::test]
#[serial]
async fn a_client_is_what_m8r_last_read_of_its_document() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;

    let mut first = said(
        ADDRESS,
        &[
            "https://app.example.com/callback",
            "http://localhost:3000/callback",
        ],
    );
    first["client_name"] = json!("  Example  ");
    // What m8r doesn't keep is no reason to refuse.
    first["application_type"] = json!("native");
    first["logo_uri"] = json!("https://app.example.com/logo.png");
    first["grant_types"] = json!([
        "authorization_code",
        "refresh_token",
        "urn:ietf:params:oauth:grant-type:jwt-bearer"
    ]);
    let client = fetched(db, ADDRESS, &first).await.unwrap();
    assert_eq!(client.client_id, ADDRESS);
    assert_eq!(client.client_name, "Example");
    assert_eq!(
        client.redirect_uris().collect::<Vec<_>>(),
        [
            "https://app.example.com/callback",
            "http://localhost:3000/callback"
        ]
    );
    // The host of the document's address says whose the client is.
    assert_eq!(client.host(), "app.example.com");
    let found = Model::of(db, ADDRESS).await.unwrap().unwrap();
    assert_eq!(found, client);
    let other = Model::of(db, "https://app.example.com/other.json").await;
    assert!(other.unwrap().is_none());

    // The next read of the document takes the place of this one, in the same row.
    let mut next = said(ADDRESS, &["http://localhost/callback"]);
    next["client_name"] = json!("Example 2");
    let again = fetched(db, ADDRESS, &next).await.unwrap();
    assert_eq!(again.id, client.id);
    assert_eq!(again.client_name, "Example 2");
    assert_eq!(client_ids(db).await, [ADDRESS]);

    // A document that m8r doesn't take leaves the last read as it was.
    let bad = said(ADDRESS, &["http://evil.example.com/callback"]);
    assert!(fetched(db, ADDRESS, &bad).await.is_err());
    let found = Model::of(db, ADDRESS).await.unwrap().unwrap();
    assert_eq!(found.redirect_uris, "http://localhost/callback");
}

#[tokio::test]
#[serial]
async fn m8r_takes_the_documents_that_claude_serves() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;

    // As claude.ai served them on 2026-12-28: the one of claude.ai and Claude's apps, and
    // the one of Claude Code, which listens on a port of the computer that it runs on.
    let web = "https://claude.ai/oauth/mcp-oauth-client-metadata";
    let said = json!({
        "client_id": web,
        "client_name": "Claude",
        "client_uri": "https://claude.ai",
        "redirect_uris": ["https://claude.ai/api/mcp/auth_callback"],
        "grant_types": [
            "authorization_code",
            "refresh_token",
            "urn:ietf:params:oauth:grant-type:jwt-bearer"
        ],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    assert_eq!(document(web).unwrap().as_str(), web);
    let client = fetched(db, web, &said).await.unwrap();
    assert_eq!(client.client_name, "Claude");
    assert_eq!(client.host(), "claude.ai");
    assert!(client.redirects_to("https://claude.ai/api/mcp/auth_callback"));
    assert_eq!(
        client.only_redirect_uri(),
        Some("https://claude.ai/api/mcp/auth_callback")
    );

    let code = "https://claude.ai/oauth/claude-code-client-metadata";
    let said = json!({
        "client_id": code,
        "client_name": "Claude Code",
        "client_uri": "https://claude.ai",
        "redirect_uris": ["http://localhost/callback", "http://127.0.0.1/callback"],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "application_type": "native",
        "token_endpoint_auth_method": "none",
    });
    assert_eq!(document(code).unwrap().as_str(), code);
    let client = fetched(db, code, &said).await.unwrap();
    assert_eq!(client.client_name, "Claude Code");
    assert_eq!(client.host(), "claude.ai");
    // Whatever port it got, under either name of the computer.
    assert!(client.redirects_to("http://localhost:49152/callback"));
    assert!(client.redirects_to("http://127.0.0.1:8080/callback"));
    assert!(!client.redirects_to("http://localhost:49152/other"));
    assert!(!client.redirects_to("http://[::1]:49152/callback"));
    assert_eq!(client.only_redirect_uri(), None);
}

#[tokio::test]
#[serial]
async fn m8r_takes_no_document_that_sends_the_browser_where_it_must_not_go() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;

    for bad in [
        json!([]),
        // Not HTTPS, and not on the computer itself.
        json!(["http://app.example.com/callback"]),
        json!(["http://localhost.example.com/callback"]),
        json!(["http://127.0.0.1.example.com/callback"]),
        json!(["http://192.168.1.10/callback"]),
        // The MCP specification allows no scheme of an app's own.
        json!(["com.example.app:/callback"]),
        json!(["javascript:alert(1)"]),
        json!(["data:text/html,hello"]),
        json!(["/callback"]),
        json!(["not an address"]),
        json!([""]),
        // What a browser would read another way than m8r.
        json!(["https://app.example.com/callback#fragment"]),
        json!(["https://user@app.example.com/callback"]),
        json!(["https://user:secret@app.example.com/callback"]),
        json!(["https://app.example.com/call back"]),
        json!(["https://app.example.com/callback\nhttps://evil.example.com/"]),
        json!(["https://app.example.com/call\tback"]),
        json!(["https://app.example.com\\callback"]),
        json!(["http://localhost\\callback"]),
        // A path that reads another way than it's written.
        json!(["https://app.example.com/\u{202e}kcabllac"]),
        json!(["https://app.example.com/\u{2066}callback"]),
        // m8r compares the text, so the scheme is in the one form.
        json!(["HTTPS://app.example.com/callback"]),
        json!(["https:app.example.com/callback"]),
        json!(["http:/localhost/callback"]),
        // A name of m8r's answer in the query would be there twice.
        json!(["https://app.example.com/callback?code=mine"]),
        json!(["https://app.example.com/callback?state=mine"]),
        json!(["https://app.example.com/callback?iss=https://evil.example.com"]),
        json!(["https://app.example.com/callback?a=1&error=access_denied"]),
        json!(["http://localhost/callback?error_description=mine"]),
        json!(["https://app.example.com/callback?error_uri=mine"]),
        // One bad address spoils the list.
        json!([
            "https://app.example.com/callback",
            "http://evil.example.com/"
        ]),
    ] {
        let mut document = said(ADDRESS, &[]);
        document["redirect_uris"] = bad.clone();
        let why = fetched(db, ADDRESS, &document).await.unwrap_err();
        assert!(why.contains("redirect_uris"), "{bad}: {why}");
    }
    assert!(client_ids(db).await.is_empty());

    // Each of these is fine.
    for good in [
        "https://app.example.com/callback",
        "https://app.example.com:8443/callback?from=m8r",
        "https://app.example.com/callback?codes=1&estate=2",
        "http://localhost/callback",
        "http://localhost:8080/callback",
        "http://127.0.0.1:8080/callback",
        "http://[::1]:8080/callback",
    ] {
        let kept = fetched(db, ADDRESS, &said(ADDRESS, &[good])).await;
        assert!(kept.is_ok(), "{good}");
    }
}

#[tokio::test]
#[serial]
async fn m8r_takes_no_document_that_it_cannot_work_with() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let good = said(ADDRESS, &["https://app.example.com/callback"]);
    let with = |name: &str, value: Value| {
        let mut said = good.clone();
        said[name] = value;
        said
    };

    for bad in [
        // Another address could serve a copy of a client's document.
        with("client_id", json!("https://app.example.com/other.json")),
        with("client_id", json!("https://app.example.com/client.json/")),
        with("client_id", Value::Null),
        // The page names the client by the document's word.
        with("client_name", json!("")),
        with("client_name", json!("   ")),
        with("client_name", Value::Null),
        with("client_name", json!("x".repeat(101))),
        with("client_name", json!("two\nlines")),
        // A name that reads another way than it's written.
        with("client_name", json!("Claude\u{202e}edoC")),
        with("client_name", json!("\u{2066}Claude")),
        // m8r checks no secret and no key, so it takes no client that says it has one.
        with("token_endpoint_auth_method", json!("client_secret_post")),
        with("token_endpoint_auth_method", json!("client_secret_basic")),
        with("token_endpoint_auth_method", json!("private_key_jwt")),
        with("client_secret", json!("hunter2")),
        with("client_secret_expires_at", json!(0)),
        // With any value: a document has neither.
        with("client_secret", Value::Null),
        with("client_secret_expires_at", Value::Null),
        // m8r gives a code, and tokens for a code. A client that wants another flow gets none.
        with("grant_types", json!(["client_credentials"])),
        with("grant_types", json!([])),
        with("response_types", json!(["token"])),
    ] {
        assert!(fetched(db, ADDRESS, &bad).await.is_err(), "{bad}");
    }
    // What isn't the JSON that a document is.
    for bad in [
        "",
        "client_name=Example",
        "<html>Not found</html>",
        "[]",
        r#"{"redirect_uris": "https://app.example.com/callback"}"#,
        r#"{"redirect_uris": [1]}"#,
        r#"{"client_name": 1, "redirect_uris": []}"#,
        // The values in the fields' order are no object.
        r#"[null, "Example", ["https://app.example.com/callback"], null, null, null]"#,
        r#"  [null, "Example", ["https://app.example.com/callback"]]"#,
        // A name twice.
        r#"{"client_name": "Example", "client_name": "Claude", "redirect_uris": []}"#,
    ] {
        assert!(Metadata::read(bad.as_bytes()).is_err(), "{bad}");
        let kept = Model::fetched(db, ADDRESS, bad.as_bytes()).await;
        assert!(kept.unwrap().is_err(), "{bad}");
    }
    // serde alone would take the list, which is why `read` looks first.
    let list = r#"[null, "Example", ["https://app.example.com/callback"], null, null, null]"#;
    assert!(serde_json::from_str::<Metadata>(list).is_ok());
    assert!(client_ids(db).await.is_empty());

    assert!(fetched(db, ADDRESS, &good).await.is_ok());
    // A document that says nothing of how the client proves itself has a public client.
    let silent = with("token_endpoint_auth_method", Value::Null);
    assert!(fetched(db, ADDRESS, &silent).await.is_ok());
    // A hundred characters fit, whatever their bytes.
    let long = with("client_name", json!("é".repeat(100)));
    assert!(fetched(db, ADDRESS, &long).await.is_ok());
}

#[tokio::test]
#[serial]
async fn the_browser_goes_back_only_to_an_address_of_the_client() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let uris = [
        "https://app.example.com/callback",
        "http://localhost/callback",
        "http://127.0.0.1:7777/other",
    ];
    let client = client(db, ADDRESS, &uris).await;

    for mine in [
        "https://app.example.com/callback",
        "http://localhost/callback",
        // A native client listens on the port that it gets (RFC 8252).
        "http://localhost:51234/callback",
        "http://127.0.0.1:7777/other",
        "http://127.0.0.1:1/other",
        "http://127.0.0.1/other",
    ] {
        assert!(client.redirects_to(mine), "{mine}");
    }
    for other in [
        // Letter for letter, where it isn't the computer itself.
        "https://app.example.com/callback/",
        "https://app.example.com/Callback",
        "https://app.example.com/callback?next=https://evil.example.com",
        "https://app.example.com:8443/callback",
        "https://APP.example.com/callback",
        "http://app.example.com/callback",
        "https://app.example.com.evil.example.com/callback",
        "https://evil.example.com/callback",
        // On the computer itself, only the port is free.
        "http://localhost:51234/other",
        "http://localhost:51234/callback?x=1",
        "http://localhost:51234/callback#x",
        "https://localhost:51234/callback",
        "http://127.0.0.1:51234/callback",
        "http://[::1]:51234/callback",
        "http://localhost.evil.example.com:51234/callback",
        "http://localhost@evil.example.com/callback",
        // The rest is the same letter for letter, though a browser would read these as the
        // client's own address.
        "http://LOCALHOST:51234/callback",
        "HTTP://localhost:51234/callback",
        "http://localhost:51234/x/../callback",
        "http://localhost:51234/./callback",
        "http://localhost:51234\\callback",
        "http://local\thost:51234/callback",
        "http://localhost:51234/callback ",
        "http://localhost:51234/callback?",
        "http://user@localhost:51234/callback",
        "http://127.1:7777/other",
        "http://0x7f.0.0.1:7777/other",
        "http://2130706433:7777/other",
        // No port at all.
        "http://localhost:51234:1/callback",
        "http://localhost:99999/callback",
        "http://localhost:port/callback",
        "",
    ] {
        assert!(!client.redirects_to(other), "{other}");
    }
    // Three addresses: the client must say which one it means.
    assert_eq!(client.only_redirect_uri(), None);

    // The same with an IPv6 address, whose own `:` starts no port.
    let native = "https://app.example.com/native.json";
    let client = self::client(db, native, &["http://[::1]/callback"]).await;
    assert_eq!(client.only_redirect_uri(), Some("http://[::1]/callback"));
    // An answer that goes there is on the computer that the browser runs on.
    for local in [
        "http://[::1]:51234/callback",
        "http://localhost/callback",
        "http://127.0.0.1:8080/",
    ] {
        assert!(oauth_clients::is_local(local), "{local}");
    }
    for other in [
        "https://app.example.com/callback",
        "https://localhost/callback",
        "http://localhost.example.com/callback",
        "nope",
    ] {
        assert!(!oauth_clients::is_local(other), "{other}");
    }
    assert!(client.redirects_to("http://[::1]/callback"));
    assert!(client.redirects_to("http://[::1]:51234/callback"));
    for other in [
        "http://[::1]:51234/other",
        "http://[0:0:0:0:0:0:0:1]:51234/callback",
        "http://[::2]:51234/callback",
        "http://localhost:51234/callback",
    ] {
        assert!(!client.redirects_to(other), "{other}");
    }
}

#[test]
fn a_client_id_is_a_plain_https_address_with_a_path() {
    for good in [
        "https://app.example.com/client.json",
        "https://app.example.com/oauth/client-metadata",
        "https://app.example.com:8443/client.json",
        "https://app.example.com/client.json?v=2",
        // Claude's own, as its connector documentation has them.
        "https://claude.ai/oauth/mcp-oauth-client-metadata",
        "https://claude.ai/oauth/claude-code-client-metadata",
    ] {
        let url = document(good).unwrap();
        assert_eq!(url.as_str(), good);
    }
    let long = format!("https://app.example.com/{}", "a".repeat(500));
    for bad in [
        // m8r takes no client of another kind: no id that a server made up, and no name.
        "x7Kp2mQ9",
        "Claude",
        "",
        "http://app.example.com/client.json",
        "http://localhost/client.json",
        "com.example.app:/client.json",
        // No path: a host's front page isn't a client.
        "https://app.example.com",
        "https://app.example.com/",
        // What a parser would write another way: the text must be the same wherever it's
        // compared.
        "https://app.example.com/a/../client.json",
        "https://app.example.com/./client.json",
        "https://APP.example.com/client.json",
        "HTTPS://app.example.com/client.json",
        "https://app.example.com:443/client.json",
        "https://app.example.com/client json",
        "https://app.example.com/client.json#fragment",
        "https://user@app.example.com/client.json",
        "https://user:secret@app.example.com/client.json",
        "https:///client.json",
        "https://",
        &long,
    ] {
        let why = document(bad).unwrap_err();
        assert!(why.contains("HTTPS address"), "{bad}: {why}");
    }
}

#[tokio::test]
#[serial]
async fn a_client_with_no_connection_is_forgotten_after_a_day() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let uris = ["https://app.example.com/callback"];
    let old = client(db, "https://app.example.com/old.json", &uris).await;
    let connected = client(db, "https://app.example.com/connected.json", &uris).await;
    let recent = client(db, "https://app.example.com/recent.json", &uris).await;
    connect(db, &connected).await;
    age(db, &old, UNUSED + Duration::minutes(1)).await;
    age(db, &connected, UNUSED + Duration::minutes(1)).await;
    age(db, &recent, UNUSED - Duration::minutes(1)).await;

    // An old read is none that the owner's answer goes by, even before m8r forgets it.
    for (client, is_shown) in [(&old, false), (&connected, false), (&recent, true)] {
        let shown = Model::shown(db, &client.client_id).await.unwrap();
        assert_eq!(shown.is_some(), is_shown, "{}", client.client_id);
        let known = Model::of(db, &client.client_id).await.unwrap();
        assert!(known.is_some(), "{}", client.client_id);
    }

    Model::prune(db).await.unwrap();
    assert_eq!(
        client_ids(db).await,
        [connected.client_id.clone(), recent.client_id.clone()]
    );

    // The next read of a document prunes too.
    age(db, &recent, UNUSED + Duration::minutes(1)).await;
    let new = client(db, "https://app.example.com/new.json", &uris).await;
    assert_eq!(client_ids(db).await, [connected.client_id, new.client_id]);
}
