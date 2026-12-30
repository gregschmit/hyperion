//! m8r as a process that manages its account, with a home and a data directory of its own:
//! the Repos page and the API add a repo by its project's URL alone, the page says how its
//! clone is, and a tick makes the clone.
//!
//! Only the pages start here, and one tick at a time: never the scheduler.

use std::{
    process::Stdio,
    time::{Duration, Instant},
};

use m8r::models::{repos, tokens};
use sea_orm::Database;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::{Child, Command},
};

use super::forge;
use crate::{
    dotfiles::{read, settle},
    support::Sandbox,
};

/// How long m8r gets to start, on a machine that's busy with other work.
const LIMIT: Duration = Duration::from_secs(120);

const FORM: &str = "application/x-www-form-urlencoded";
const JSON: &str = "application/json";

/// An install in a sandbox, whose account is m8r's own.
struct Install {
    sandbox: Sandbox,
    port: u16,
}

impl Install {
    fn new(name: &str) -> Self {
        let sandbox = Sandbox::new(name);
        std::fs::create_dir_all(sandbox.path("data")).unwrap();
        Self {
            port: sandbox.closed_port(),
            sandbox,
        }
    }

    fn database(&self) -> String {
        let data = self.sandbox.path("data");
        format!("sqlite://{}/m8r.sqlite?mode=rwc", data.display())
    }

    /// m8r's own program with `args`, with production's config and the sandbox for its
    /// account. It gets nothing of this process's environment but the `PATH`.
    fn m8r(&self, args: &[&str]) -> Command {
        let root = std::env::current_dir().unwrap();
        let mut m8r = Command::new(env!("CARGO_BIN_EXE_m8r-cli"));
        m8r.args(args)
            .current_dir(&root)
            .env_clear()
            .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
            .env("LOCO_ENV", "production")
            .env("LOCO_CONFIG_FOLDER", crate::support::production_config())
            .env("DATABASE_URL", self.database())
            .env("HOST", "https://m8r.example.com")
            // No secret: what a test says, in the form that m8r reads one in.
            .env("M8R_SECRET", "dGhpcyBpcyBubyBzZWNyZXQsIG9ubHkgd2hhdCBhIHRlc3Qgc2F5cy4gdGhpcyBpcyBubyBzZWNyZXQsIG9ubHkgd2hhdCBhIHRlc3Qgc2F5cy4g")
            .env("M8R_DATA", self.sandbox.path("data"))
            .env("M8R_MANAGED", "true")
            .env("HOME", self.sandbox.path("home"))
            .env("SHELL", self.sandbox.shell())
            .env("BINDING", "127.0.0.1")
            .env("PORT", self.port.to_string())
            .stdin(Stdio::null())
            .kill_on_drop(true);
        m8r
    }

    /// Start the pages, and wait until they listen.
    async fn start(&self) -> Child {
        let log = std::fs::File::create(self.sandbox.path("log")).unwrap();
        let mut pages = self
            .m8r(&["start"])
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let started = Instant::now();
        while TcpStream::connect(("127.0.0.1", self.port)).await.is_err() {
            let ended = pages.try_wait().unwrap();
            let said = read(&self.sandbox, "log");
            assert!(ended.is_none(), "m8r didn't start: {said}");
            assert!(started.elapsed() < LIMIT, "m8r doesn't listen: {said}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        pages
    }

    /// Ask m8r as the holder of `token`, with a body of the kind `kind`, or with none. Gives
    /// the status, where a redirect goes, and the answer as one line of words.
    async fn ask(
        &self,
        token: &str,
        method: &str,
        path: &str,
        kind: &str,
        body: &str,
    ) -> (u16, String, String) {
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: m8r.example.com\r\n\
             Authorization: Bearer {token}\r\nContent-Type: {kind}\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer).await;
        let answer = String::from_utf8_lossy(&answer);
        let (head, body) = answer.split_once("\r\n\r\n").unwrap_or((&answer, ""));
        let status = head.split(' ').nth(1).and_then(|code| code.parse().ok());
        let location = head
            .lines()
            .filter_map(|line| line.split_once(": "))
            .find(|(name, _)| name.eq_ignore_ascii_case("location"))
            .map_or("", |(_, value)| value);
        let words: Vec<&str> = body.split_whitespace().collect();
        (
            status.unwrap_or_default(),
            location.to_string(),
            words.join(" "),
        )
    }

    async fn page(&self, token: &str, path: &str) -> String {
        let (status, _, page) = self.ask(token, "GET", path, FORM, "").await;
        assert_eq!(status, 200, "{path}: {page}");
        page
    }
}

#[tokio::test]
async fn a_repo_is_added_by_its_projects_url_and_a_tick_clones_it() {
    let install = Install::new("clones-pages");
    let sandbox = &install.sandbox;
    let _origin = forge(sandbox);
    let mut pages = install.start().await;
    let db = Database::connect(install.database()).await.unwrap();
    let token = tokens::Model::create(&db, "test", tokens::ALL).await;
    let token = token.unwrap().unwrap();
    let repos_dir = sandbox.path("git");
    settle(&db, "", &repos_dir).await;
    let not_yet = "<small>Not cloned yet: m8r clones it at the next tick.</small>";
    let clone_of = |repo: &repos::Model| {
        let own = format!("/terminals/clone?repo_id={}", repo.id);
        format!(r#"<button formaction="{own}">Clone</button>"#)
    };

    // The page says what m8r does here, and its form needs no path.
    let page = install.page(&token, "/repos").await;
    assert!(
        page.contains("Add a repo by its project's URL: m8r clones it at the next tick"),
        "{page}"
    );
    assert!(
        page.contains(r#"placeholder="group/project, or blank" aria-label="Path">"#),
        "{page}"
    );

    // A token for the repos alone opens no terminal, and adds no repo for m8r to clone: it
    // brings no project's files to the account.
    let scoped = tokens::Model::create(&db, "scoped", "repos").await;
    let scoped = scoped.unwrap().unwrap();
    let json = r#"{"url":"https://git.example.com/group/project"}"#;
    let (status, _, said) = install.ask(&scoped, "POST", "/api/repos", JSON, json).await;
    assert_eq!(status, 400, "{said}");
    assert!(
        said.contains("A repo is a clone that's there, and "),
        "{said}"
    );
    let page = install.page(&scoped, "/repos").await;
    assert!(
        page.contains("Clone it first, as the account that m8r runs as."),
        "{page}"
    );

    // For who opens a terminal, the form takes a project's URL alone, and so does the API.
    // The second project is on a host that takes no key of the account.
    let form = "path=&url=https://git.example.com/group/project";
    let (status, to, page) = install.ask(&token, "POST", "/repos", FORM, form).await;
    assert_eq!((status, to.as_str()), (303, "/repos"), "{page}");
    let json = r#"{"url":"https://other.example.com/group/none"}"#;
    let (status, _, said) = install.ask(&token, "POST", "/api/repos", JSON, json).await;
    assert_eq!(status, 200, "{said}");
    assert!(said.contains(r#""path":"group/none""#), "{said}");
    let project = repos::Model::at(&db, "group/project").await.unwrap();
    let none = repos::Model::at(&db, "group/none").await.unwrap();
    let (project, none) = (project.unwrap(), none.unwrap());

    // Neither has a clone yet. Each row says so, and has a Clone of its own, for a clone
    // by hand.
    let page = install.page(&token, "/repos").await;
    assert_eq!(page.matches(not_yet).count(), 2, "{page}");
    assert!(
        page.contains(&clone_of(&project)) && page.contains(&clone_of(&none)),
        "{page}"
    );
    // No clone yet is no error.
    assert!(!page.contains(">repo "), "{page}");

    // A tick clones what it can. The other repo's row has the error.
    let tick = install.m8r(&["task", "tick"]).output().await.unwrap();
    assert!(tick.status.success(), "{tick:?}");
    assert!(repos_dir.join("group/project/README").exists());
    assert!(!repos_dir.join("group/none").exists());
    let page = install.page(&token, "/repos").await;
    assert!(!page.contains(not_yet), "{page}");
    assert!(
        page.contains(
            "<small>m8r couldn&#39;t clone it from git@other.example.com:group/none.git: git \
             exited with status 128: "
        ),
        "{page}"
    );
    assert!(
        !page.contains(&clone_of(&project)) && page.contains(&clone_of(&none)),
        "{page}"
    );
    // The alert names the repo, and its link goes to the Repos page.
    assert_eq!(page.matches(">repo ").count(), 1, "{page}");
    let alert = r#"<strong><a href="/repos">repo group/none</a>:</strong>"#;
    assert!(page.contains(alert), "{page}");

    pages.kill().await.unwrap();
}
