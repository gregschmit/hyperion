//! A real MCP client signs in: rmcp's own, which knows nothing of m8r. It reads where to
//! sign in, says who it is, sends the owner's browser for consent, and calls a tool. The
//! client speaks HTTP and nothing else, so m8r listens on a port of this host for it.

use std::net::SocketAddr;

use chrono::{Duration, Utc};
use loco_rs::{app::Hooks, boot::StartMode, environment::Environment, prelude::*};
use m8r::{
    app::App,
    models::{connections, oauth_clients},
};
use rmcp::{
    model::CallToolRequestParams,
    service::{RoleClient, RunningService},
    transport::{
        auth::{AuthClient, AuthorizationRequest, OAuthState},
        streamable_http_client::StreamableHttpClientTransportConfig,
        StreamableHttpClientTransport,
    },
    ServiceExt,
};
use serde_json::json;
use serial_test::serial;
use tokio::net::TcpListener;
use url::form_urlencoded;

use crate::support::{self, site::Site};

/// Where the client waits for the browser: a port of its own host. Nothing listens there,
/// and the test carries the address to the client by hand.
const REDIRECT_URI: &str = "http://127.0.0.1:8765/callback";

/// m8r on a port of this host. Its settings say that it's there, so each address that it
/// gives a client is one that the client can reach.
struct Served {
    ctx: AppContext,
    url: String,
}

async fn serve() -> Served {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let mut config = App::load_config(&Environment::Test).await.unwrap();
    config.settings.as_mut().unwrap()["url"] = json!(url);
    let boot = App::boot(StartMode::ServerOnly, &Environment::Test, config)
        .await
        .unwrap();
    let app = boot
        .router
        .unwrap()
        .into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Served {
        ctx: boot.app_context,
        url,
    }
}

/// The owner's browser. It keeps the session's cookie, and it follows no redirect, so the
/// test sees where each one goes.
struct Browser {
    http: reqwest::Client,
    cookie: String,
}

impl Browser {
    fn new() -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        Self {
            http,
            cookie: String::new(),
        }
    }

    async fn get(&self, address: &str) -> reqwest::Response {
        let request = self.http.get(address).header("cookie", &self.cookie);
        request.send().await.unwrap()
    }

    /// Send a form from one of m8r's own pages.
    async fn post(&self, address: &str, form: &[(&str, &str)]) -> reqwest::Response {
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form)
            .finish();
        let request = self
            .http
            .post(address)
            .header("cookie", &self.cookie)
            .header("sec-fetch-site", "same-origin")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body);
        request.send().await.unwrap()
    }

    /// Sign in with a sign-in code at m8r's address `url`, and keep the session that it
    /// gives.
    async fn sign_in(&mut self, ctx: &AppContext, url: &str) {
        let code = support::code(ctx).await;
        let address = format!("{url}/sign_in_codes/use");
        let res = self.post(&address, &[("code", &code)]).await;
        assert_eq!(res.status(), 303);
        let cookies = res.headers().get_all("set-cookie");
        let kept: Vec<&str> = cookies
            .iter()
            .filter_map(|cookie| cookie.to_str().ok()?.split(';').next())
            .collect();
        assert!(!kept.is_empty());
        self.cookie = kept.join("; ");
    }
}

/// What m8r tells a client that comes to the MCP endpoint with no token.
async fn challenge(mcp: &str) -> String {
    let res = reqwest::Client::new().post(mcp).send().await.unwrap();
    assert_eq!(res.status(), 401);
    let challenge = res.headers()["www-authenticate"].to_str().unwrap();
    challenge.to_string()
}

/// The browser goes to the consent page at `address`, and the owner approves these scopes.
/// It gives the address that m8r sends the browser back to.
async fn approve(browser: &Browser, address: &str, scopes: &[&str]) -> String {
    let mut form = vec![("decision", "approve")];
    form.extend(scopes.iter().map(|scope| ("scope", *scope)));
    let res = browser.post(address, &form).await;
    assert_eq!(res.status(), 303, "{}", res.text().await.unwrap());
    let location = res.headers()["location"].to_str().unwrap().to_string();
    assert!(location.starts_with(REDIRECT_URI), "{location}");
    location
}

/// The client opens the MCP endpoint with what it got for its code.
async fn open(oauth: OAuthState, mcp: &str) -> RunningService<RoleClient, ()> {
    let manager = oauth.into_authorization_manager().unwrap();
    let client = AuthClient::new(reqwest::Client::new(), manager);
    let config = StreamableHttpClientTransportConfig::with_uri(mcp);
    let transport = StreamableHttpClientTransport::with_client(client, config);
    ().serve(transport).await.unwrap()
}

/// The names of the tools that the client sees.
async fn tools(client: &RunningService<RoleClient, ()>) -> Vec<String> {
    let listed = client.list_all_tools().await.unwrap();
    listed.iter().map(|tool| tool.name.to_string()).collect()
}

/// Call the tool that lists the repos, and give what it says.
async fn list_repos(client: &RunningService<RoleClient, ()>) -> Result<String, String> {
    let call = CallToolRequestParams::new("list_repos");
    let result = client.call_tool(call).await.map_err(|e| e.to_string())?;
    let said = serde_json::to_value(&result.content).unwrap();
    Ok(said[0]["text"].as_str().unwrap().to_string())
}

#[tokio::test]
#[serial]
async fn a_client_that_knows_nothing_of_m8r_signs_in_and_calls_a_tool() {
    let m8r = serve().await;
    let mcp = format!("{}/mcp", m8r.url);
    support::repo(&m8r.ctx.db, "~/git/g/p", "https://git.example.com/g/p").await;
    // The client's website, which m8r may read on this host. Its document gives the client's
    // address with no port, as a client does that listens on whatever port it gets.
    let site = Site::start().await;
    m8r.ctx.shared_store.insert(site.policy.clone());
    let client_id = site.serves_client("/client.json", "rmcp", &["http://127.0.0.1/callback"]);

    // The client reads where to sign in. m8r says that it reads such documents, so the client
    // gives the address of its own.
    let mut oauth = OAuthState::new(mcp.as_str(), None).await.unwrap();
    let asks = AuthorizationRequest::new(REDIRECT_URI)
        .with_client_metadata_url(client_id.as_str())
        .with_challenge(challenge(&mcp).await);
    oauth.start_authorization(asks).await.unwrap();
    let address = oauth.get_authorization_url().await.unwrap();
    assert!(
        address.starts_with(&format!("{}/oauth/authorize?", m8r.url)),
        "{address}"
    );
    let named = form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", &client_id)
        .finish();
    assert!(address.contains(&named), "{address}");

    // It sends the owner's browser there. The browser has no session yet: m8r asks for the
    // passkey at that address, so the same address loads once the owner is in.
    let mut browser = Browser::new();
    let res = browser.get(&address).await;
    assert_eq!(res.status(), 401);
    assert!(res.text().await.unwrap().contains("Sign in with a passkey"));
    // m8r kept nothing of the client, and asked its website nothing: no one is signed in.
    let clients = oauth_clients::Entity::find()
        .all(&m8r.ctx.db)
        .await
        .unwrap();
    assert!(clients.is_empty());
    assert_eq!(site.connections(), 0);

    browser.sign_in(&m8r.ctx, &m8r.url).await;
    let res = browser.get(&address).await;
    assert_eq!(res.status(), 200);
    let page = res.text().await.unwrap();
    // The host of the client's document says who asks, and the name is that host's word.
    assert!(
        page.contains("<h1>Connect the client at localhost?</h1>"),
        "{page}"
    );
    assert!(page.contains("<strong>rmcp</strong>"), "{page}");
    assert!(page.contains(&format!("localhost:{}", site.port)), "{page}");
    assert!(page.contains(REDIRECT_URI), "{page}");
    assert_eq!(site.connections(), 1);

    // The owner approves two of the three scopes that the client asked for.
    let back = approve(&browser, &address, &["watchlist_items", "repos"]).await;
    // The client checks that the answer is for its own request, and that m8r gave it. Then
    // it takes its tokens.
    oauth.handle_callback_url(&back).await.unwrap();
    let clients = oauth_clients::Entity::find()
        .all(&m8r.ctx.db)
        .await
        .unwrap();
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0].client_id, client_id);
    let connection = connections::Entity::find().one(&m8r.ctx.db).await.unwrap();
    let connection = connection.unwrap();
    assert_eq!(connection.scope, "watchlist_items,repos");
    assert_eq!(connection.resource, mcp);

    // It calls the tools of those scopes.
    let client = open(oauth, &mcp).await;
    assert_eq!(
        tools(&client).await,
        [
            "list_watchlist_items",
            "add_watchlist_item",
            "update_watchlist_item",
            "remove_watchlist_item",
            "list_repos",
        ]
    );
    let listed = list_repos(&client).await.unwrap();
    assert!(listed.contains("https://git.example.com/g/p"), "{listed}");

    // An hour on, m8r knows the access token no longer. The client gets the next one with
    // its refresh token, and the owner sees nothing of it.
    let mut aged = connection.clone().into_active_model();
    aged.access_expires_at = Set(Some((Utc::now() - Duration::seconds(1)).into()));
    aged.update(&m8r.ctx.db).await.unwrap();
    let listed = list_repos(&client).await.unwrap();
    assert!(listed.contains("https://git.example.com/g/p"), "{listed}");
    let renewed = connections::Entity::find().one(&m8r.ctx.db).await.unwrap();
    let renewed = renewed.unwrap();
    assert_eq!(renewed.id, connection.id);
    assert_ne!(renewed.access_digest, connection.access_digest);
    assert_ne!(renewed.refresh_digest, connection.refresh_digest);
    // m8r read the document for the consent page, and not again for any token.
    assert_eq!(site.connections(), 1);

    // The owner sees the connection, and revokes it: the client is out.
    let page = browser.get(&format!("{}/connections", m8r.url)).await;
    assert!(page.text().await.unwrap().contains("rmcp"));
    let revoke = format!("{}/connections/{}/revoke", m8r.url, connection.id);
    assert_eq!(browser.post(&revoke, &[]).await.status(), 303);
    assert!(list_repos(&client).await.is_err());
    let _ = client.cancel().await;
}
