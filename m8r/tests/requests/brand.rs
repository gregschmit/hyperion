//! The brand: its files, which anyone may look at, the pages that name them, and its colors.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::SocketAddr,
};

use axum::http::Method;
use loco_rs::testing::{
    prelude::*,
    request::{request_with_config, RequestConfigBuilder},
};
use m8r::{app::App, views};
use serde_json::Value;
use serial_test::serial;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use crate::support::{location, queue, share_path, sign_in};

/// Where the brand's files are, and where they're served.
const FOLDER: &str = "assets/static/brand";
const BRAND: &str = "/static/brand/";

/// Each file in the folder, and what a browser must be told that it is.
const FILES: [(&str, &str); 11] = [
    ("apple-touch-icon.png", "image/png"),
    ("favicon.ico", "image/x-icon"),
    ("favicon.svg", "image/svg+xml"),
    ("icon-192.png", "image/png"),
    ("icon-512.png", "image/png"),
    ("icon-maskable-512.png", "image/png"),
    ("m8r-icon-dark.svg", "image/svg+xml"),
    ("m8r-icon-light.svg", "image/svg+xml"),
    ("m8r-logo-dark.svg", "image/svg+xml"),
    ("m8r-logo-light.svg", "image/svg+xml"),
    ("site.webmanifest", "application/manifest+json"),
];

/// What a page's head names for a browser: the icons, and the manifest.
const LINKS: [&str; 4] = [
    r#"<link rel="icon" href="/static/brand/favicon.ico" sizes="16x16 32x32 48x48">"#,
    r#"<link rel="icon" href="/static/brand/favicon.svg" type="image/svg+xml" sizes="any">"#,
    r#"<link rel="apple-touch-icon" href="/static/brand/apple-touch-icon.png" sizes="180x180">"#,
    r#"<link rel="manifest" href="/static/brand/site.webmanifest">"#,
];

/// A page's head, and the rest of it.
fn parts(page: &str) -> (&str, &str) {
    let (head, body) = page.split_once("</head>").unwrap();
    (head.split_once("<head>").unwrap().1, body)
}

/// The brand's files that a part of a page names, in the page's order.
fn named(part: &str) -> Vec<&str> {
    part.split("\"/static/brand/")
        .skip(1)
        .map(|rest| rest.split_once('"').unwrap().0)
        .collect()
}

/// The stylesheet's palette: each name, with its color on a light page and on a dark one.
fn palette() -> BTreeMap<String, (String, String)> {
    let styles = fs::read_to_string("assets/static/m8r.css").unwrap();
    let rule = styles.split_once(":root {").unwrap().1;
    let rule = rule.split_once('}').unwrap().0;
    rule.lines()
        .filter_map(|line| line.trim().strip_prefix("--")?.strip_suffix(';'))
        .map(|line| {
            let (name, value) = line.split_once(": ").unwrap();
            let both = value
                .strip_prefix("light-dark(")
                .and_then(|colors| colors.strip_suffix(')'))
                .and_then(|colors| colors.split_once(", "));
            let (light, dark) = both.unwrap_or((value, value));
            (name.to_string(), (light.to_string(), dark.to_string()))
        })
        .collect()
}

/// How much light a color gives, as WCAG measures it: its relative luminance.
fn luminance(color: &str) -> f64 {
    let hex = color.strip_prefix('#').filter(|hex| hex.len() == 6);
    let hex = hex.unwrap_or_else(|| panic!("{color} isn't a color as #rrggbb"));
    let part = |at: usize| {
        let part = f64::from(u8::from_str_radix(&hex[at..at + 2], 16).unwrap()) / 255.0;
        if part <= 0.04045 {
            part / 12.92
        } else {
            ((part + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * part(0) + 0.7152 * part(2) + 0.0722 * part(4)
}

/// The contrast of two colors, from 1 to 21.
fn contrast(one: &str, other: &str) -> f64 {
    let (one, other) = (luminance(one), luminance(other));
    (one.max(other) + 0.05) / (one.min(other) + 0.05)
}

/// What the head of every page says of the brand's colors, for the browser's own parts.
fn colors() -> [String; 3] {
    let (light, dark) = palette()["page"].clone();
    [
        r#"<meta name="color-scheme" content="light dark">"#.to_string(),
        format!(
            r#"<meta name="theme-color" content="{light}" media="(prefers-color-scheme: light)">"#
        ),
        format!(
            r#"<meta name="theme-color" content="{dark}" media="(prefers-color-scheme: dark)">"#
        ),
    ]
}

/// Send a request whose path is as the test wrote it, and give the answer's status and all
/// of its text. The test server's own client tidies a path first: it would take `..` out, so
/// the guard would never see it.
async fn raw(at: SocketAddr, method: &str, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(at).await.unwrap();
    let request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.unwrap();
    let answer = String::from_utf8_lossy(&answer).into_owned();
    let status = answer.split(' ').nth(1).and_then(|code| code.parse().ok());
    (status.unwrap_or_else(|| panic!("{path}: {answer}")), answer)
}

#[tokio::test]
#[serial]
async fn anyone_may_look_at_the_brands_files() {
    request::<App, _, _>(|request, _ctx| async move {
        for (file, kind) in FILES {
            let path = format!("{BRAND}{file}");
            let on_disk = fs::read(format!("{FOLDER}/{file}")).unwrap();

            let res = request.get(&path).await;
            assert_eq!(res.status_code(), 200, "{path}");
            assert_eq!(res.header("content-type"), kind, "{path}");
            assert!(res.as_bytes()[..] == on_disk[..], "{path}");
            // It starts no session.
            assert!(res.maybe_header("set-cookie").is_none(), "{path}");

            let res = request.method(Method::HEAD, &path).await;
            assert_eq!(res.status_code(), 200, "{path}");
            assert_eq!(res.header("content-type"), kind, "{path}");

            // A look, and no more: any other method is for someone that m8r knows.
            for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
                let res = request.method(method.clone(), &path).await;
                assert_eq!(res.status_code(), 401, "{method} {path}");
            }
        }

        // The guard reads nothing of who asks. So a link's token that's no good, or a token
        // that isn't m8r's, takes no file away.
        let icon = format!("{BRAND}favicon.svg");
        let res = request.get(&format!("{icon}?token=nonsense")).await;
        assert_eq!(res.status_code(), 200);
        assert!(res.maybe_header("set-cookie").is_none());
        let res = request.get(&icon).authorization_bearer("nonsense").await;
        assert_eq!(res.status_code(), 200);

        // A name that the folder doesn't hold gets the page for no such file, as it does
        // with a session. That page says nothing of m8r but its name.
        let res = request.get(&format!("{BRAND}nope.png")).await;
        let no_file = fs::read_to_string("assets/static/404.html").unwrap();
        assert_eq!(res.text(), no_file);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_neighbour_of_the_brands_files_still_needs_a_session() {
    let boot = boot_test::<App>().await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let router = boot.router.clone().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });

    // A request that's sent this way gets to the app: one of the files answers.
    let (status, answer) = raw(at, "GET", "/static/brand/favicon.svg").await;
    assert_eq!(status, 200, "{answer}");
    let icon = fs::read_to_string(format!("{FOLDER}/favicon.svg")).unwrap();
    assert!(answer.ends_with(&icon), "{answer}");

    for path in [
        // The other static files.
        "/static/m8r.css",
        "/static/passkeys.js",
        "/static/404.html",
        // A way out of the folder, as it is and with each of its parts encoded.
        "/static/brand/../m8r.css",
        "/static/brand/%2e%2e/m8r.css",
        "/static/brand/%2E%2E/m8r.css",
        "/static/brand/.%2e/m8r.css",
        "/static/brand/..%2fm8r.css",
        "/static/brand/..%2Fm8r.css",
        "/static/brand/%2e%2e%2fm8r.css",
        "/static/brand%2f..%2fm8r.css",
        "/static/brand%2ffavicon.svg",
        "/static/brand/..%252fm8r.css",
        "/static/brand/%252e%252e/m8r.css",
        "/static/brand/..\\m8r.css",
        "/static/brand/..%5cm8r.css",
        "/static/brand/favicon.svg/../../m8r.css",
        "/static/brand/favicon.svg/..%2f..%2fm8r.css",
        // A name that starts as the folder's does.
        "/static/brandx",
        "/static/brandx/favicon.svg",
        "/static/brand.css",
        // The folder itself, a folder in it, and a name that isn't plain.
        "/static/brand",
        "/static/brand/",
        "/static/brand//favicon.svg",
        "/static/brand/./favicon.svg",
        "/static/brand/favicon.svg/",
        "/static/brand/more/favicon.svg",
        "/static/brand/.hidden",
        "/static/brand/favicon.svg%00",
        "/static/brand/favicon.svg%20",
        "/static/brand/favicon.svg;x",
        "/static/brand/favicon%2esvg",
        // Another way to write the folder's address.
        "//static/brand/favicon.svg",
        "/static//brand/favicon.svg",
        "/static/./brand/favicon.svg",
        "/static/Brand/favicon.svg",
        "/STATIC/brand/favicon.svg",
        "/x/static/brand/favicon.svg",
        "/x/../static/brand/favicon.svg",
        // What isn't the address that a browser asks for by itself.
        "/favicon.ico/",
        "/favicon.icon",
        "/Favicon.ico",
        "/x/favicon.ico",
        "/static/favicon.ico",
        "//favicon.ico",
    ] {
        let (status, answer) = raw(at, "GET", path).await;
        assert_eq!(status, 401, "{path}: {answer}");
        // The answer is the sign-in page, and nothing of a file.
        assert!(answer.contains("Sign in to continue."), "{path}: {answer}");
        assert!(!answer.contains(".tabbed"), "{path}: {answer}");
    }
}

#[tokio::test]
#[serial]
async fn a_browser_that_asks_for_the_icon_by_itself_is_sent_to_it() {
    request::<App, _, _>(|request, _ctx| async move {
        for method in [Method::GET, Method::HEAD] {
            let res = request.method(method.clone(), "/favicon.ico").await;
            assert_eq!(res.status_code(), 307, "{method}");
            assert_eq!(location(&res), "/static/brand/favicon.ico", "{method}");
            assert!(res.maybe_header("set-cookie").is_none(), "{method}");
        }
        // The address has nothing to change.
        let res = request.post("/favicon.ico").await;
        assert_eq!(res.status_code(), 401);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn each_page_names_the_brands_files() {
    let config = RequestConfigBuilder::new().save_cookies(true).build();
    request_with_config::<App, _, _>(config, |request, ctx| async move {
        let [scheme, light, dark] = colors();
        let mut all = BTreeSet::new();
        let mut names = |part: &str| {
            let names: Vec<String> = named(part).into_iter().map(String::from).collect();
            all.extend(names.iter().cloned());
            names.join(" ")
        };
        let icons_and_manifest = "favicon.ico favicon.svg apple-touch-icon.png site.webmanifest";

        // A page that stands alone: the sign-in page, which each refusal is, and the page
        // for a static file that isn't there. Its head has the icons and the manifest, and
        // its body has the logo.
        let res = request.get("/").await;
        assert_eq!(res.status_code(), 401);
        let no_file = fs::read_to_string("assets/static/404.html").unwrap();
        for page in [res.text(), no_file] {
            let (head, body) = parts(&page);
            for line in LINKS.into_iter().chain([&*scheme, &*light, &*dark]) {
                assert!(head.contains(line), "{line}\n{page}");
            }
            assert_eq!(names(head), icons_and_manifest, "{page}");
            assert_eq!(
                names(body),
                "m8r-logo-dark.svg m8r-logo-light.svg",
                "{page}"
            );
            // Its colors are in it: it asks for no stylesheet, which its reader can't get.
            assert!(head.contains("--page: light-dark("), "{page}");
            assert!(!page.contains("stylesheet"), "{page}");
        }

        // A guest's page has the colors, and the mark beside the name. It names no icon and
        // no manifest: a guest reads one run, and has nothing to put on a home screen.
        let run = queue(&ctx.db, "review", "/home/m8r/git/rxg", "claude -p").await;
        let res = request.get(&share_path(&ctx, run.id, 60)).await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        let (head, body) = parts(&page);
        for line in [&scheme, &light, &dark] {
            assert!(head.contains(&**line), "{line}\n{page}");
        }
        assert!(!page.contains("<link"), "{page}");
        assert_eq!(names(head), "", "{page}");
        assert_eq!(
            names(body),
            "m8r-icon-dark.svg m8r-icon-light.svg",
            "{page}"
        );
        assert!(body.contains(r#"<span class="brand"><picture>"#), "{page}");

        // A page with a session has all of it, and the mark is the way home. The last one
        // says why there's no consent page, and its status says that too.
        sign_in(&request, &ctx).await;
        for (path, status) in [
            ("/", 200),
            ("/agents", 200),
            ("/agents/new", 200),
            ("/agents/1", 200),
            ("/agent_sessions?agent_id=1", 200),
            ("/agent_task_runs/1", 200),
            ("/git_items", 200),
            ("/agent_tasks", 200),
            ("/agent_tasks/new", 200),
            ("/agent_tasks/1/run", 200),
            ("/agent_task_runs?agent_task_id=1", 200),
            ("/repos", 200),
            ("/terminals", 200),
            ("/settings", 200),
            ("/tools", 200),
            ("/passkeys", 200),
            ("/connections", 200),
            ("/errors", 200),
            ("/oauth/authorize", 400),
        ] {
            let res = request.get(path).await;
            assert_eq!(res.status_code(), status, "{path}");
            let page = res.text();
            let (head, body) = parts(&page);
            for line in LINKS.into_iter().chain([&*scheme, &*light, &*dark]) {
                assert!(head.contains(line), "{path}: {line}\n{page}");
            }
            assert_eq!(names(head), icons_and_manifest, "{path}: {page}");
            assert_eq!(
                names(body),
                "m8r-icon-dark.svg m8r-icon-light.svg",
                "{path}: {page}"
            );
            assert!(
                body.contains(r#"<a class="brand" href="/"><picture>"#),
                "{path}: {page}"
            );
        }

        // The manifest names the rest. So the folder holds what a page or the manifest
        // names, and nothing that neither does.
        let manifest = fs::read_to_string(format!("{FOLDER}/site.webmanifest")).unwrap();
        let manifest: Value = serde_json::from_str(&manifest).unwrap();
        for icon in manifest["icons"].as_array().unwrap() {
            all.insert(icon["src"].as_str().unwrap().to_string());
        }
        let files: Vec<&str> = FILES.iter().map(|(file, _)| *file).collect();
        assert_eq!(all.iter().map(String::as_str).collect::<Vec<_>>(), files);
    })
    .await;
}

#[test]
fn the_folder_holds_the_brands_files_and_nothing_else() {
    let mut held = Vec::new();
    for entry in fs::read_dir(FOLDER).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            entry.file_type().unwrap().is_file(),
            "{FOLDER}/{name} is no plain file"
        );
        held.push(name);
    }
    held.sort();
    let files: Vec<&str> = FILES.iter().map(|(file, _)| *file).collect();
    assert_eq!(
        held, files,
        "Anyone can read whatever is in {FOLDER}, with no session. So it holds the brand's \
         own pictures and manifest, and nothing else may go there."
    );
}

#[test]
fn the_manifest_lets_a_phone_put_m8r_on_its_home_screen() {
    let manifest = fs::read_to_string(format!("{FOLDER}/site.webmanifest")).unwrap();
    let manifest: Value = serde_json::from_str(&manifest).unwrap();
    assert_eq!(manifest["name"], "m8r");
    assert_eq!(manifest["short_name"], "m8r");
    assert_eq!(manifest["display"], "standalone");
    assert_eq!(manifest["start_url"], "/");
    assert_eq!(manifest["scope"], "/");
    // The icons' own ground is the dark page's color, so the manifest's colors are that
    // too: while m8r starts, the phone shows an icon on them.
    let (_, dark) = palette()["page"].clone();
    assert_eq!(manifest["background_color"], *dark);
    assert_eq!(manifest["theme_color"], *dark);

    // Each icon is a PNG of the size that the manifest says, beside the manifest: its
    // address there has no folder.
    let mut purposes = Vec::new();
    for icon in manifest["icons"].as_array().unwrap() {
        let src = icon["src"].as_str().unwrap();
        assert!(!src.contains('/'), "{src}");
        assert_eq!(icon["type"], "image/png", "{src}");
        let png = fs::read(format!("{FOLDER}/{src}")).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "{src}");
        let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        assert_eq!(icon["sizes"], format!("{}x{}", side(16), side(20)), "{src}");
        purposes.push((
            icon["sizes"].as_str().unwrap(),
            icon["purpose"].as_str().unwrap_or("any"),
        ));
    }
    purposes.sort_unstable();
    assert_eq!(
        purposes,
        [
            ("192x192", "any"),
            ("512x512", "any"),
            ("512x512", "maskable")
        ]
    );
}

#[test]
fn the_page_for_no_such_file_is_a_page_that_stands_alone() {
    let path = "assets/static/404.html";
    let file = fs::read_to_string(path).unwrap();
    // What the page itself says is in the file alone: it's what comes after the logo.
    let said = file.split_once("</h1>\n").unwrap().1;
    let said = said.split_once("\n</body>").unwrap().0;
    assert!(said.contains("There is no such page."), "{said}");

    // The rest is what every such page has. The file server can't make it, so the file
    // holds it, and here it's kept the same.
    let made = views::alone(said);
    if file != made {
        let copy = "target/test-data/404.html";
        fs::create_dir_all("target/test-data").unwrap();
        fs::write(copy, &made).unwrap();
        panic!(
            "{path} isn't what `views::alone` makes of its words, as it is when the palette \
             or that page changes. What it must hold is in {copy}: copy that over it."
        );
    }
}

#[test]
fn text_is_easy_to_read_on_each_ground_light_and_dark() {
    let palette = palette();
    let color = |name: &str| {
        let found = palette.get(name);
        found.unwrap_or_else(|| panic!("the palette has no --{name}"))
    };
    // WCAG AA asks this much contrast of text with what's behind it.
    let enough = 4.5;
    let mut low = Vec::new();
    let mut measure = |text: &str, ground: &str| {
        let (text_colors, ground_colors) = (color(text), color(ground));
        for (scheme, text_color, ground_color) in [
            ("light", &text_colors.0, &ground_colors.0),
            ("dark", &text_colors.1, &ground_colors.1),
        ] {
            let ratio = contrast(text_color, ground_color);
            if ratio < enough {
                low.push(format!(
                    "--{text} on --{ground}, {scheme}: {text_color} on {ground_color} is \
                     {ratio:.2}"
                ));
            }
        }
    };
    for text in [
        "text",
        "muted",
        "link",
        "good",
        "bad",
        "wait",
        "note",
        "important",
    ] {
        for ground in ["page", "panel", "field"] {
            measure(text, ground);
        }
    }
    // A button that's filled with the brand's green.
    measure("on-accent", "accent");
    assert!(low.is_empty(), "Under {enough}:\n{}", low.join("\n"));

    // The measure itself: black on white is 21, and a color on itself is 1.
    assert!((contrast("#000000", "#ffffff") - 21.0).abs() < 1e-9);
    assert!((contrast("#48eb78", "#48eb78") - 1.0).abs() < 1e-9);
    // The brand's green and amber don't pass on ivory, which is why a light page has its
    // own colors to say the same as text.
    assert!(contrast("#48eb78", "#fff9ea") < enough);
    assert!(contrast("#ffb315", "#fff9ea") < enough);
}
