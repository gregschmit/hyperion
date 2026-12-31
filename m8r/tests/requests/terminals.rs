use std::{fs, net::SocketAddr, time::Duration};

use axum::http::{header, HeaderMap, Method};
use axum_test::TestServer;
use futures_util::{SinkExt, StreamExt};
use loco_rs::{
    app::{AppContext, Hooks},
    boot::StartMode,
    config::Config,
    environment::Environment,
    testing::request::{request_with_config, RequestConfigBuilder},
};
use m8r::{
    app::App,
    controllers::{
        api::terminals::{MESSAGE, RECHECK},
        terminals::{XTERM, XTERM_FIT},
    },
    initializers::access,
    models::{sessions, tokens},
    terminals::{Output, Terminal, Terminals, MAX},
};
use sea_orm::{ActiveModelTrait, EntityTrait, IntoActiveModel, Set};
use serde_json::{json, Value};
use serial_test::serial;
use sha2::{Digest, Sha256};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest, Message};

use super::oauth::{connect, site, tools};
use crate::{
    support::{code, location, queue, share_path, signed_in, start, token, Sandbox},
    terminals::{shell, Logged},
};

/// How long a test waits for a terminal: long, for a machine that's busy.
const PATIENCE: Duration = Duration::from_secs(30);

/// What a terminal's page may do (see `controllers::terminals`).
const POLICY: &str = "script-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; \
                      form-action 'self'; frame-ancestors 'none'";

const FROM_ELSEWHERE: &str = "On a session, a WebSocket must come from one of m8r's own pages.";

/// m8r's own origin in the tests: the scheme, the host and the port of its public address
/// (`settings.url` in `config/test.yaml`). The served app listens somewhere else, as m8r
/// does behind its proxy.
const OWN: &str = "http://localhost:5150";

/// The app on a port of its own, since a WebSocket needs a connection. The server keeps
/// cookies.
async fn served() -> (TestServer, AppContext) {
    served_with(|_| {}).await
}

/// The same, with a config that `change` made the test's own.
async fn served_with(change: impl FnOnce(&mut Config)) -> (TestServer, AppContext) {
    let mut config = App::load_config(&Environment::Test).await.unwrap();
    change(&mut config);
    let boot = App::boot(StartMode::ServerOnly, &Environment::Test, config)
        .await
        .unwrap();
    let router = boot.router.clone().unwrap();
    let server = TestServer::builder()
        .http_transport()
        .save_cookies()
        .build(router.into_make_service_with_connect_info::<SocketAddr>())
        .unwrap();
    (server, boot.app_context.clone())
}

/// Where the served app is: its host and port.
fn place(server: &TestServer) -> String {
    let address = server.server_address().unwrap();
    format!(
        "{}:{}",
        address.host_str().unwrap(),
        address.port().unwrap()
    )
}

/// Sign in as a new browser does, and give the session's cookie as a request's `Cookie`
/// header carries it. The server keeps that cookie in place of the one that it had.
async fn session_cookie(server: &TestServer, ctx: &AppContext) -> String {
    let res = server
        .post("/sign_in_codes/use")
        .clear_cookies()
        .add_header("sec-fetch-site", "same-origin")
        .form(&[("code", code(ctx).await)])
        .await;
    assert_eq!(res.status_code(), 303);
    let cookie = res.header("set-cookie").to_str().unwrap().to_string();
    cookie.split(';').next().unwrap().to_string()
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// A page's end of a terminal's socket, as a test has one.
struct Page {
    socket: Socket,
    /// What the terminal printed since the last `start`.
    printed: Vec<u8>,
    /// The events, as they came.
    events: Vec<Value>,
}

impl Page {
    /// Ask for the socket of terminal `id` with these headers. This gives the status of
    /// m8r's answer when that's no socket.
    async fn open(server: &TestServer, id: &str, headers: &[(&str, &str)]) -> Result<Self, u16> {
        let address = format!("ws://{}/api/terminals/{id}/socket", place(server));
        let mut request = address.into_client_request().unwrap();
        for (name, value) in headers {
            let name = tungstenite::http::HeaderName::from_bytes(name.as_bytes()).unwrap();
            request.headers_mut().insert(name, value.parse().unwrap());
        }
        match tokio_tungstenite::connect_async(request).await {
            Ok((socket, _)) => Ok(Self {
                socket,
                printed: Vec::new(),
                events: Vec::new(),
            }),
            Err(tungstenite::Error::Http(answer)) => Err(answer.status().as_u16()),
            Err(other) => panic!("no answer to the handshake: {other}"),
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.printed).into_owned()
    }

    /// Take the next message. False when m8r has closed the socket.
    async fn take(&mut self) -> bool {
        match self.socket.next().await {
            Some(Ok(Message::Binary(bytes))) => self.printed.extend_from_slice(&bytes),
            Some(Ok(Message::Text(text))) => {
                let event: Value = serde_json::from_str(&text).unwrap();
                if event["event"] == "start" {
                    self.printed.clear();
                }
                self.events.push(event);
            }
            Some(Ok(Message::Close(_)) | Err(_)) | None => return false,
            Some(Ok(_)) => {}
        }
        true
    }

    /// Read until the terminal has printed `words`, and give all that it printed.
    async fn until(&mut self, words: &str) -> String {
        let read = async {
            while !self.text().contains(words) {
                assert!(self.take().await, "the socket closed before {words}");
            }
        };
        let read = tokio::time::timeout(PATIENCE, read).await;
        assert!(read.is_ok(), "the terminal never printed {words}");
        self.text()
    }

    /// Read until m8r closes the socket.
    async fn until_end(&mut self) {
        let read = async { while self.take().await {} };
        let read = tokio::time::timeout(PATIENCE, read).await;
        assert!(read.is_ok(), "m8r kept the socket open");
    }

    async fn type_in(&mut self, typed: &str) {
        let message = Message::Binary(typed.as_bytes().to_vec().into());
        self.socket.send(message).await.unwrap();
    }

    async fn resize(&mut self, rows: u16, cols: u16) {
        let size = json!({ "rows": rows, "cols": cols }).to_string();
        self.socket.send(Message::Text(size.into())).await.unwrap();
    }

    /// Send what the page's terminal answers by itself to the question at a place.
    async fn answer(&mut self, at: u64, answer: &str) {
        let answer = json!({ "answer": answer, "at": at }).to_string();
        self.socket
            .send(Message::Text(answer.into()))
            .await
            .unwrap();
    }
}

/// All that a terminal which runs `cat` has given back of what it took. A line that the
/// test types last shows where that ends.
async fn given_back(terminal: &Terminal) -> String {
    let end = "that is all\r\n";
    assert!(terminal.write(b"that is all\n".to_vec()).await);
    let mut attachment = terminal.attach();
    let mut printed = Vec::new();
    let read = async {
        while !printed.ends_with(end.as_bytes()) {
            match attachment.next().await {
                Some(Output::Printed(bytes)) => printed.extend(bytes),
                Some(Output::Start(_)) => printed.clear(),
                Some(Output::Ended(_)) | None => panic!("the terminal ended"),
            }
        }
    };
    tokio::time::timeout(PATIENCE, read).await.unwrap();
    let printed = String::from_utf8_lossy(&printed);
    printed.strip_suffix(end).unwrap().to_string()
}

/// The values of an attribute in a page, such as every `src`.
fn attributes<'a>(page: &'a str, name: &str) -> Vec<&'a str> {
    page.split(&format!(" {name}=\""))
        .skip(1)
        .map(|rest| rest.split_once('"').unwrap().0)
        .collect()
}

#[tokio::test]
#[serial]
async fn only_a_session_or_a_token_for_everything_reaches_the_terminals() {
    let config = RequestConfigBuilder::new().save_cookies(true).build();
    request_with_config::<App, _, _>(config, |request, ctx| async move {
        let sandbox = Sandbox::new("terminals-access");
        let terminals = Terminals::of(&ctx).unwrap();
        let terminal = terminals.open(&shell(&sandbox), "kept", "cat").unwrap();
        let (page, close) = (terminal.path(), format!("{}/close", terminal.path()));
        let pages = ["/terminals", &*page];
        let socket = &*format!("/api{page}/socket");
        let changes = ["/terminals", &*close];

        // Nobody.
        for path in pages {
            assert_eq!(request.get(path).await.status_code(), 401, "{path}");
        }
        assert_eq!(request.get(socket).await.status_code(), 401);
        for path in changes {
            assert_eq!(request.post(path).await.status_code(), 401, "{path}");
        }

        // No scope names the terminals. A token that names every resource there is doesn't
        // cover them, and neither does a run's own.
        assert!(!tokens::RESOURCES.contains(&"terminals"));
        let made = tokens::Model::create(&ctx.db, "shell", "terminals").await;
        assert!(made.unwrap().is_err());
        let narrow = token(&ctx, "narrow", &tokens::RESOURCES.join(",")).await;
        let run = queue(&ctx.db, "review", "/a", "cat").await;
        let run = start(&ctx.db, run, "p").await;
        let runs_own = access::run_token(&ctx, run.id, 60).unwrap();
        for (name, token) in [
            ("narrow", &narrow),
            (&*format!("run {}", run.id), &runs_own),
        ] {
            let why = format!("The token {name} doesn't cover this.");
            for path in pages {
                let res = request.get(path).authorization_bearer(token).await;
                assert_eq!(res.status_code(), 403, "{name} {path}");
                assert!(res.text().contains(&why), "{name} {path}");
            }
            let res = request.get(socket).authorization_bearer(token).await;
            assert_eq!(res.status_code(), 403, "{name}");
            assert_eq!(res.json::<Value>()["description"], why, "{name}");
            for path in changes {
                let res = request.post(path).authorization_bearer(token).await;
                assert_eq!(res.status_code(), 403, "{name} {path}");
            }
        }

        // A guest: a run's share link opens that run, and nothing here.
        let share = share_path(&ctx, run.id, 60);
        let share = share.split_once('?').unwrap().1;
        for path in [pages[0], pages[1], socket] {
            let res = request.get(&format!("{path}?{share}")).await;
            assert_eq!(res.status_code(), 401, "{path}");
        }

        // Nothing of that closed the terminal, or opened one.
        assert_eq!(terminals.list().len(), 1);
        assert_eq!(terminal.ended(), None);

        // A token that covers everything gets in. So does a session.
        let all = token(&ctx, "all", "all").await;
        for path in pages {
            let res = request.get(path).authorization_bearer(&all).await;
            assert_eq!(res.status_code(), 200, "{path}");
        }
        // It's past the guard: the route says that this asks for no WebSocket.
        let res = request.get(socket).authorization_bearer(&all).await;
        assert_eq!(res.status_code(), 400);
        crate::support::sign_in(&request, &ctx).await;
        for path in pages {
            assert_eq!(request.get(path).await.status_code(), 200, "{path}");
        }
        assert_eq!(request.get(socket).await.status_code(), 400);
        let res = request.post(&close).authorization_bearer(&all).await;
        assert_eq!(res.status_code(), 303);
        assert!(terminals.list().is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_connections_token_opens_no_terminal_and_keeps_no_socket() {
    let (mut server, ctx) = served().await;
    let sandbox = Sandbox::new("terminals-connection");
    let terminals = Terminals::of(&ctx).unwrap();
    let terminal = terminals.open(&shell(&sandbox), "kept", "cat").unwrap();
    let (page, close) = (terminal.path(), format!("{}/close", terminal.path()));

    // The owner approves a client, for all that a connection can cover.
    let cookie = session_cookie(&server, &ctx).await;
    server.add_header("sec-fetch-site", "same-origin");
    let site = site(&ctx).await;
    let scopes = ["git_items", "repos", "agent_task_runs"];
    let connected = connect(&server, &site, "/client.json", &scopes).await;
    // From here on, no session: only the token says who asks.
    server.clear_cookies();
    server.clear_headers();
    let access_token = connected.access_token.as_str();
    // The token is good where it works.
    assert_eq!(tools(&server, access_token).await.len(), 7);

    let only_mcp = "A connection's token works at the MCP endpoint only.";
    for path in ["/terminals", &*page] {
        let res = server.get(path).authorization_bearer(access_token).await;
        assert_eq!(res.status_code(), 401, "{path}");
        assert!(res.text().contains(only_mcp), "{path}");
    }
    for path in ["/terminals", &*close] {
        let res = server.post(path).authorization_bearer(access_token).await;
        assert_eq!(res.status_code(), 401, "{path}");
    }
    // A handshake that lacks nothing else gets no socket: not with the token that opens the
    // MCP endpoint, and not with the one that gets the next.
    let bearer = |token: &str| format!("Bearer {token}");
    for token in [access_token, &*connected.refresh_token] {
        let headers = [("authorization", &*bearer(token))];
        let answer = Page::open(&server, &terminal.id, &headers).await.err();
        assert_eq!(answer, Some(401));
    }
    assert_eq!(terminals.list().len(), 1);
    assert_eq!(terminal.ended(), None);

    // What a socket asks again while it's open. A session and a token for everything keep
    // one. A connection's token keeps none, whatever is asked for: not the terminals, and
    // not what the connection covers at the MCP endpoint.
    let sent = |name: header::HeaderName, value: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(name, value.parse().unwrap());
        headers
    };
    let all = token(&ctx, "all", "all").await;
    let narrow = token(&ctx, "narrow", "agent_task_runs").await;
    let covers = |headers: HeaderMap, resource: &'static str| {
        let ctx = ctx.clone();
        async move { access::covers_now(&ctx, &headers, resource).await }
    };
    assert!(covers(sent(header::COOKIE, &cookie), "terminals").await);
    assert!(covers(sent(header::AUTHORIZATION, &bearer(&all)), "terminals").await);
    assert!(!covers(sent(header::AUTHORIZATION, &bearer(&narrow)), "terminals").await);
    assert!(
        covers(
            sent(header::AUTHORIZATION, &bearer(&narrow)),
            "agent_task_runs"
        )
        .await
    );
    assert!(!covers(HeaderMap::new(), "terminals").await);
    for token in [access_token, &*connected.refresh_token] {
        for resource in ["terminals", "agent_task_runs", "git_items"] {
            let headers = sent(header::AUTHORIZATION, &bearer(token));
            assert!(!covers(headers, resource).await, "{resource}");
        }
    }

    assert!(terminals.close(&terminal.id).await);
}

#[tokio::test]
#[serial]
async fn on_a_session_a_websocket_must_come_from_one_of_m8rs_own_pages() {
    let config = RequestConfigBuilder::new().save_cookies(true).build();
    request_with_config::<App, _, _>(config, |request, ctx| async move {
        crate::support::sign_in(&request, &ctx).await;
        let sandbox = Sandbox::new("terminals-handshake");
        let terminals = Terminals::of(&ctx).unwrap();
        let terminal = terminals.open(&shell(&sandbox), "kept", "cat").unwrap();
        let socket = &*format!("/api{}/socket", terminal.path());
        // What a browser sends to ask for a WebSocket, but for where its page is.
        let handshake = |upgrade: &str| {
            request
                .get(socket)
                .add_header("connection", "Upgrade")
                .add_header("upgrade", upgrade)
                .add_header("sec-websocket-version", "13")
                .add_header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        };
        let refused = |res: axum_test::TestResponse, what: &str| {
            assert_eq!(res.status_code(), 403, "{what}");
            assert_eq!(res.json::<Value>()["description"], FROM_ELSEWHERE, "{what}");
        };

        // Another site's page can open a WebSocket to m8r, and the browser sends the
        // session's cookie along. The page of another host of the same site can too.
        for site in ["cross-site", "same-site", "none"] {
            let res = handshake("websocket")
                .add_header("sec-fetch-site", site)
                .await;
            refused(res, site);
        }
        // Chrome says only where the page is when it asks for a WebSocket. That must be
        // m8r's own origin whole: its scheme, its host and its port.
        for origin in [
            // The same host with the other scheme, and with another port.
            "https://localhost:5150",
            "http://localhost:5151",
            "http://localhost",
            // A host under m8r's, and other sites.
            "http://m8r.localhost:5150",
            "http://localhost:5150.evil.example",
            "https://evil.example",
            // A page that hides where it is, and what's no origin as a browser writes one.
            "null",
            "http://localhost:5150/",
            "",
        ] {
            refused(
                handshake("websocket").add_header("origin", origin).await,
                origin,
            );
        }
        // What the request says of itself is no measure: a page elsewhere whose address is
        // the `Host` that the request names isn't m8r's.
        for (host, origin) in [
            ("m8r.schmit.net", "https://m8r.schmit.net"),
            ("m8r.schmit.net", "http://m8r.schmit.net"),
            ("evil.example", "http://evil.example"),
        ] {
            let res = handshake("websocket")
                .add_header("host", host)
                .add_header("origin", origin)
                .await;
            refused(res, origin);
        }
        // What says neither is no page of m8r's.
        refused(handshake("websocket").await, "neither");
        // However the request names the WebSocket, and whatever else it lacks.
        for upgrade in ["WebSocket", "h2c, websocket"] {
            let res = handshake(upgrade)
                .add_header("sec-fetch-site", "cross-site")
                .await;
            refused(res, upgrade);
        }
        let res = request
            .get("/terminals")
            .add_header("upgrade", "websocket")
            .add_header("sec-fetch-site", "cross-site")
            .await;
        assert_eq!(res.status_code(), 403);
        assert!(res.text().contains(FROM_ELSEWHERE));
        // Over HTTP/2 the request is a CONNECT, which changes something as any does.
        let res = request
            .method(Method::CONNECT, socket)
            .add_header("sec-fetch-site", "cross-site")
            .await;
        assert_eq!(res.status_code(), 403);

        // From m8r's own page, the answer is the WebSocket.
        let res = handshake("websocket")
            .add_header("sec-fetch-site", "same-origin")
            .await;
        assert_eq!(res.status_code(), 101);
        let res = handshake("websocket").add_header("origin", OWN).await;
        assert_eq!(res.status_code(), 101);
        // A look from another site's link is no WebSocket, and needs none of this.
        let res = request
            .get("/terminals")
            .add_header("sec-fetch-site", "cross-site")
            .await;
        assert_eq!(res.status_code(), 200);
        // A token is in a header, which no other site's page can send.
        let all = token(&ctx, "all", "all").await;
        let res = handshake("websocket")
            .authorization_bearer(&all)
            .add_header("sec-fetch-site", "cross-site")
            .await;
        assert_eq!(res.status_code(), 101);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_handshake_from_another_site_gets_no_socket() {
    let (server, ctx) = served().await;
    let sandbox = Sandbox::new("terminals-handshake-served");
    let terminals = Terminals::of(&ctx).unwrap();
    let terminal = terminals.open(&shell(&sandbox), "kept", "cat").unwrap();
    let cookie = session_cookie(&server, &ctx).await;
    let own = OWN.to_string();
    let status = |headers: Vec<(&'static str, String)>| {
        let (server, id) = (&server, &terminal.id);
        async move {
            let headers: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (*n, &**v)).collect();
            Page::open(server, id, &headers).await.map(|_| ()).err()
        }
    };

    assert_eq!(status(vec![]).await, Some(401));
    // The session's cookie, from a page of another site.
    let foreign = "https://evil.example".to_string();
    let headers = vec![("cookie", cookie.clone()), ("origin", foreign)];
    assert_eq!(status(headers).await, Some(403));
    let cross = "cross-site".to_string();
    let headers = vec![
        ("cookie", cookie.clone()),
        ("origin", own.clone()),
        ("sec-fetch-site", cross),
    ];
    assert_eq!(status(headers).await, Some(403));
    assert_eq!(status(vec![("cookie", cookie.clone())]).await, Some(403));
    // The address that the request went to is no measure, and neither is m8r's own host
    // with the other scheme or with another port.
    let listens = format!("http://{}", place(&server));
    for origin in [&*listens, "https://localhost:5150", "http://localhost:5151"] {
        let headers = vec![("cookie", cookie.clone()), ("origin", origin.to_string())];
        assert_eq!(status(headers).await, Some(403), "{origin}");
    }
    // From m8r's own page, as a browser says it one way or the other.
    let headers = vec![("cookie", cookie.clone()), ("origin", own)];
    assert_eq!(status(headers).await, None);
    let same = "same-origin".to_string();
    let headers = vec![("cookie", cookie.clone()), ("sec-fetch-site", same)];
    assert_eq!(status(headers).await, None);

    // A token that covers everything, and ones that don't.
    let all = token(&ctx, "all", "all").await;
    let narrow = token(&ctx, "narrow", &tokens::RESOURCES.join(",")).await;
    let bearer = |token: &str| vec![("authorization", format!("Bearer {token}"))];
    assert_eq!(status(bearer(&all)).await, None);
    assert_eq!(status(bearer(&narrow)).await, Some(403));
    assert_eq!(status(bearer("m8r_nope")).await, Some(401));
    // No terminal, no socket.
    let headers = [("authorization", &*format!("Bearer {all}"))];
    for id in ["1", "nope1234"] {
        assert_eq!(Page::open(&server, id, &headers).await.err(), Some(404));
    }
}

#[tokio::test]
#[serial]
async fn m8rs_own_origin_is_the_one_of_its_public_address() {
    let sandbox = Sandbox::new("terminals-own-origin");
    // The public address, m8r's own origin as a browser writes it, and what isn't that.
    let addresses: [(&str, Option<&str>, &[&str]); 5] = [
        // Behind a proxy: HTTPS, and no port.
        (
            "https://m8r.example.com",
            Some("https://m8r.example.com"),
            &[
                "http://m8r.example.com",
                "https://m8r.example.com:443",
                "https://m8r.example.com:8443",
                "https://a.m8r.example.com",
                "https://example.com",
                "http://localhost:5150",
                "null",
            ],
        ),
        // Capitals, the scheme's own port and a path make no other origin.
        (
            "https://M8R.Example.com:443/pages/",
            Some("https://m8r.example.com"),
            &[
                "https://M8R.Example.com:443",
                "https://m8r.example.com:443",
                "https://m8r.example.com/pages/",
            ],
        ),
        // A host that's a number.
        (
            "http://[::1]:5150",
            Some("http://[::1]:5150"),
            &["http://[::1]", "http://localhost:5150"],
        ),
        // What's no address of a site has no origin, so no `Origin` is m8r's own.
        (
            "localhost:5150",
            None,
            &["localhost:5150", "http://localhost:5150", "null", ""],
        ),
        ("file:///srv/m8r", None, &["file://", "null", ""]),
    ];
    for (address, own, others) in addresses {
        let (server, ctx) = served_with(|config| {
            config.settings.as_mut().unwrap()["url"] = json!(address);
        })
        .await;
        let terminals = Terminals::of(&ctx).unwrap();
        let terminal = terminals.open(&shell(&sandbox), "kept", "cat").unwrap();
        let cookie = session_cookie(&server, &ctx).await;
        let status = |name: &'static str, said: &'static str| {
            let (server, id, cookie) = (&server, &terminal.id, &cookie);
            async move {
                let headers = [("cookie", &**cookie), (name, said)];
                Page::open(server, id, &headers).await.map(|_| ()).err()
            }
        };
        for origin in others {
            let refused = status("origin", origin).await;
            assert_eq!(refused, Some(403), "{address}: {origin}");
        }
        if let Some(own) = own {
            assert_eq!(status("origin", own).await, None, "{address}");
        }
        // What the browser says of the page's origin itself needs no address.
        let same = status("sec-fetch-site", "same-origin").await;
        assert_eq!(same, None, "{address}");
        assert!(terminals.close(&terminal.id).await);
    }
}

#[tokio::test]
#[serial]
async fn a_page_types_and_reads_over_the_socket() {
    let logged = Logged::start();
    let (server, ctx) = served().await;
    let sandbox = Sandbox::new("terminals-socket");
    let terminals = Terminals::of(&ctx).unwrap();
    let terminal = terminals.open(&shell(&sandbox), "login shell", "").unwrap();
    let cookie = session_cookie(&server, &ctx).await;
    let own = OWN.to_string();
    let headers = [("cookie", &*cookie), ("origin", &*own)];

    let start = json!({ "event": "start", "at": 0 });
    let mut page = Page::open(&server, &terminal.id, &headers).await.unwrap();
    // The first that a page gets says that the terminal starts here.
    assert!(page.take().await);
    assert_eq!(page.events, std::slice::from_ref(&start));
    page.type_in("echo typed-$((40 + 2))-words\n").await;
    page.until("typed-42-words").await;

    // The terminal takes the page's size. The answer to what was typed after it shows that
    // the terminal has it by then.
    page.resize(30, 100).await;
    page.type_in("echo sized-$((1 + 1))\n").await;
    page.until("sized-2").await;
    page.type_in("stty size\n").await;
    page.until("30 100").await;
    // Text that's no size changes nothing.
    let nonsense = Message::Text("{\"rows\": \"many\"}".into());
    page.socket.send(nonsense).await.unwrap();

    // A second page shows the same terminal, from the start of what m8r keeps. Someone
    // types there too.
    let mut second = Page::open(&server, &terminal.id, &headers).await.unwrap();
    let missed = second.until("30 100").await;
    assert!(missed.contains("typed-42-words"), "{missed}");
    second.type_in("exit 3\n").await;
    // Both learn how it ended, last of all, and m8r closes their sockets.
    for page in [&mut page, &mut second] {
        page.until_end().await;
        let ended = json!({ "event": "ended", "exit_status": 3 });
        assert_eq!(page.events, [start.clone(), ended]);
    }
    assert_eq!(terminal.ended(), Some(Some(3)));

    // The terminal stays until someone closes it, and a page that comes now gets all of it.
    let mut late = Page::open(&server, &terminal.id, &headers).await.unwrap();
    // What it types goes nowhere, and costs it nothing of what the terminal printed.
    late.type_in("echo too-late\n").await;
    late.until_end().await;
    assert!(late.text().contains("typed-42-words"));
    assert_eq!(late.events.len(), 2);
    assert_eq!(late.events[1]["exit_status"], 3);

    // Nothing of what was typed or printed is in the log, at any level.
    for words in ["typed-", "-words", "sized-", "stty", "30 100", "too-late"] {
        logged.assert_lacks(words);
    }
    let socket = format!("/api{}/socket", terminal.path());
    assert!(logged.text().contains(&socket));
}

#[tokio::test]
#[serial]
async fn every_page_types_and_a_question_gets_one_answer() {
    let (server, ctx) = served().await;
    let sandbox = Sandbox::new("terminals-answers-socket");
    let terminals = Terminals::of(&ctx).unwrap();
    // `cat` gives back each line that the terminal takes.
    let command = "stty -echo; echo ready; cat";
    let terminal = terminals.open(&shell(&sandbox), "kept", command).unwrap();
    let all = token(&ctx, "all", "all").await;
    let headers = [("authorization", &*format!("Bearer {all}"))];
    let mut first = Page::open(&server, &terminal.id, &headers).await.unwrap();
    let mut second = Page::open(&server, &terminal.id, &headers).await.unwrap();
    first.until("ready\r\n").await;
    second.until("ready\r\n").await;

    // A page's terminal answers by itself what a program asks of it. Both pages got the
    // question here, at the same place, and both answer. The program gets the answer that
    // came first.
    first.answer(2, "the first answers\n").await;
    first.until("the first answers\r\n").await;
    second.answer(2, "the second answers too\n").await;
    // m8r takes a page's messages in their order: when it has what the second page types,
    // it has dropped that answer. Both pages type.
    second.type_in("the second types\n").await;
    first.until("the second types\r\n").await;
    first.type_in("the first types\n").await;
    first.until("the first types\r\n").await;

    // The program asks again, in what it printed since. The second page answers first now.
    second.answer(5, "the second answers\n").await;
    second.until("the second answers\r\n").await;
    first.answer(5, "the first answers too\n").await;
    // A message that's no size and no answer changes nothing.
    for nonsense in [json!({ "answer": "nothing\n" }), json!({ "at": 6 })] {
        let nonsense = Message::Text(nonsense.to_string().into());
        first.socket.send(nonsense).await.unwrap();
    }
    first.type_in("the first types again\n").await;
    second.until("the first types again\r\n").await;

    assert_eq!(
        given_back(&terminal).await,
        "ready\r\nthe first answers\r\nthe second types\r\nthe first types\r\n\
         the second answers\r\nthe first types again\r\n"
    );

    assert!(terminals.close(&terminal.id).await);
}

#[tokio::test]
#[serial]
async fn a_socket_ends_when_its_session_signs_out() {
    let (server, ctx) = served().await;
    let sandbox = Sandbox::new("terminals-sign-out");
    let terminals = Terminals::of(&ctx).unwrap();
    let command = "stty -echo; echo ready; cat";
    let terminal = terminals.open(&shell(&sandbox), "kept", command).unwrap();
    let own = OWN.to_string();
    let all = token(&ctx, "all", "all").await;
    let with_token = [("authorization", &*format!("Bearer {all}"))];
    // Two browsers sign in. The test's server keeps the cookie of the second.
    let elsewhere = session_cookie(&server, &ctx).await;
    let cookie = session_cookie(&server, &ctx).await;
    assert_ne!(cookie, elsewhere);
    let elsewhere = [("cookie", &*elsewhere), ("origin", &*own)];
    let headers = [("cookie", &*cookie), ("origin", &*own)];
    let mut page = Page::open(&server, &terminal.id, &headers).await.unwrap();
    let mut quiet = Page::open(&server, &terminal.id, &headers).await.unwrap();
    let mut other = Page::open(&server, &terminal.id, &elsewhere).await.unwrap();
    let mut script = Page::open(&server, &terminal.id, &with_token)
        .await
        .unwrap();
    page.until("ready").await;
    page.type_in("before\n").await;
    for page in [&mut page, &mut quiet, &mut other, &mut script] {
        page.until("before").await;
    }

    let out = server.post("/passkeys/sign-out");
    let out = out.add_header("sec-fetch-site", "same-origin").await;
    assert_eq!(out.status_code(), 303);

    // The browser forgets the cookie, and the session's row is gone. m8r takes nothing more
    // from a page that has a copy of the cookie. It ends each socket that the session
    // opened, and waits for no check.
    page.type_in("after\n").await;
    page.until_end().await;
    let read = tokio::time::timeout(RECHECK / 2, quiet.until_end()).await;
    assert!(read.is_ok(), "m8r kept a socket after the sign-out");
    // The cookie opens nothing any more, whoever has a copy of it and whenever it comes:
    // no page, and no socket.
    assert_eq!(server.get("/terminals").await.status_code(), 401);
    let copy = server
        .get("/terminals")
        .add_header("cookie", &*cookie)
        .await;
    assert_eq!(copy.status_code(), 401);
    assert_eq!(
        Page::open(&server, &terminal.id, &headers).await.err(),
        Some(401)
    );
    // The other browser didn't sign out, and a token's holder never does: their sockets
    // stay, and they open new ones. The terminal goes on.
    other.type_in("another browser types\n").await;
    script.type_in("a token types\n").await;
    for page in [&mut other, &mut script] {
        page.until("another browser types").await;
        page.until("a token types").await;
    }
    assert!(Page::open(&server, &terminal.id, &elsewhere).await.is_ok());
    assert_eq!(terminal.ended(), None);
    let typed = given_back(&terminal).await;
    assert!(typed.starts_with("ready\r\nbefore\r\n"), "{typed}");
    assert!(!typed.contains("after"), "{typed}");

    // Whoever signs in again has the terminal again.
    let cookie = session_cookie(&server, &ctx).await;
    let headers = [("cookie", &*cookie), ("origin", &*own)];
    let mut page = Page::open(&server, &terminal.id, &headers).await.unwrap();
    let missed = page.until("a token types\r\n").await;
    assert_eq!(missed.matches("before").count(), 1);

    assert!(terminals.close(&terminal.id).await);
}

#[tokio::test]
#[serial]
async fn a_socket_ends_when_its_token_is_revoked() {
    let (server, ctx) = served().await;
    let sandbox = Sandbox::new("terminals-revoked");
    let terminals = Terminals::of(&ctx).unwrap();
    let command = "stty -echo; echo ready; cat";
    let terminal = terminals.open(&shell(&sandbox), "kept", command).unwrap();
    let all = token(&ctx, "all", "all").await;
    let headers = [("authorization", &*format!("Bearer {all}"))];
    let mut page = Page::open(&server, &terminal.id, &headers).await.unwrap();
    let mut quiet = Page::open(&server, &terminal.id, &headers).await.unwrap();
    page.until("ready").await;
    page.type_in("before\n").await;
    page.until("before").await;
    quiet.until("before").await;

    assert!(tokens::Model::revoke(&ctx.db, "all").await.unwrap());

    // m8r takes nothing more from the page, and ends its socket. It ends the socket of a
    // page that says nothing too, when it next asks.
    page.type_in("after\n").await;
    page.until_end().await;
    let read = tokio::time::timeout(RECHECK * 3, quiet.until_end()).await;
    assert!(read.is_ok(), "m8r kept the socket of a revoked token");
    // The terminal goes on, with nothing of that.
    assert_eq!(terminal.ended(), None);
    assert_eq!(given_back(&terminal).await, "ready\r\nbefore\r\n");
    assert_eq!(
        Page::open(&server, &terminal.id, &headers).await.err(),
        Some(401)
    );

    assert!(terminals.close(&terminal.id).await);
}

/// The one session that there is.
async fn session(ctx: &AppContext) -> sessions::Model {
    let mut all = sessions::Entity::find().all(&ctx.db).await.unwrap();
    assert_eq!(all.len(), 1);
    all.remove(0)
}

/// Make it a while since the session was last used, so the next use of it is written down.
async fn idle(ctx: &AppContext, session: &sessions::Model) -> sessions::Model {
    let mut row = session.clone().into_active_model();
    let before = chrono::Utc::now() - chrono::Duration::minutes(10);
    row.last_used_at = Set(before.into());
    row.update(&ctx.db).await.unwrap()
}

#[tokio::test]
#[serial]
async fn a_socket_ends_when_someone_else_ends_its_session() {
    let (server, ctx) = served().await;
    let sandbox = Sandbox::new("terminals-session-ended");
    let terminals = Terminals::of(&ctx).unwrap();
    let command = "stty -echo; echo ready; cat";
    let terminal = terminals.open(&shell(&sandbox), "kept", command).unwrap();
    let own = OWN.to_string();
    // A phone has a terminal open. Its session is the one to end.
    let phone = session_cookie(&server, &ctx).await;
    let ended = session(&ctx).await;
    let headers = [("cookie", &*phone), ("origin", &*own)];
    let mut page = Page::open(&server, &terminal.id, &headers).await.unwrap();
    let mut quiet = Page::open(&server, &terminal.id, &headers).await.unwrap();
    // The laptop signs in, and has a socket of its own.
    let laptop = session_cookie(&server, &ctx).await;
    let kept = [("cookie", &*laptop), ("origin", &*own)];
    let mut other = Page::open(&server, &terminal.id, &kept).await.unwrap();
    page.until("ready").await;
    page.type_in("before\n").await;
    for page in [&mut page, &mut quiet, &mut other] {
        page.until("before").await;
    }

    // The laptop ends the phone's session, on the Passkeys page.
    let end = server.post(&format!("/sessions/{}/end", ended.id));
    let end = end.add_header("sec-fetch-site", "same-origin").await;
    assert_eq!(end.status_code(), 303);

    // m8r takes nothing more from the phone's pages, and ends their sockets at once, the
    // one that says nothing too.
    page.type_in("after\n").await;
    page.until_end().await;
    let read = tokio::time::timeout(RECHECK / 2, quiet.until_end()).await;
    assert!(read.is_ok(), "m8r kept a socket after its session ended");
    assert_eq!(
        Page::open(&server, &terminal.id, &headers).await.err(),
        Some(401)
    );
    // The laptop's socket stays, and the terminal goes on.
    other.type_in("the laptop types\n").await;
    other.until("the laptop types").await;
    assert_eq!(terminal.ended(), None);
    let typed = given_back(&terminal).await;
    assert_eq!(typed, "ready\r\nbefore\r\nthe laptop types\r\n");

    // Sign out everywhere ends that one too.
    let end = server.post("/sessions/end");
    let end = end.add_header("sec-fetch-site", "same-origin").await;
    assert_eq!(end.status_code(), 303);
    let read = tokio::time::timeout(RECHECK / 2, other.until_end()).await;
    assert!(read.is_ok(), "m8r kept a socket after every session ended");

    assert!(terminals.close(&terminal.id).await);
}

#[tokio::test]
#[serial]
async fn a_socket_ends_when_its_session_does() {
    let (server, ctx) = served().await;
    let sandbox = Sandbox::new("terminals-session-end");
    let terminals = Terminals::of(&ctx).unwrap();
    let command = "stty -echo; echo ready; cat";
    let terminal = terminals.open(&shell(&sandbox), "kept", command).unwrap();
    let cookie = session_cookie(&server, &ctx).await;
    let own = OWN.to_string();
    let headers = [("cookie", &*cookie), ("origin", &*own)];
    let mut page = Page::open(&server, &terminal.id, &headers).await.unwrap();
    let mut quiet = Page::open(&server, &terminal.id, &headers).await.unwrap();
    page.until("ready").await;
    page.type_in("before\n").await;
    page.until("before").await;
    quiet.until("before").await;

    // The session's time is over, as its row says. Nothing tells m8r: no request ended it.
    let mut row = session(&ctx).await.into_active_model();
    row.expires_at = Set((chrono::Utc::now() - chrono::Duration::seconds(1)).into());
    row.update(&ctx.db).await.unwrap();

    // m8r takes nothing more from the page, and ends its socket. It ends the socket of a
    // page that says nothing too, when it next asks.
    page.type_in("after\n").await;
    page.until_end().await;
    let read = tokio::time::timeout(RECHECK * 3, quiet.until_end()).await;
    assert!(read.is_ok(), "m8r kept the socket of a session that ended");
    assert_eq!(terminal.ended(), None);
    assert_eq!(given_back(&terminal).await, "ready\r\nbefore\r\n");
    assert_eq!(
        Page::open(&server, &terminal.id, &headers).await.err(),
        Some(401)
    );

    assert!(terminals.close(&terminal.id).await);
}

#[tokio::test]
#[serial]
async fn what_someone_types_is_a_use_of_the_session_and_an_open_socket_is_none() {
    let (server, ctx) = served().await;
    let sandbox = Sandbox::new("terminals-session-use");
    let terminals = Terminals::of(&ctx).unwrap();
    let command = "stty -echo; echo ready; cat";
    let terminal = terminals.open(&shell(&sandbox), "kept", command).unwrap();
    let cookie = session_cookie(&server, &ctx).await;
    let own = OWN.to_string();
    let headers = [("cookie", &*cookie), ("origin", &*own)];
    let mut page = Page::open(&server, &terminal.id, &headers).await.unwrap();
    page.until("ready").await;
    let started = session(&ctx).await;

    // The socket is open, the terminal prints, and the page says how big it is. m8r asks
    // the guard again all the while. None of that is a use.
    let before = idle(&ctx, &started).await;
    page.resize(30, 100).await;
    assert!(terminal.write(b"the terminal prints\n".to_vec()).await);
    page.until("the terminal prints").await;
    tokio::time::sleep(RECHECK + Duration::from_secs(1)).await;
    assert_eq!(session(&ctx).await.last_used_at, before.last_used_at);

    // Someone types: that's a use, as a request is. It moves no other time of the session.
    page.type_in("typed\n").await;
    page.until("typed").await;
    let used = session(&ctx).await;
    let since = chrono::Utc::now() - used.last_used_at.to_utc();
    assert!(since < chrono::Duration::seconds(30), "{since}");
    assert_eq!(used.expires_at, started.expires_at);

    // A token's holder types with no session, so that's a use of none.
    let before = idle(&ctx, &started).await;
    let all = token(&ctx, "all", "all").await;
    let with_token = [("authorization", &*format!("Bearer {all}"))];
    let mut script = Page::open(&server, &terminal.id, &with_token)
        .await
        .unwrap();
    script.type_in("a token types\n").await;
    script.until("a token types").await;
    assert_eq!(session(&ctx).await.last_used_at, before.last_used_at);

    assert!(terminals.close(&terminal.id).await);
}

#[tokio::test]
#[serial]
async fn a_paste_arrives_whole_and_a_message_that_is_too_big_ends_the_socket() {
    let (server, ctx) = served().await;
    let sandbox = Sandbox::new("terminals-paste");
    let terminals = Terminals::of(&ctx).unwrap();
    // It counts the characters of 1024 lines, and then of 2 more.
    let count = |lines: u16| format!("$(head -n {lines} | wc -c | tr -d ' ')");
    let (first, then) = (count(1024), count(2));
    let command = &format!("stty -echo; echo ready; echo first {first}; echo then {then}; cat");
    let terminal = terminals.open(&shell(&sandbox), "paste", command).unwrap();
    let all = token(&ctx, "all", "all").await;
    let headers = [("authorization", &*format!("Bearer {all}"))];
    let line = format!("{}\n", "x".repeat(63));

    // As much as m8r takes in one message: far more than the terminal takes at a time.
    let mut page = Page::open(&server, &terminal.id, &headers).await.unwrap();
    page.until("ready").await;
    assert_eq!(line.len() * 1024, MESSAGE);
    page.type_in(&line.repeat(1024)).await;
    page.until("first 65536").await;

    // One character more, and m8r ends the socket, perhaps before all of it is sent. The
    // terminal gets none of it.
    let too_big = Message::Binary(format!("{}\n", line.repeat(1024)).into_bytes().into());
    let _ = page.socket.send(too_big).await;
    page.until_end().await;
    assert_eq!(terminal.ended(), None);
    let mut page = Page::open(&server, &terminal.id, &headers).await.unwrap();
    page.type_in("one\ntwo\n").await;
    let printed = page.until("then ").await;
    assert_eq!(
        page.until("\r\nthen 8\r\n").await,
        "ready\r\nfirst 65536\r\nthen 8\r\n",
        "{printed}"
    );

    assert!(terminals.close(&terminal.id).await);
    page.until_end().await;
    assert_eq!(page.events.last().unwrap()["exit_status"], Value::Null);
}

#[tokio::test]
#[serial]
async fn the_pages_open_show_and_close_a_terminal() {
    let sandbox = Sandbox::new("terminals-pages");
    // "New terminal" opens the login shell of m8r's settings. Here that's one which reads
    // nobody's profile and keeps no history: a terminal's home is the developer's own.
    let login = shell(&sandbox);
    let (mut request, ctx) = served_with(|config| {
        config.settings.as_mut().unwrap()["shell"] = json!(login);
    })
    .await;
    crate::support::sign_in(&request, &ctx).await;
    // As a browser says of a form on one of m8r's own pages.
    request.add_header("sec-fetch-site", "same-origin");
    {
        let res = request.get("/terminals").await;
        assert_eq!(res.status_code(), 200);
        assert_eq!(res.header("content-security-policy"), POLICY);
        let page = res.text();
        assert!(
            page.contains(r#"<a href="/terminals" aria-current="page">Terminals</a>"#),
            "{page}"
        );
        assert!(page.contains("No terminals."), "{page}");
        assert!(page.contains("m8r keeps 8 terminals at most."), "{page}");

        // "New terminal" opens the login shell, and goes to its page.
        let res = request.post("/terminals").await;
        assert_eq!(res.status_code(), 303);
        let terminal = Terminals::of(&ctx).unwrap().list().remove(0);
        let (id, path) = (&terminal.id, terminal.path());
        assert_eq!((&*terminal.name, &*terminal.command), ("login shell", ""));
        assert_eq!(location(&res), path);
        let res = request.get(&path).await;
        assert_eq!(res.status_code(), 200);
        assert_eq!(res.header("content-security-policy"), POLICY);
        let page = res.text();
        let heading = format!("<h1>Terminal {id}: login shell</h1>");
        assert!(page.contains(&heading), "{page}");
        let socket = format!(r#"data-socket="/api/terminals/{id}/socket""#);
        assert!(page.contains(&socket), "{page}");

        // The page loads m8r's own files and nothing else: the brand's mark, and xterm.js,
        // its styles and the page's script, each at an address that names its version.
        let (mark, scripts): (Vec<&str>, Vec<&str>) = attributes(&page, "src")
            .into_iter()
            .partition(|address| address.starts_with("/static/brand/"));
        assert_eq!(mark, ["/static/brand/m8r-icon-light.svg"]);
        assert_eq!(scripts.len(), 3, "{scripts:?}");
        assert_eq!(
            scripts[..2],
            [
                format!("/static/vendor/xterm/xterm.js?v={XTERM}"),
                format!("/static/vendor/xterm/addon-fit.js?v={XTERM_FIT}"),
            ]
        );
        assert!(
            scripts[2].starts_with("/static/terminals.js?v="),
            "{scripts:?}"
        );
        let styles = format!("/static/vendor/xterm/xterm.css?v={XTERM}");
        assert!(attributes(&page, "href").contains(&&*styles), "{page}");
        for address in attributes(&page, "href").iter().chain(&scripts) {
            assert!(
                address.starts_with('/') && !address.starts_with("//"),
                "{address}"
            );
        }
        assert!(
            !page.contains("http://") && !page.contains("https://"),
            "{page}"
        );
        for address in scripts.iter().chain([&&*styles]) {
            let res = request.get(address).await;
            assert_eq!(res.status_code(), 200, "{address}");
            assert!(res.text().len() > 1000, "{address}");
        }

        // The list has it.
        let page = request.get("/terminals").await.text();
        let link = format!(r#"<a href="{path}">login shell</a>"#);
        assert!(page.contains(&link), "{page}");
        assert!(
            page.contains(r#"<span class="status running">running</span>"#),
            "{page}"
        );
        // On a narrow screen a row has no head over it, so these say their columns' names.
        for label in ["Status", "Created at"] {
            let cell = format!(r#"<td class="nowrap" data-label="{label}">"#);
            assert!(page.contains(&cell), "{page}");
        }

        // "Close" ends it, and m8r forgets it. To close it again is no error.
        for _ in 0..2 {
            let res = request.post(&format!("{path}/close")).await;
            assert_eq!(res.status_code(), 303);
            assert_eq!(location(&res), "/terminals");
        }
        assert_eq!(request.get(&path).await.status_code(), 404);
        assert!(Terminals::of(&ctx).unwrap().list().is_empty());
        // The next one doesn't get its ID.
        let res = request.post("/terminals").await;
        let next = Terminals::of(&ctx).unwrap().list().remove(0);
        assert_eq!(location(&res), next.path());
        assert_ne!(next.id, terminal.id);
        assert!(Terminals::of(&ctx).unwrap().close(&next.id).await);
    }
}

#[tokio::test]
#[serial]
async fn the_pages_show_a_terminals_own_words_as_text() {
    signed_in(|request, ctx| async move {
        let sandbox = Sandbox::new("terminals-escape");
        let terminals = Terminals::of(&ctx).unwrap();
        let name = "<script>alert(1)</script>";
        let command = "echo '<b>bold</b>' \"&\"; exit 4";
        let terminal = terminals.open(&shell(&sandbox), name, command).unwrap();
        assert_eq!(terminal.exit_status().await, Some(4));

        for path in ["/terminals", &*terminal.path()] {
            let page = request.get(path).await.text();
            assert!(!page.contains("<script>alert"), "{page}");
            assert!(page.contains("&lt;script&gt;alert(1)&lt;"), "{page}");
            assert!(!page.contains("<b>bold"), "{page}");
            let command = "echo &#39;&lt;b&gt;bold&lt;/b&gt;&#39; &quot;&amp;&quot;; exit 4";
            assert!(page.contains(command), "{page}");
        }
        // One that ended stays in the list, which says how it ended.
        let page = request.get("/terminals").await.text();
        assert!(
            page.contains(
                r#"<span class="status ended">ended</span><br><small>exit status 4</small>"#
            ),
            "{page}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_page_says_when_m8r_keeps_no_more_terminals() {
    signed_in(|request, ctx| async move {
        let sandbox = Sandbox::new("terminals-full");
        let terminals = Terminals::of(&ctx).unwrap();
        let shell = shell(&sandbox);
        for _ in 0..MAX {
            terminals.open(&shell, "one of many", "cat").unwrap();
        }
        let full = "8 terminals are open, and m8r keeps no more. Close one first.";

        let page = request.get("/terminals").await.text();
        assert!(page.contains(full), "{page}");
        assert!(
            page.contains(r#"<button class="primary" disabled>"#),
            "{page}"
        );

        // A page from before still has the button. The answer says it one time, beside
        // the button, as the list does.
        let res = request.post("/terminals").await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert_eq!(page.matches(full).count(), 1, "{page}");
        assert!(
            page.contains(&format!(r#"<span class="muted">{full}</span>"#)),
            "{page}"
        );
        assert_eq!(terminals.list().len(), MAX);

        // One that's closed makes room.
        let close = format!("{}/close", terminals.list()[2].path());
        assert_eq!(request.post(&close).await.status_code(), 303);
        let page = request.get("/terminals").await.text();
        assert!(!page.contains(full), "{page}");
        assert!(page.contains(r#"<button class="primary">"#), "{page}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_address_with_no_terminal_shows_the_list_which_says_that_the_terminal_is_gone() {
    signed_in(|request, ctx| async move {
        let sandbox = Sandbox::new("terminals-gone");
        let terminals = Terminals::of(&ctx).unwrap();
        let shell = shell(&sandbox);
        let gone = "<div class=\"problem\" id=\"gone\">That terminal is gone, and m8r keeps \
                    nothing of it: someone closed it, a new terminal took its place, or m8r \
                    started again.</div>";
        let words = |page: String| page.split_whitespace().collect::<Vec<_>>().join(" ");
        // The list by itself says nothing of it.
        let page = words(request.get("/terminals").await.text());
        assert!(!page.contains(r#"id="gone""#), "{page}");

        // A terminal that someone closed, and an address that has none, as every terminal's
        // address after a restart: a page that's left from before, or a bookmark.
        let terminal = terminals.open(&shell, "login shell", "").unwrap();
        let path = terminal.path();
        assert_eq!(request.get(&path).await.status_code(), 200);
        assert!(terminals.close(&terminal.id).await);
        for path in [path.as_str(), "/terminals/nope1234"] {
            let res = request.get(path).await;
            // A terminal's page asks for its own address when it lost its terminal, and
            // reads this status as "gone".
            assert_eq!(res.status_code(), 404, "{path}");
            assert_eq!(request.method(Method::HEAD, path).await.status_code(), 404);
            assert_eq!(res.header("content-security-policy"), POLICY);
            // The answer is the list, as a page, with one line more.
            let page = words(res.text());
            assert!(page.contains("<title>Terminals · m8r</title>"), "{page}");
            assert!(page.contains(gone), "{page}");
            assert!(page.contains("No terminals."), "{page}");
            assert!(!page.contains("not_found"), "{page}");
        }

        // The line is there with every place taken too.
        for _ in 0..MAX {
            terminals.open(&shell, "one of many", "cat").unwrap();
        }
        let page = words(request.get("/terminals/nope1234").await.text());
        assert!(page.contains(gone), "{page}");
        assert!(page.contains("8 terminals are open"), "{page}");
    })
    .await;
}

#[test]
fn the_xterm_files_are_the_ones_that_their_readme_names() {
    let dir = std::path::Path::new("assets/static/vendor/xterm");
    let readme = fs::read_to_string(dir.join("README.md")).unwrap();

    // The versions that the pages ask for.
    assert!(
        readme.contains(&format!("| `@xterm/xterm`     | {XTERM} ")),
        "{readme}"
    );
    assert!(
        readme.contains(&format!("| `@xterm/addon-fit` | {XTERM_FIT} ")),
        "{readme}"
    );
    // The files, as the packages have them.
    for name in ["xterm.js", "xterm.css", "addon-fit.js"] {
        let digest = format!("{:x}", Sha256::digest(fs::read(dir.join(name)).unwrap()));
        assert!(readme.contains(&format!("{digest}  {name}\n")), "{name}");
    }
    for name in ["LICENSE.xterm", "LICENSE.addon-fit"] {
        let license = fs::read_to_string(dir.join(name)).unwrap();
        assert!(license.contains("Permission is hereby granted, free of charge"));
    }
}
