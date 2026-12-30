//! m8r as a process, started as an install starts it, with a home and a data directory of
//! its own. Where it manages its account, a start sees to the account's name and SSH key, the
//! files of the data directory say what the next start applies, and a save that changes one
//! of those restarts m8r. Where it manages none, it leaves the home alone.
//!
//! The process's log is here too, so a test can see what it says of who got in, and that
//! it holds no token of a share link and no sign-in code.
//!
//! Only the pages start here, never the scheduler.

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, SystemTime},
};

use m8r::models::tokens;
use sea_orm::Database;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::{Child, Command},
};

use crate::support::queue;

/// How long m8r gets to start or to end, on a machine that's busy with other work.
const LIMIT: Duration = Duration::from_secs(120);

const FORM: &str = "application/x-www-form-urlencoded";
const JSON: &str = "application/json";

/// An install in a directory of its own: the account's home, and m8r's data directory with
/// the database in it.
struct Install {
    dir: PathBuf,
    home: PathBuf,
    data: PathBuf,
    port: u16,
    /// Where people reach m8r, as its environment says it (`HOST`).
    host: &'static str,
}

impl Install {
    fn new(name: &str, host: &'static str) -> Self {
        let dir = std::env::current_dir()
            .unwrap()
            .join("target/test-data")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        let (home, data) = (dir.join("home"), dir.join("data"));
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data).unwrap();
        // A port where nothing listens.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        Self {
            dir,
            home,
            data,
            port,
            host,
        }
    }

    fn database(&self) -> String {
        format!("sqlite://{}/m8r.sqlite?mode=rwc", self.data.display())
    }

    fn log(&self) -> PathBuf {
        self.dir.join("log")
    }

    /// What the files of the data directory say to what starts m8r: `username`, `fqdn` and
    /// `memory_limit_gb`. None with no such file.
    fn files(&self) -> [Option<String>; 3] {
        ["username", "fqdn", "memory_limit_gb"]
            .map(|name| fs::read_to_string(self.data.join(name)).ok())
    }

    /// Where the account's key pair is: the directory, the private key and the public key.
    fn key_files(&self) -> (PathBuf, PathBuf, PathBuf) {
        let dir = self.home.join(".ssh");
        (
            dir.clone(),
            dir.join("id_ed25519"),
            dir.join("id_ed25519.pub"),
        )
    }

    /// m8r's command with production's config, for this install. It gets nothing of this
    /// process's environment but the `PATH`.
    fn command(&self, managed: bool) -> Command {
        let root = std::env::current_dir().unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_m8r-cli"));
        command
            // The views and the stylesheet are from here.
            .current_dir(&root)
            .env_clear()
            .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
            .env("LOCO_ENV", "production")
            .env("LOCO_CONFIG_FOLDER", crate::support::production_config())
            .env("DATABASE_URL", self.database())
            .env("HOST", self.host)
            .env("M8R_SECRET", "not-a-secret-".repeat(8))
            .env("M8R_DATA", &self.data)
            .env("M8R_MANAGED", managed.to_string())
            .env("HOME", &self.home)
            .env("SHELL", "/bin/sh")
            .env("BINDING", "127.0.0.1")
            .env("PORT", self.port.to_string())
            .stdin(Stdio::null());
        command
    }

    /// Run `m8r-cli task` with these words, as someone at the machine does, at production's
    /// log level. Gives whether it ended well, and what it printed and what it said was
    /// wrong.
    async fn task(&self, words: &[&str]) -> (bool, String, String) {
        let ended = self.command(false).arg("task").args(words).output();
        let ended = tokio::time::timeout(LIMIT, ended).await;
        let ended = ended.expect("the task didn't end").unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (
            ended.status.success(),
            text(&ended.stdout),
            text(&ended.stderr),
        )
    }

    /// Start the pages, and wait until they listen.
    async fn start(&self, managed: bool) -> Child {
        let log = fs::File::options()
            .create(true)
            .append(true)
            .open(self.log())
            .unwrap();
        let mut pages = self
            .command(managed)
            .arg("start")
            // All that m8r and the crates under it can say, with each query, so that a test
            // can see that no key is in it. `RUST_LOG` counts for every crate.
            .env("LOG_LEVEL", "trace")
            .env("RUST_LOG", "trace")
            .env("DB_LOGGING", "true")
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let listening = async {
            while TcpStream::connect(("127.0.0.1", self.port)).await.is_err() {
                let ended = pages.try_wait().unwrap();
                assert!(ended.is_none(), "m8r didn't start: {}", self.said());
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        let listening = tokio::time::timeout(LIMIT, listening).await;
        assert!(listening.is_ok(), "m8r doesn't listen: {}", self.said());
        pages
    }

    /// The end of what m8r printed.
    fn said(&self) -> String {
        let log = fs::read_to_string(self.log()).unwrap_or_default();
        let lines: Vec<&str> = log.lines().rev().take(20).collect();
        lines.into_iter().rev().collect::<Vec<_>>().join("\n")
    }

    /// Wait until m8r has printed `what`, and give all that it printed.
    async fn printed(&self, what: &str) -> String {
        let printed = async {
            loop {
                let log = fs::read_to_string(self.log()).unwrap_or_default();
                if log.contains(what) {
                    return log;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        let printed = tokio::time::timeout(LIMIT, printed).await;
        printed.unwrap_or_else(|_| panic!("m8r didn't print {what}: {}", self.said()))
    }

    /// A token for everything, put in the install's database.
    async fn token(&self) -> String {
        let db = Database::connect(self.database()).await.unwrap();
        let made = tokens::Model::create(&db, "test", "all").await;
        made.unwrap().unwrap()
    }

    /// Ask the pages as the holder of `token` (blank: with no token), with a body of `kind`,
    /// or with none. Gives the status and the answer's body.
    async fn ask(
        &self,
        token: &str,
        method: &str,
        path: &str,
        body: Option<(&str, &str)>,
    ) -> (u16, String) {
        let proof = match token {
            "" => String::new(),
            token => format!("Authorization: Bearer {token}\r\n"),
        };
        self.send(method, path, &proof, body).await
    }

    /// Send a request with these header lines, and a body of `kind`, or with none. Gives the
    /// status and the answer's body.
    async fn send(
        &self,
        method: &str,
        path: &str,
        headers: &str,
        body: Option<(&str, &str)>,
    ) -> (u16, String) {
        let (kind, body) = body.unwrap_or((FORM, ""));
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: m8r.example.com\r\n\
             {headers}Content-Type: {kind}\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        // An answer that's cut is as much of an answer as there is.
        let _ = stream.read_to_end(&mut answer).await;
        let answer = String::from_utf8_lossy(&answer);
        let (head, body) = answer.split_once("\r\n\r\n").unwrap_or((&answer, ""));
        let status = head.split(' ').nth(1).and_then(|code| code.parse().ok());
        // A page as one line of words, whatever way its template is laid out.
        let words: Vec<&str> = body.split_whitespace().collect();
        (status.unwrap_or_default(), words.join(" "))
    }

    async fn get(&self, token: &str, path: &str) -> (u16, String) {
        self.ask(token, "GET", path, None).await
    }

    /// The settings, as the API gives them.
    async fn settings(&self, token: &str) -> Value {
        let (status, body) = self.get(token, "/api/settings").await;
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    /// Save the Settings page's form. Gives the status and the page.
    async fn save(&self, token: &str, form: &str) -> (u16, String) {
        self.ask(token, "POST", "/settings", Some((FORM, form)))
            .await
    }

    /// Change the settings by the API. Gives the status and the answer.
    async fn change(&self, token: &str, changes: &Value) -> (u16, Value) {
        let body = changes.to_string();
        let (status, answer) = self
            .ask(token, "PATCH", "/api/settings", Some((JSON, &body)))
            .await;
        (status, serde_json::from_str(&answer).unwrap_or_default())
    }
}

/// Three lines, as `Install::files` gives them. Blank: no file.
fn lines(username: &str, fqdn: &str, memory_limit_gb: &str) -> [Option<String>; 3] {
    [username, fqdn, memory_limit_gb].map(|line| (!line.is_empty()).then(|| format!("{line}\n")))
}

/// Wait for m8r to end by itself, cleanly: what keeps it up then starts it again.
async fn ended_cleanly(install: &Install, pages: &mut Child) {
    let ended = tokio::time::timeout(LIMIT, pages.wait()).await;
    let ended = ended.expect("m8r didn't end").unwrap();
    assert!(ended.success(), "{ended}: {}", install.said());
    assert!(TcpStream::connect(("127.0.0.1", install.port))
        .await
        .is_err());
}

/// What m8r printed, without the codes that color it.
fn plain(log: &str) -> String {
    let mut plain = String::new();
    let mut rest = log;
    while let Some((before, after)) = rest.split_once("\x1b[") {
        plain.push_str(before);
        rest = after.split_once('m').map_or("", |(_, after)| after);
    }
    plain + rest
}

/// The name of the account that the tests run as.
fn account() -> String {
    let id = std::process::Command::new("id").arg("-un").output();
    String::from_utf8_lossy(&id.unwrap().stdout)
        .trim()
        .to_string()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// What's in `dir`, a line for each thing: its path, its mode, when it last changed, and a
/// digest of what a file holds.
fn listing(dir: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    let mut waiting = vec![dir.to_path_buf()];
    while let Some(next) = waiting.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            let about = fs::symlink_metadata(&path).unwrap();
            let held = if about.is_file() {
                fs::read(&path).unwrap()
            } else {
                Vec::new()
            };
            lines.push(format!(
                "{} {:o} {:?} {:x}",
                path.strip_prefix(dir).unwrap().display(),
                about.permissions().mode(),
                about.modified().unwrap(),
                Sha256::digest(&held)
            ));
            if about.is_dir() {
                waiting.push(path);
            }
        }
    }
    lines.sort();
    lines
}

/// The names of what's in `dir`.
fn names(dir: &Path) -> Vec<String> {
    let entries = fs::read_dir(dir).unwrap();
    let mut names: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Whether a line of the private key is in `text`. A test never prints the key.
fn has_private_key(text: &str, private: &str) -> bool {
    text.contains("PRIVATE KEY")
        || private
            .lines()
            .any(|line| line.len() > 16 && text.contains(line))
}

/// The files in `dir` that have the private key in them: each one's path from `dir`.
fn holders(dir: &Path, private: &str) -> Vec<String> {
    let mut holders = Vec::new();
    let mut waiting = vec![dir.to_path_buf()];
    while let Some(next) = waiting.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                waiting.push(path);
                continue;
            }
            // A database isn't text, and the key in it is.
            let held = fs::read(&path).unwrap();
            if has_private_key(&String::from_utf8_lossy(&held), private) {
                let from_dir = path.strip_prefix(dir).unwrap();
                holders.push(from_dir.to_string_lossy().into_owned());
            }
        }
    }
    holders.sort();
    holders
}

#[tokio::test]
async fn where_m8r_manages_its_account_a_start_sees_to_it_and_a_change_restarts_m8r() {
    // People reach this install at a name, with `https`.
    let install = Install::new("account-managed", "https://m8r.example.com");
    let account = account();
    let (ssh, private, public) = install.key_files();
    let modes = || (mode(&ssh), mode(&private), mode(&public));
    let mut pages = install.start(true).await;

    // The start made a key for the account, in a home that had none. It said the account's
    // name where the entrypoint reads it, and the record took the name that people reach
    // m8r at, which was only in the environment. There's no memory limit, and so no file.
    assert_eq!(modes(), (0o700, 0o600, 0o644));
    let made_private = fs::read_to_string(&private).unwrap();
    let made_public = fs::read_to_string(&public).unwrap();
    let key = made_public.trim_end();
    assert!(key.starts_with("ssh-ed25519 AAAA"), "{key}");
    assert!(key.ends_with(" m8r@m8r.example.com"), "{key}");
    assert_eq!(install.files(), lines(&account, "m8r.example.com", ""));

    // The API has the public key, and nothing of the private one. Nothing waits for a
    // restart.
    let token = install.token().await;
    let (status, answer) = install.get(&token, "/api/settings").await;
    assert_eq!(status, 200, "{answer}");
    assert!(!has_private_key(&answer, &made_private));
    let mut settings = json!({
        "username": account,
        "dotfiles_repo": "",
        "repos_dir": "~/git",
        "ssh_public_key": key,
        "fqdn": "m8r.example.com",
        "memory_limit_gb": null,
        "tools_updated_at": null,
        "restart": "",
    });
    assert_eq!(serde_json::from_str::<Value>(&answer).unwrap(), settings);

    // The page says which name the account has, shows the key to copy, and offers the
    // restart. The record's name is the address in use, so the page shows no other.
    let in_use = format!("In use now: <code>{account}</code>.");
    let (status, page) = install.get(&token, "/settings").await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains(&in_use), "{page}");
    assert!(page.contains("A change restarts m8r"), "{page}");
    assert!(
        page.contains(r#"name="fqdn" class="wide mono" value="m8r.example.com""#),
        "{page}"
    );
    assert!(page.contains(&format!(">{key}</textarea>")), "{page}");
    assert!(
        page.contains(r#"<form method="post" action="/settings/restart""#),
        "{page}"
    );
    for absent in [
        "m8r doesn't manage the account",
        r#"id="fqdn-now""#,
        r#"id="restart-waits""#,
    ] {
        assert!(!page.contains(absent), "{absent}: {page}");
    }
    assert!(!has_private_key(&page, &made_private));

    // While a run is in progress, m8r stays up: a tick holds the run lock then. A change of
    // what a start applies is saved, and waits. The page says so and says what's in use, and
    // the files have what the next start reads.
    let tick = fs::File::create(install.data.join("run.lock")).unwrap();
    tick.try_lock().unwrap();
    let form = |username: &str, fqdn: &str, memory_limit_gb: &str| {
        format!(
            "username={username}&dotfiles_repo=&repos_dir=%7E%2Fgit&fqdn={fqdn}\
             &memory_limit_gb={memory_limit_gb}"
        )
    };
    let (status, _) = install
        .save(&token, &form("next-name", "Next.Example.com", "16"))
        .await;
    assert_eq!(status, 303);
    let (_, page) = install.get(&token, "/settings").await;
    for shown in [
        in_use.as_str(),
        "At the next start: <code>next-name</code>. Restart m8r to make the change",
        r#"<p class="muted" id="fqdn-now">In use now: <code>https://m8r.example.com</code>.</p>"#,
        r#"<div class="setup" id="restart-waits">A change of the username, the FQDN or the memory limit GB waits for a restart"#,
        r#"<form method="post" action="/settings/restart""#,
    ] {
        assert!(page.contains(shown), "{shown}: {page}");
    }
    assert_eq!(
        install.files(),
        lines("next-name", "next.example.com", "16")
    );
    settings["username"] = json!("next-name");
    settings["fqdn"] = json!("next.example.com");
    settings["memory_limit_gb"] = json!(16);
    settings["restart"] = json!("waits");
    assert_eq!(install.settings(&token).await, settings);
    // The API's change waits too, and its answer says so.
    let (status, answer) = install
        .change(&token, &json!({ "memory_limit_gb": 32 }))
        .await;
    settings["memory_limit_gb"] = json!(32);
    assert_eq!((status, answer), (200, settings.clone()));
    assert_eq!(
        install.files(),
        lines("next-name", "next.example.com", "32")
    );
    // The account can't take a name that another account has. Nothing of that save is kept.
    let another = if account == "root" { "daemon" } else { "root" };
    let (status, page) = install
        .save(&token, &form(another, "other.example.com", "64"))
        .await;
    assert_eq!(status, 200);
    assert!(
        page.contains("so m8r&#39;s account can&#39;t take that name."),
        "{page}"
    );
    // The Restart button refuses as long as the run is in progress.
    let (status, page) = install.ask(&token, "POST", "/settings/restart", None).await;
    assert_eq!(status, 200);
    assert!(
        page.contains(
            "A run or an update of the tools is in progress, and a restart would end it. \
             Restart m8r when nothing is in progress."
        ),
        "{page}"
    );
    assert_eq!(install.settings(&token).await, settings);
    assert_eq!(
        install.files(),
        lines("next-name", "next.example.com", "32")
    );
    assert!(pages.try_wait().unwrap().is_none());
    drop(tick);

    // No run is in progress now. A save that changes none of the three restarts nothing: the
    // change that waits is the developer's to apply.
    let (status, answer) = install
        .change(
            &token,
            &json!({ "repos_dir": "~/src", "fqdn": "next.example.com" }),
        )
        .await;
    settings["repos_dir"] = json!("~/src");
    assert_eq!((status, answer), (200, settings.clone()));
    let (status, _) = install
        .save(&token, &form("next-name", "next.example.com", "32"))
        .await;
    assert_eq!(status, 303);
    assert!(pages.try_wait().unwrap().is_none());

    // A save that changes one of them restarts m8r at once: the page says so, and the
    // process ends cleanly, for what keeps m8r up to start it again.
    let (status, page) = install
        .save(&token, &form("next-name", "next.example.com", ""))
        .await;
    assert_eq!(status, 200);
    assert!(page.contains("m8r is restarting"), "{page}");
    ended_cleanly(&install, &mut pages).await;
    assert_eq!(install.files(), lines("next-name", "next.example.com", ""));

    // The next start, with a home that was lost: the account gets the same key back. Here
    // nothing gave the account the new name or m8r the new address, as the entrypoint does
    // in the container. The record keeps what was saved, for the start that does, and it
    // takes no name from the environment again.
    fs::remove_dir_all(&install.home).unwrap();
    fs::create_dir_all(&install.home).unwrap();
    let mut pages = install.start(true).await;
    assert!(fs::read_to_string(&private).unwrap() == made_private);
    assert_eq!(fs::read_to_string(&public).unwrap(), made_public);
    assert_eq!(modes(), (0o700, 0o600, 0o644));
    assert_eq!(install.files(), lines("next-name", "next.example.com", ""));
    settings["repos_dir"] = json!("~/git");
    settings["memory_limit_gb"] = json!(null);
    // Nothing waits: a start applies the record, and no save changed it since.
    settings["restart"] = json!("");
    assert_eq!(install.settings(&token).await, settings);
    let (_, page) = install.get(&token, "/settings").await;
    for shown in [
        in_use.as_str(),
        "At the next start: <code>next-name</code>.",
        r#"id="fqdn-now">In use now: <code>https://m8r.example.com</code>.</p>"#,
    ] {
        assert!(page.contains(shown), "{shown}: {page}");
    }
    assert!(!page.contains(r#"id="restart-waits""#), "{page}");

    // The API restarts m8r in the same way. A change that changes nothing of the three
    // doesn't, and one that does says so in its answer, which is the last thing m8r sends.
    let (status, answer) = install
        .change(
            &token,
            &json!({ "username": "next-name", "fqdn": "next.example.com", "memory_limit_gb": null }),
        )
        .await;
    assert_eq!((status, answer), (200, settings.clone()));
    assert!(pages.try_wait().unwrap().is_none());
    let (status, answer) = install
        .change(&token, &json!({ "fqdn": "M8R.Example.com" }))
        .await;
    settings["fqdn"] = json!("m8r.example.com");
    settings["restart"] = json!("now");
    assert_eq!((status, answer), (200, settings.clone()));
    ended_cleanly(&install, &mut pages).await;
    assert_eq!(install.files(), lines("next-name", "m8r.example.com", ""));

    // Nothing that m8r printed has the private key, with all that it says at `trace` and
    // each query that it made.
    let log = fs::read_to_string(install.log()).unwrap();
    assert!(log.contains("TRACE"), "m8r logged nothing at trace");
    assert!(
        log.contains("UPDATE") && log.contains("ssh_private_key"),
        "m8r logged no query that saves the key"
    );
    assert!(
        !has_private_key(&log, &made_private),
        "the log has the private key"
    );
    // The key is in the record and in the account's key file, and in no other file.
    let holders = holders(&install.dir, &made_private);
    let (record, others): (Vec<&str>, Vec<&str>) = holders
        .iter()
        .map(String::as_str)
        .partition(|file| file.starts_with("data/m8r.sqlite"));
    assert!(!record.is_empty(), "the record has no key");
    assert_eq!(others, ["home/.ssh/id_ed25519"]);
}

#[tokio::test]
async fn where_m8r_manages_no_account_it_leaves_the_home_alone() {
    let install = Install::new("account-not-managed", "https://m8r.example.com");
    let (ssh, private, public) = install.key_files();
    // The developer's home has a key of its own and a dotfile, from long ago, so that a file
    // that's written again shows.
    fs::create_dir_all(&ssh).unwrap();
    // Of the environment it gets the `PATH` and nothing else: no home but this one.
    let made = std::process::Command::new("ssh-keygen")
        .env_clear()
        .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "developer@laptop"])
        .arg("-f")
        .arg(&private)
        .output()
        .unwrap();
    assert!(made.status.success(), "ssh-keygen made no key");
    let profile = install.home.join(".profile");
    fs::write(&profile, "export EDITOR=vi\n").unwrap();
    let long_ago = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    for file in [&private, &public, &profile] {
        let held = fs::File::options().write(true).open(file).unwrap();
        held.set_modified(long_ago).unwrap();
    }
    let before = listing(&install.home);
    assert_eq!(before.len(), 4, "{before:?}");
    let own_private = fs::read_to_string(&private).unwrap();

    let mut pages = install.start(false).await;
    let token = install.token().await;

    // m8r took no key, and no name from the environment for the record. The page says that
    // it manages nothing here, and what that means.
    let as_new = json!({
        "username": "",
        "dotfiles_repo": "",
        "repos_dir": "~/git",
        "ssh_public_key": "",
        "fqdn": "",
        "memory_limit_gb": null,
        "tools_updated_at": null,
        "restart": "",
    });
    assert_eq!(install.settings(&token).await, as_new);
    let (status, page) = install.get(&token, "/settings").await;
    assert_eq!(status, 200, "{page}");
    for shown in [
        "m8r doesn't manage the account here",
        "the FQDN and the memory limit GB have no effect.",
        "m8r has no SSH key here.",
        "In use now: <code>https://m8r.example.com</code>, the address that m8r was started with.",
    ] {
        assert!(page.contains(shown), "{shown}: {page}");
    }
    for absent in ["Restart m8r", "restarts m8r", r#"id="restart-waits""#] {
        assert!(!page.contains(absent), "{absent}: {page}");
    }

    // What the developer says is kept, and that's all: a name is only a name here, and
    // nothing reads the FQDN or the memory limit. No change restarts m8r, and none waits.
    let said = "username=dev&dotfiles_repo=git%40git.example.com%3Adev%2Fdotfiles.git\
                &repos_dir=%7E%2Fsrc&fqdn=other.example.com&memory_limit_gb=16";
    let (status, _) = install.save(&token, said).await;
    assert_eq!(status, 303);
    let kept = json!({
        "username": "root",
        "dotfiles_repo": "git@git.example.com:dev/dotfiles.git",
        "repos_dir": "~/src",
        "ssh_public_key": "",
        "fqdn": "other.example.com",
        "memory_limit_gb": 8,
        "tools_updated_at": null,
        "restart": "",
    });
    let (status, answer) = install
        .change(&token, &json!({ "username": "root", "memory_limit_gb": 8 }))
        .await;
    assert_eq!((status, answer), (200, kept.clone()));
    assert_eq!(install.settings(&token).await, kept);
    let (_, page) = install.get(&token, "/settings").await;
    assert!(!page.contains(r#"id="restart-waits""#), "{page}");
    assert_eq!(install.files(), [None, None, None]);
    // Nothing would start m8r again, so it stays up.
    let (status, page) = install.ask(&token, "POST", "/settings/restart", None).await;
    assert_eq!(status, 200);
    assert!(
        page.contains("m8r restarts itself only where it manages its account"),
        "{page}"
    );
    assert_eq!(install.settings(&token).await, kept);
    assert!(pages.try_wait().unwrap().is_none());
    pages.kill().await.unwrap();

    // The home is as it was: nothing more in it, and nothing changed.
    assert_eq!(listing(&install.home), before);
    // The developer's key is where it was, and m8r has no copy of it.
    assert_eq!(
        holders(&install.dir, &own_private),
        ["home/.ssh/id_ed25519"]
    );
    // m8r wrote its database in its data directory, and nothing else anywhere here: no file
    // for what starts m8r, and no lock for a restart.
    let written = names(&install.data);
    assert!(
        written.iter().all(|name| name.starts_with("m8r.sqlite")),
        "{written:?}"
    );
    assert_eq!(names(&install.dir), ["data", "home", "log"]);
}

#[tokio::test]
async fn a_share_links_token_is_in_no_line_of_the_log() {
    let install = Install::new("log-share-link", "https://m8r.example.com");
    let mut pages = install.start(false).await;
    let db = Database::connect(install.database()).await.unwrap();
    queue(&db, "review", "/home/m8r/git/rxg", "claude -p").await;
    let token = install.token().await;
    let (status, page) = install.get(&token, "/runs/1").await;
    assert_eq!(status, 200, "{page}");
    let shown = page.split_once(r#"value="https://m8r.example.com"#);
    let link = shown.unwrap().1.split_once('"').unwrap().0;
    let share = link.strip_prefix("/runs/1?token=").unwrap();
    assert_eq!(share.len(), 27, "the link's token has another length");

    // A guest reads the run's page, with and without more in the address, and asks for an
    // attachment that the run doesn't have, which m8r logs as an error.
    let (status, page) = install.get("", link).await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("<h1>Run 1: review in"), "{page}");
    let kept = format!("/runs/1?remove=refused&token={share}");
    assert_eq!(install.get("", &kept).await.0, 200);
    let none = format!("/runs/1/artifacts/999?token={share}&after=it");
    assert_eq!(install.get("", &none).await.0, 404);
    let log = plain(&install.printed("/runs/1/artifacts/999").await);
    pages.kill().await.unwrap();

    // The log has each request at `trace`, by its address without the token. The rest of
    // the address is as it was.
    assert!(log.contains("TRACE"), "m8r logged nothing at trace");
    for address in [
        "/runs/1",
        "/runs/1?remove=refused",
        "/runs/1/artifacts/999?after=it",
    ] {
        let line = format!("http.uri={address} ");
        assert!(log.contains(&line), "no line for {address}");
    }
    assert!(log.contains("ERROR"), "m8r logged no error");
    assert!(!log.contains(share), "the log has the share link's token");
}

#[tokio::test]
async fn a_sign_in_has_a_line_in_the_log_with_its_address_and_no_code() {
    let install = Install::new("log-sign-in", "https://m8r.example.com");
    let mut pages = install.start(false).await;
    // The command prints the code first, and no line of a log with it.
    let (made, printed, _) = install.task(&["code"]).await;
    assert!(made, "the command made no code");
    let code = printed.lines().next().unwrap_or_default();
    let letters = code.replace('-', "");
    assert_eq!((code.len(), letters.len()), (9, 8), "that's no code");
    let wrong = if code == "bcdf-ghjk" {
        "bcdf-ghjl"
    } else {
        "bcdf-ghjk"
    };

    // A wrong code and then the right one come as the sign-in page's form sends them,
    // through a proxy that says where from.
    let from = "Sec-Fetch-Site: same-origin\r\nX-Forwarded-For: 203.0.113.7\r\n";
    let typed = |code: &str| format!("code={code}");
    let use_code = "/sign_in_codes/use";
    let (status, _) = install
        .send("POST", use_code, from, Some((FORM, &typed(wrong))))
        .await;
    assert_eq!(status, 401);
    let (status, _) = install
        .send("POST", use_code, from, Some((FORM, &typed(code))))
        .await;
    assert_eq!(status, 303);
    let log = plain(&install.printed("A sign-in code signed in").await);
    pages.kill().await.unwrap();

    // Each has its line, with the address. The sign-in's line says which session started,
    // and who made the code. The request's own words come after those.
    let line = |what: &str| log.lines().find(|line| line.contains(what));
    let refused = line(": A sign-in code was refused from=203.0.113.7 http.method=");
    assert!(refused.is_some_and(|line| line.contains(" WARN ")));
    let signed_in = line(
        ": A sign-in code signed in from=203.0.113.7 session_id=1 made_by=\"the command\" \
         http.method=",
    );
    assert!(signed_in.is_some_and(|line| line.contains(" INFO ")));
    // No line has a code, with its hyphen or without: at `trace`, with each query.
    assert!(log.contains("TRACE"), "m8r logged nothing at trace");
    for code in [code, &letters, wrong, &wrong.replace('-', "")] {
        assert!(!log.contains(code), "the log has a sign-in code");
    }
}

#[tokio::test]
async fn a_task_that_fails_says_why_in_plain_words() {
    let install = Install::new("task-fails", "https://m8r.example.com");
    let (made, printed, said) = install.task(&["token"]).await;
    assert!(!made);
    assert_eq!(printed, "");
    assert_eq!(
        said,
        "m8r: say what will use the token, such as name:duet\n"
    );
}
