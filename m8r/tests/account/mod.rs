//! m8r as a process, started as an install starts it, with a home and a data directory of
//! its own. Where it manages its account, a start sees to the account's name and SSH key, and
//! the Settings page restarts m8r. Where it manages none, it leaves the home alone.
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
}

impl Install {
    fn new(name: &str) -> Self {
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
        }
    }

    fn database(&self) -> String {
        format!("sqlite://{}/m8r.sqlite?mode=rwc", self.data.display())
    }

    fn log(&self) -> PathBuf {
        self.dir.join("log")
    }

    /// The file that says which name the account must have.
    fn username(&self) -> PathBuf {
        self.data.join("username")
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

    /// Start the pages with production's config, and wait until they listen. They get
    /// nothing of this process's environment but the `PATH`.
    async fn start(&self, managed: bool) -> Child {
        let root = std::env::current_dir().unwrap();
        let log = fs::File::options()
            .create(true)
            .append(true)
            .open(self.log())
            .unwrap();
        let mut pages = Command::new(env!("CARGO_BIN_EXE_m8r-cli"))
            .arg("start")
            // The views and the stylesheet are from here.
            .current_dir(&root)
            .env_clear()
            .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
            .env("LOCO_ENV", "production")
            .env("LOCO_CONFIG_FOLDER", root.join("config"))
            .env("DATABASE_URL", self.database())
            .env("HOST", "http://m8r.example.com")
            .env("M8R_SECRET", "not-a-secret-".repeat(8))
            .env("M8R_DATA", &self.data)
            .env("M8R_MANAGED", managed.to_string())
            .env("HOME", &self.home)
            .env("SHELL", "/bin/sh")
            .env("BINDING", "127.0.0.1")
            .env("PORT", self.port.to_string())
            // All that m8r and the crates under it can say, with each query, so that a test
            // can see that no key is in it. `RUST_LOG` counts for every crate.
            .env("LOG_LEVEL", "trace")
            .env("RUST_LOG", "trace")
            .env("DB_LOGGING", "true")
            .stdin(Stdio::null())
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

    /// A token for everything, put in the install's database.
    async fn token(&self) -> String {
        let db = Database::connect(self.database()).await.unwrap();
        let made = tokens::Model::create(&db, "test", "all").await;
        made.unwrap().unwrap()
    }

    /// Ask the pages as the holder of `token`, with a body of `kind`, or with none. Gives the
    /// status and the answer's body.
    async fn ask(
        &self,
        token: &str,
        method: &str,
        path: &str,
        body: Option<(&str, &str)>,
    ) -> (u16, String) {
        let (kind, body) = body.unwrap_or((FORM, ""));
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: m8r.example.com\r\n\
             Authorization: Bearer {token}\r\nContent-Type: {kind}\r\n\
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
async fn where_m8r_manages_its_account_a_start_sees_to_it_and_the_page_restarts_m8r() {
    let install = Install::new("account-managed");
    let account = account();
    let (ssh, private, public) = install.key_files();
    let modes = || (mode(&ssh), mode(&private), mode(&public));
    let username = || fs::read_to_string(install.username()).unwrap();
    let mut pages = install.start(true).await;

    // The start made a key for the account, in a home that had none, and said the account's
    // name where the entrypoint reads it.
    assert_eq!(modes(), (0o700, 0o600, 0o644));
    let made_private = fs::read_to_string(&private).unwrap();
    let made_public = fs::read_to_string(&public).unwrap();
    let key = made_public.trim_end();
    assert!(key.starts_with("ssh-ed25519 AAAA"), "{key}");
    assert!(key.ends_with(" m8r@m8r.example.com"), "{key}");
    assert_eq!(username(), format!("{account}\n"));

    // The API has the public key, and nothing of the private one.
    let token = install.token().await;
    let (status, answer) = install.get(&token, "/api/settings").await;
    assert_eq!(status, 200, "{answer}");
    assert!(!has_private_key(&answer, &made_private));
    assert_eq!(
        serde_json::from_str::<Value>(&answer).unwrap(),
        json!({
            "username": account,
            "dotfiles_repo": "",
            "repos_dir": "~/git",
            "ssh_public_key": key,
        })
    );

    // The page says which name the account has, shows the key to copy, and offers the
    // restart.
    let in_use = format!("In use now: <code>{account}</code>.");
    let (status, page) = install.get(&token, "/settings").await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains(&in_use), "{page}");
    assert!(
        page.contains("A change takes effect at the next start of m8r"),
        "{page}"
    );
    assert!(page.contains(&format!(">{key}</textarea>")), "{page}");
    assert!(
        page.contains(r#"<form method="post" action="/settings/restart""#),
        "{page}"
    );
    assert!(!page.contains("m8r doesn't manage the account"), "{page}");
    assert!(!has_private_key(&page, &made_private));

    // A new name is for the next start. The page says both names, and the file has the new
    // one.
    let renamed = "username=next-name&dotfiles_repo=&repos_dir=%7E%2Fgit";
    let (status, _) = install
        .ask(&token, "POST", "/settings", Some((FORM, renamed)))
        .await;
    assert_eq!(status, 303);
    let (_, page) = install.get(&token, "/settings").await;
    assert!(page.contains(&in_use), "{page}");
    assert!(
        page.contains("At the next start: <code>next-name</code>. Restart m8r to make the change"),
        "{page}"
    );
    assert_eq!(username(), "next-name\n");
    // The account can't take a name that another account has.
    let another = if account == "root" { "daemon" } else { "root" };
    let taken = format!("username={another}&dotfiles_repo=&repos_dir=%7E%2Fgit");
    let (status, page) = install
        .ask(&token, "POST", "/settings", Some((FORM, &taken)))
        .await;
    assert_eq!(status, 200);
    assert!(
        page.contains("so m8r&#39;s account can&#39;t take that name."),
        "{page}"
    );
    assert_eq!(username(), "next-name\n");
    assert_eq!(install.settings(&token).await["username"], "next-name");

    // While a run is in progress, m8r stays up. A tick holds the run lock then.
    let tick = fs::File::create(install.data.join("run.lock")).unwrap();
    tick.try_lock().unwrap();
    let (status, page) = install.ask(&token, "POST", "/settings/restart", None).await;
    assert_eq!(status, 200);
    assert!(
        page.contains(
            "A run is in progress, and a restart would end it. Restart m8r when no run is in \
             progress."
        ),
        "{page}"
    );
    assert!(pages.try_wait().unwrap().is_none());
    assert_eq!(install.settings(&token).await["username"], "next-name");
    drop(tick);

    // The restart: the page says so, and the process ends cleanly, for what keeps m8r up to
    // start it again.
    let (status, page) = install.ask(&token, "POST", "/settings/restart", None).await;
    assert_eq!(status, 200);
    assert!(page.contains("m8r is restarting"), "{page}");
    let ended = tokio::time::timeout(LIMIT, pages.wait()).await;
    let ended = ended.expect("m8r didn't end").unwrap();
    assert!(ended.success(), "{ended}: {}", install.said());
    assert!(TcpStream::connect(("127.0.0.1", install.port))
        .await
        .is_err());

    // The next start, with a home that was lost: the account gets the same key back. Here
    // nothing gave the account the new name, as the entrypoint does in the container. The
    // name stays as it was saved, for the start that does.
    fs::remove_dir_all(&install.home).unwrap();
    fs::create_dir_all(&install.home).unwrap();
    let mut pages = install.start(true).await;
    assert!(fs::read_to_string(&private).unwrap() == made_private);
    assert_eq!(fs::read_to_string(&public).unwrap(), made_public);
    assert_eq!(modes(), (0o700, 0o600, 0o644));
    assert_eq!(username(), "next-name\n");
    let settings = install.settings(&token).await;
    assert_eq!(settings["username"], "next-name");
    assert_eq!(settings["ssh_public_key"], key);
    let (_, page) = install.get(&token, "/settings").await;
    assert!(
        page.contains(&in_use) && page.contains("At the next start: <code>next-name</code>."),
        "{page}"
    );
    pages.kill().await.unwrap();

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
    let install = Install::new("account-not-managed");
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

    // m8r took no key, and the page says that it manages nothing here.
    let as_new = json!({
        "username": "",
        "dotfiles_repo": "",
        "repos_dir": "~/git",
        "ssh_public_key": "",
    });
    assert_eq!(install.settings(&token).await, as_new);
    let (status, page) = install.get(&token, "/settings").await;
    assert_eq!(status, 200, "{page}");
    assert!(
        page.contains("m8r doesn't manage the account here"),
        "{page}"
    );
    assert!(page.contains("m8r has no SSH key here."), "{page}");
    assert!(!page.contains("Restart m8r"), "{page}");

    // What the developer says is kept, and that's all: a name is only a name here.
    let said = "username=dev&dotfiles_repo=git%40git.example.com%3Adev%2Fdotfiles.git\
                &repos_dir=%7E%2Fsrc";
    let (status, _) = install
        .ask(&token, "POST", "/settings", Some((FORM, said)))
        .await;
    assert_eq!(status, 303);
    let named = r#"{"username": "root"}"#;
    let (status, answer) = install
        .ask(&token, "PATCH", "/api/settings", Some((JSON, named)))
        .await;
    assert_eq!(status, 200, "{answer}");
    let kept = json!({
        "username": "root",
        "dotfiles_repo": "git@git.example.com:dev/dotfiles.git",
        "repos_dir": "~/src",
        "ssh_public_key": "",
    });
    assert_eq!(install.settings(&token).await, kept);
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
    // m8r wrote its database in its data directory, and nothing else anywhere here: no
    // `username` file, and no lock for a restart.
    let written = names(&install.data);
    assert!(
        written.iter().all(|name| name.starts_with("m8r.sqlite")),
        "{written:?}"
    );
    assert_eq!(names(&install.dir), ["data", "home", "log"]);
}
