//! A stand-in for an OAuth client's website. It answers over TLS on this host, with a
//! certificate that it makes when it starts, so the repo keeps no private key.

use std::{
    collections::BTreeMap,
    net::IpAddr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use m8r::fetch::Policy;
use rustls::{
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
    RootCertStore, ServerConfig,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::TlsAcceptor;

#[derive(Clone)]
enum Answer {
    /// A whole HTTP answer, from its status line on.
    Bytes(Vec<u8>),
    /// It takes the request, and then says nothing.
    Silence,
}

pub struct Site {
    pub port: u16,
    /// What m8r must believe to read this site: its certificate, and that it may be on this
    /// host.
    pub policy: Policy,
    /// What every path answers, but for the paths that have a document of their own.
    answer: Arc<Mutex<Answer>>,
    documents: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    connections: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Site {
    /// Start a site at `https://localhost:<port>`. It answers 404 until it's told what to
    /// serve.
    pub async fn start() -> Self {
        let made = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let certificate = made.cert.der().clone();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(made.signing_key.serialize_der()));
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.clone()], key)
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let mut roots = RootCertStore::empty();
        roots.add(certificate).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = Self {
            port: listener.local_addr().unwrap().port(),
            policy: Policy {
                roots: Arc::new(roots),
                allows: |address: IpAddr| address.is_loopback(),
            },
            answer: Arc::new(Mutex::new(Answer::Bytes(
                b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n".to_vec(),
            ))),
            documents: Arc::default(),
            connections: Arc::default(),
            requests: Arc::default(),
        };
        let (answer, documents, connections, requests) = (
            site.answer.clone(),
            site.documents.clone(),
            site.connections.clone(),
            site.requests.clone(),
        );
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                connections.fetch_add(1, Ordering::SeqCst);
                let (acceptor, answer, documents, requests) = (
                    acceptor.clone(),
                    answer.clone(),
                    documents.clone(),
                    requests.clone(),
                );
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let mut head = Vec::new();
                    let mut buffer = [0; 1024];
                    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
                        match tls.read(&mut buffer).await {
                            Ok(0) | Err(_) => break,
                            Ok(read) => head.extend(&buffer[..read]),
                        }
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let path = head.split(' ').nth(1).unwrap_or_default();
                    let document = documents.lock().unwrap().get(path).cloned();
                    requests.lock().unwrap().push(head);
                    let answer = match document {
                        Some(document) => Answer::Bytes(document),
                        None => answer.lock().unwrap().clone(),
                    };
                    match answer {
                        Answer::Bytes(bytes) => {
                            let _ = tls.write_all(&bytes).await;
                            let _ = tls.shutdown().await;
                        }
                        Answer::Silence => tokio::time::sleep(Duration::from_secs(60)).await,
                    }
                });
            }
        });
        site
    }

    /// The address of `path` on this site.
    pub fn address(&self, path: &str) -> String {
        format!("https://localhost:{}{path}", self.port)
    }

    /// Serve these bytes to every request, whatever its path: a whole HTTP answer.
    pub fn answers(&self, answer: impl Into<Vec<u8>>) {
        self.documents.lock().unwrap().clear();
        *self.answer.lock().unwrap() = Answer::Bytes(answer.into());
    }

    /// Serve `body` as JSON to every request, whatever its path.
    pub fn serves(&self, body: &[u8]) {
        self.answers(json(body));
    }

    /// Serve a client's document at `path`, with these redirect URIs, beside the documents
    /// at other paths. It gives the document's address: the client's `client_id`.
    pub fn serves_client(&self, path: &str, client_name: &str, redirect_uris: &[&str]) -> String {
        let client_id = self.address(path);
        let document = serde_json::json!({
            "client_id": client_id,
            "client_name": client_name,
            "redirect_uris": redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        });
        let answer = json(document.to_string().as_bytes());
        self.documents
            .lock()
            .unwrap()
            .insert(path.to_string(), answer);
        client_id
    }

    /// Take every request, and answer none.
    pub fn stalls(&self) {
        self.documents.lock().unwrap().clear();
        *self.answer.lock().unwrap() = Answer::Silence;
    }

    /// How many connections the site got, whatever came of them.
    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// The head of each request that the site got.
    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

/// A whole HTTP answer with `body` as JSON.
fn json(body: &[u8]) -> Vec<u8> {
    let mut answer = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    answer.extend(body);
    answer
}
