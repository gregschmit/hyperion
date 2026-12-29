//! How m8r reads an OAuth client's document. A stranger chose the address, so m8r asks only
//! the public internet, over TLS that it can check, and it reads a small answer.

use std::{net::IpAddr, time::Instant};

use m8r::fetch::{document, is_public, Policy, LIMIT, TIME_LIMIT};
use url::Url;

use crate::support::site::Site;

/// Read the document at `address`, as `policy` allows.
async fn read(address: &str, policy: &Policy) -> Result<Vec<u8>, String> {
    document(&Url::parse(address).unwrap(), policy).await
}

/// The site's certificate, and the addresses that m8r asks in real use: this host isn't one.
fn public_only(site: &Site) -> Policy {
    Policy {
        roots: site.policy.roots.clone(),
        allows: is_public,
    }
}

#[test]
fn only_an_address_of_the_public_internet_is_public() {
    for public in [
        "1.1.1.1",
        "8.8.8.8",
        "93.184.216.34",
        "100.63.255.255",
        "100.128.0.0",
        "172.15.255.255",
        "172.32.0.1",
        "198.17.255.255",
        "198.20.0.1",
        "223.255.255.254",
        "2606:4700:4700::1111",
        "2a00:1450:4001:81b::200e",
        "2001:4860:4860::8888",
    ] {
        let address: IpAddr = public.parse().unwrap();
        assert!(is_public(address), "{public}");
    }
    for private in [
        // This host, and this network.
        "127.0.0.1",
        "127.255.255.254",
        "0.0.0.0",
        "0.1.2.3",
        "::1",
        "::",
        // A home's or an office's own.
        "10.0.0.1",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.1",
        "fd00::1",
        "fc00::1",
        // The link's own, where a cloud keeps its metadata.
        "169.254.169.254",
        "fe80::1",
        // Shared with the provider, and what's set apart.
        "100.64.0.1",
        "100.127.255.255",
        "192.0.0.1",
        "192.0.2.1",
        "192.88.99.1",
        "198.18.0.1",
        "198.19.255.255",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "239.255.255.255",
        "240.0.0.1",
        "255.255.255.255",
        "ff02::1",
        "2001:db8::1",
        "3fff::1",
        "2001::1",
        "2001:10::1",
        "100::1",
        // An IPv4 address in the dress of an IPv6 address.
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "::ffff:8.8.8.8",
        "::127.0.0.1",
        "64:ff9b::7f00:1",
        "64:ff9b::808:808",
        "2002:7f00:1::1",
        "2002:0a00:1::1",
    ] {
        let address: IpAddr = private.parse().unwrap();
        assert!(!is_public(address), "{private}");
    }
}

#[tokio::test]
async fn a_document_is_read_over_tls() {
    let site = Site::start().await;
    let body = br#"{"client_id": "https://localhost/client.json"}"#;
    site.serves(body);

    let got = read(&site.address("/client.json?v=2"), &site.policy).await;
    assert_eq!(got.unwrap(), body);
    let requests = site.requests();
    assert_eq!(requests.len(), 1);
    let head = requests[0].to_lowercase();
    assert!(
        head.starts_with("get /client.json?v=2 http/1.1\r\n"),
        "{head}"
    );
    assert!(
        head.contains(&format!("\r\nhost: localhost:{}\r\n", site.port)),
        "{head}"
    );
    assert!(head.contains("\r\naccept: application/json\r\n"), "{head}");
    assert!(head.contains("\r\nuser-agent: m8r/"), "{head}");
    // m8r sends nothing of its own: no cookie, and no word of who asked.
    assert!(
        !head.contains("cookie") && !head.contains("authorization"),
        "{head}"
    );

    // An answer with no length works too: it ends when the site hangs up.
    site.answers("HTTP/1.1 200 OK\r\n\r\n{}");
    let got = read(&site.address("/client.json"), &site.policy).await;
    assert_eq!(got.unwrap(), b"{}");
}

#[tokio::test]
async fn m8r_asks_no_address_that_is_not_of_the_public_internet() {
    let site = Site::start().await;
    site.serves(b"{}");
    let policy = public_only(&site);
    let port = site.port;

    for address in [
        // The site itself, by its name and by each way to write this host.
        format!("https://localhost:{port}/client.json"),
        format!("https://127.0.0.1:{port}/client.json"),
        format!("https://[::1]:{port}/client.json"),
        format!("https://127.1:{port}/client.json"),
        format!("https://2130706433:{port}/client.json"),
        format!("https://0x7f000001:{port}/client.json"),
        format!("https://[::ffff:127.0.0.1]:{port}/client.json"),
        format!("https://0.0.0.0:{port}/client.json"),
        // The network that m8r's host is on, and where a cloud keeps its secrets.
        "https://192.168.1.1/client.json".to_string(),
        "https://10.0.0.1/client.json".to_string(),
        "https://169.254.169.254/latest/meta-data".to_string(),
        "https://[fe80::1]/client.json".to_string(),
        "https://[fd00::1]/client.json".to_string(),
    ] {
        let refused = read(&address, &policy).await.unwrap_err();
        assert!(refused.contains("public internet"), "{address}: {refused}");
    }
    // m8r refused each before it connected.
    assert_eq!(site.connections(), 0);

    // Only HTTPS, whatever the address.
    for address in [
        format!("http://localhost:{port}/client.json"),
        "http://example.com/client.json".to_string(),
        "ftp://example.com/client.json".to_string(),
        "file:///etc/passwd".to_string(),
    ] {
        let refused = read(&address, &site.policy).await.unwrap_err();
        assert!(refused.contains("HTTPS"), "{address}: {refused}");
    }
    assert_eq!(site.connections(), 0);
}

#[tokio::test]
async fn a_site_must_show_a_certificate_that_m8r_can_check() {
    let site = Site::start().await;
    site.serves(b"{}");

    // The authorities that browsers trust didn't sign this one.
    let strangers = Policy {
        allows: site.policy.allows,
        ..Policy::web()
    };
    let refused = read(&site.address("/client.json"), &strangers).await;
    assert!(refused.unwrap_err().contains("safe connection"));
    // The certificate is for the name `localhost`, and not for this address.
    let address = format!("https://127.0.0.1:{}/client.json", site.port);
    let refused = read(&address, &site.policy).await;
    assert!(refused.unwrap_err().contains("safe connection"));
    // Neither got as far as a request.
    assert!(site.requests().iter().all(String::is_empty));

    // Nothing listens there.
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let address = format!("https://localhost:{closed}/client.json");
    let refused = read(&address, &site.policy).await;
    assert!(refused.unwrap_err().contains("couldn't connect"));
}

#[tokio::test]
async fn a_redirect_or_an_error_is_no_document() {
    let site = Site::start().await;

    // m8r doesn't follow: the next address is one that nobody checked.
    for status in [
        "301 Moved Permanently",
        "302 Found",
        "303 See Other",
        "307 Temporary Redirect",
        "308 Permanent Redirect",
    ] {
        site.answers(format!(
            "HTTP/1.1 {status}\r\nlocation: https://localhost:{}/other.json\r\n\
             content-length: 0\r\n\r\n",
            site.port
        ));
        let refused = read(&site.address("/client.json"), &site.policy).await;
        let refused = refused.unwrap_err();
        assert!(refused.contains(&format!("answered {status}")), "{refused}");
    }
    let requests = site.requests();
    assert_eq!(requests.len(), 5);
    assert!(requests
        .iter()
        .all(|head| head.starts_with("GET /client.json ")));

    for status in [
        "404 Not Found",
        "500 Internal Server Error",
        "204 No Content",
    ] {
        site.answers(format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\n\r\n"));
        let refused = read(&site.address("/client.json"), &site.policy).await;
        assert!(refused.unwrap_err().contains("answered"), "{status}");
    }
    // Not an HTTP answer at all.
    site.answers("hello\r\n\r\n");
    let refused = read(&site.address("/client.json"), &site.policy).await;
    assert!(refused.unwrap_err().contains("didn't answer"));
}

#[tokio::test]
async fn m8r_reads_a_small_answer_only() {
    let site = Site::start().await;
    let at = site.address("/client.json");

    // As long as a document can be.
    site.serves(&vec![b' '; LIMIT]);
    assert_eq!(read(&at, &site.policy).await.unwrap().len(), LIMIT);
    assert_eq!(LIMIT, 5 * 1024);
    // One byte more.
    site.serves(&vec![b' '; LIMIT + 1]);
    let refused = read(&at, &site.policy).await.unwrap_err();
    assert!(refused.contains("at most 5120 bytes"), "{refused}");
    // An answer that doesn't say how long it is, and goes on.
    let mut endless = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
    endless.extend(vec![b' '; 100 * 1024]);
    site.answers(endless);
    let refused = read(&at, &site.policy).await.unwrap_err();
    assert!(refused.contains("at most 5120 bytes"), "{refused}");
    // And one whose head goes on.
    let mut head = b"HTTP/1.1 200 OK\r\n".to_vec();
    for n in 0..2000 {
        head.extend(format!("x-filler-{n}: {}\r\n", "a".repeat(100)).as_bytes());
    }
    head.extend(b"content-length: 2\r\n\r\n{}");
    site.answers(head);
    let refused = read(&at, &site.policy).await.unwrap_err();
    assert!(refused.contains("didn't answer"), "{refused}");
}

#[tokio::test]
async fn m8r_gives_up_on_a_site_that_takes_too_long() {
    let site = Site::start().await;
    site.stalls();

    let started = Instant::now();
    let refused = read(&site.address("/client.json"), &site.policy).await;
    assert!(refused.unwrap_err().contains("didn't answer in 5 seconds"));
    let waited = started.elapsed();
    assert!(
        waited >= TIME_LIMIT && waited < TIME_LIMIT * 3,
        "{waited:?}"
    );
    assert_eq!(site.connections(), 1);
}
