//! How m8r reads a client's metadata document: an OAuth client names itself by the HTTPS
//! address of a document that describes it (see `models::oauth_clients`).
//!
//! A stranger chose that address, and m8r is on a router. So m8r asks only over HTTPS, only an
//! address of the public internet, and it connects to the very address that it checked: a name
//! can't give one address for the check and another for the connection. It follows no
//! redirect, and it reads a small answer for a short time.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use http_body_util::{BodyExt, Empty, Limited};
use hyper::{
    body::Bytes,
    client::conn::http1,
    header::{ACCEPT, CONNECTION, HOST, USER_AGENT},
    Request, StatusCode,
};
use hyper_util::rt::TokioIo;
use rustls::{pki_types::ServerName, ClientConfig, RootCertStore};
use tokio::net::{lookup_host, TcpStream};
use tokio_rustls::TlsConnector;
use url::{Host, Position, Url};

use crate::models::Checked;

/// How long a document can be, in bytes. The draft that defines these documents recommends
/// 5 kilobytes.
pub const LIMIT: usize = 5 * 1024;

/// How long the whole of it can take: the name, the connection and the answer.
pub const TIME_LIMIT: Duration = Duration::from_secs(5);

/// How much of an answer m8r holds at a time, which is also how long its head can be.
const HEAD_LIMIT: usize = 16 * 1024;

/// Where m8r may connect, and whose certificates it believes. A test has its own: it serves a
/// document on this host, with a certificate that it made.
#[derive(Clone)]
pub struct Policy {
    pub roots: Arc<RootCertStore>,
    pub allows: fn(IpAddr) -> bool,
}

impl Policy {
    /// The public internet, and the certificate authorities that browsers trust.
    #[must_use]
    pub fn web() -> Self {
        let roots = webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect();
        Self {
            roots: Arc::new(roots),
            allows: is_public,
        }
    }
}

/// Whether an address is one of the public internet. The loopback, private, link-local and
/// shared ranges aren't, and neither is what's set apart for documentation, tests, multicast
/// and later use. An IPv6 address counts only if it's global unicast (`2000::/3`), so one that
/// wraps an IPv4 address doesn't count at all.
#[must_use]
pub fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    let special = address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_broadcast()
        || address.is_documentation()
        || address.is_multicast()
        // "This network", and what's reserved for later use.
        || a == 0
        || a >= 240
        // Shared between a provider and its customers (RFC 6598).
        || (a == 100 && (64..128).contains(&b))
        // Protocol assignments, the old 6to4 relays, and benchmarks.
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && (18..20).contains(&b));
    !special
}

fn is_public_v6(address: Ipv6Addr) -> bool {
    let [first, second, ..] = address.segments();
    let global = first & 0xe000 == 0x2000;
    // In `2000::/3`: protocol assignments (Teredo among them), documentation, and 6to4, which
    // wraps an IPv4 address.
    let special = (first == 0x2001 && second < 0x0200)
        || (first == 0x2001 && second == 0x0db8)
        || first == 0x2002
        || (first == 0x3fff && second < 0x1000);
    global && !special
}

/// Read the document at `url`. Err: why m8r has none, for the owner to read.
pub async fn document(url: &Url, policy: &Policy) -> Checked<Vec<u8>> {
    match tokio::time::timeout(TIME_LIMIT, read(url, policy)).await {
        Ok(read) => read,
        Err(_) => Err(format!(
            "It didn't answer in {} seconds.",
            TIME_LIMIT.as_secs()
        )),
    }
}

async fn read(url: &Url, policy: &Policy) -> Checked<Vec<u8>> {
    if url.scheme() != "https" {
        return Err("Its address isn't an HTTPS address.".to_string());
    }
    let port = url.port().unwrap_or(443);
    let (name, addresses) = match url.host() {
        Some(Host::Domain(name)) => {
            let found = lookup_host((name, port)).await;
            let found = found.map_err(|err| format!("m8r found no address for {name}: {err}."))?;
            (name.to_string(), found.collect())
        }
        Some(Host::Ipv4(ip)) => (ip.to_string(), vec![SocketAddr::from((ip, port))]),
        Some(Host::Ipv6(ip)) => (ip.to_string(), vec![SocketAddr::from((ip, port))]),
        None => return Err("Its address has no host.".to_string()),
    };
    // All of them: a name that also gives a private address isn't one to trust with a guess
    // at which of them m8r takes.
    if addresses.is_empty()
        || !addresses
            .iter()
            .all(|address| (policy.allows)(address.ip()))
    {
        return Err(format!(
            "{name} isn't at an address of the public internet, and m8r asks no other."
        ));
    }

    let tcp = TcpStream::connect(addresses.as_slice()).await;
    let tcp = tcp.map_err(|err| format!("m8r couldn't connect to {name}: {err}."))?;
    let server = ServerName::try_from(name.clone())
        .map_err(|_| format!("{name} isn't a name that a certificate can be for."))?;
    let tls = connector(policy)?.connect(server, tcp).await;
    let tls =
        tls.map_err(|err| format!("m8r couldn't make a safe connection to {name}: {err}."))?;

    let handshake = http1::Builder::new()
        .max_buf_size(HEAD_LIMIT)
        .handshake(TokioIo::new(tls));
    let (mut sender, connection) = handshake
        .await
        .map_err(|err| format!("{name} didn't answer as a web server: {err}."))?;
    let request = Request::get(&url[Position::BeforePath..Position::AfterQuery])
        .header(HOST, &url[Position::BeforeHost..Position::AfterPort])
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, concat!("m8r/", env!("CARGO_PKG_VERSION")))
        .header(CONNECTION, "close")
        .body(Empty::<Bytes>::new())
        .map_err(|err| format!("m8r couldn't ask for it: {err}."))?;
    // The connection makes progress only while something waits on it.
    let exchange = async move {
        let answer = sender.send_request(request).await;
        let answer = answer.map_err(|err| format!("{name} didn't answer: {err}."))?;
        // A redirect is an answer like any other that isn't the document: m8r doesn't follow.
        if answer.status() != StatusCode::OK {
            return Err(format!("{name} answered {}.", answer.status()));
        }
        let body = Limited::new(answer.into_body(), LIMIT).collect().await;
        let body = body.map_err(|err| {
            format!("m8r reads at most {LIMIT} bytes of a client's document: {err}.")
        })?;
        Ok(body.to_bytes().to_vec())
    };
    tokio::pin!(exchange);
    tokio::select! {
        // m8r has its answer, so it hangs up, whatever more the site has to say.
        document = &mut exchange => document,
        // The site hung up. What it sent before that is still there to read.
        _ = connection => exchange.await,
    }
}

/// What makes the TLS connection: only certificates of the policy's authorities count, and
/// the server must speak HTTP/1.1.
fn connector(policy: &Policy) -> Checked<TlsConnector> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| format!("m8r couldn't set up TLS: {err}."))?
        .with_root_certificates(policy.roots.clone())
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsConnector::from(Arc::new(config)))
}
