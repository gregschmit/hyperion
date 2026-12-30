//! m8r as a process that manages its account, with a home and a data directory of its own:
//! "Update now" and a tool's button open terminals that run the real commands, a repo's
//! "Clone" clones it, `m8r task update` waits for the runs, and a stop of m8r ends an update.
//!
//! Only the pages start here, and one tick at a time: never the scheduler.

use std::{
    fs,
    process::Stdio,
    time::{Duration, Instant},
};

use chrono::Utc;
use m8r::models::{repos, runs, settings as record, tokens, tools as rows};
use sea_orm::{ActiveModelTrait, Database, DatabaseConnection, IntoActiveModel, Set};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::{Child, Command},
};

use super::{read, settle, tool, Origin};
use crate::support::{queue, queue_one, unchecked, Sandbox};

/// How long m8r gets for a step, on a machine that's busy with other work.
const LIMIT: Duration = Duration::from_secs(120);

/// An install in a sandbox, whose account is m8r's own.
struct Install {
    sandbox: Sandbox,
    port: u16,
}

impl Install {
    fn new(name: &str) -> Self {
        let sandbox = Sandbox::new(name);
        fs::create_dir_all(sandbox.path("data")).unwrap();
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
        let log = fs::File::create(self.sandbox.path("log")).unwrap();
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

    /// Ask the pages as the holder of `token`, with a form or with none. Gives the status,
    /// where a redirect goes, and the page as one line of words.
    async fn ask(
        &self,
        token: &str,
        method: &str,
        path: &str,
        form: &str,
    ) -> (u16, String, String) {
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: m8r.example.com\r\n\
             Authorization: Bearer {token}\r\n\
             Content-Type: application/x-www-form-urlencoded\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{form}",
            form.len()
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
        let (status, _, page) = self.ask(token, "GET", path, "").await;
        assert_eq!(status, 200, "{path}: {page}");
        page
    }
}

/// Wait until `done` gives something.
async fn until<T, F, Fut>(what: &str, mut done: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let started = Instant::now();
    loop {
        if let Some(value) = done().await {
            return value;
        }
        assert!(started.elapsed() < LIMIT, "m8r never got to: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn tool_row(db: &DatabaseConnection, name: &str) -> Option<rows::Model> {
    rows::Model::named(db, name).await.unwrap()
}

/// The log has the line of the terminal at `path`, which the holder of the token `test`
/// opened from this machine. The log colors its words, so this looks for each part by
/// itself.
async fn opened(install: &Install, path: &str) {
    let id = format!("{:?}", path.strip_prefix("/terminals/").unwrap());
    let parts = [
        "A terminal was opened",
        "127.0.0.1",
        r#""token \"test\"""#,
        id.as_str(),
    ];
    until("the terminal's line in the log", || async {
        let log = read(&install.sandbox, "log");
        let mut lines = log.lines();
        lines
            .any(|line| parts.iter().all(|part| line.contains(part)))
            .then_some(())
    })
    .await;
}

/// The terminal at `path` has ended, as the list of terminals says, with what `end` says.
async fn ended(install: &Install, token: &str, path: &str, command: &str, end: &str) {
    let id = path.strip_prefix("/terminals/").unwrap();
    until("the terminal's end", || async {
        let list = install.page(token, "/terminals").await;
        let (_, row) =
            list.split_once(&format!(r#"<td><a href="/terminals/{id}">{id}</a></td>"#))?;
        let row = row.split_once("</tr>")?.0;
        assert!(row.contains(command), "{row}");
        row.contains(r#"<span class="status ended">ended</span>"#)
            .then(|| {
                assert!(row.contains(end), "{row}");
            })
    })
    .await;
}

/// The list of terminals names the terminal at `path` by `name`, and shows its command
/// beside that.
async fn named(install: &Install, token: &str, path: &str, name: &str, command: &str) {
    let list = install.page(token, "/terminals").await;
    let cell = format!(r#"<a href="{path}">{name}</a><br><small class="mono">{command}"#);
    assert!(list.contains(&cell), "no {cell} in {list}");
}

/// What `m8r task runs` prints, and the lines of it that the host's `m8r restart` waits
/// for: each one that starts with an id.
async fn runs_listed(install: &Install) -> (String, Vec<String>) {
    let runs = install.m8r(&["task", "runs"]).output().await.unwrap();
    assert!(runs.status.success(), "{runs:?}");
    let said = String::from_utf8_lossy(&runs.stdout).into_owned();
    let with_id = |line: &&str| {
        let id = line.split('\t').next().unwrap_or_default();
        line.contains('\t') && !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
    };
    let lines = said.lines().filter(with_id).map(str::to_string).collect();
    (said, lines)
}

#[tokio::test]
async fn update_now_and_a_tools_button_run_in_terminals_and_a_repo_is_cloned_by_its_button() {
    let install = Install::new("dotfiles-pages");
    let sandbox = &install.sandbox;
    let origin = Origin::new(sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    // `slow` is installed already. Its `update` and its `login` go on only when someone lets
    // them.
    let at = marks.display();
    let slow = format!(
        "[[tools]]\nname = \"slow\"\nversion = \"echo slow 1\"\n\
         update = \"echo started >> {at}/slow.log; until test -e {at}/go; do sleep 0.1; done\"\n\
         login = \"touch {at}/slow.signing; until test -e {at}/go; do sleep 0.1; done\"\n"
    );
    // `tok` is installed, and signs in with a token: its command keeps what it got.
    let tok = format!(
        "[[tools]]\nname = \"tok\"\nversion = \"echo tok 1\"\n\
         token = \"echo $M8R_HOST > {at}/tok.host; cat > {at}/tok.token\"\n\
         status = \"test -e {at}/tok.token\"\n"
    );
    let file = format!(
        "install = \"pwd > {at}/installed-in\"\n\n{}{slow}{tok}",
        tool(&marks, "alpha")
    );
    fs::write(marks.join("go"), "").unwrap();
    origin.commit(&[("m8r.toml", &file)]);
    let mut pages = install.start().await;
    let db = Database::connect(install.database()).await.unwrap();
    let token = tokens::Model::create(&db, "test", tokens::ALL).await;
    let token = token.unwrap().unwrap();
    let repos_dir = sandbox.path("git");
    let source = origin.bare.to_string_lossy().into_owned();

    // A new m8r says how to set its account up, and the pages do that here.
    let page = install.page(&token, "/runs").await;
    assert!(page.contains("has nothing to do yet"), "{page}");
    assert!(
        page.contains(r#"On <a href="/tools">Tools</a>, m8r installs the tools by itself"#),
        "{page}"
    );
    assert!(!page.contains("It installs none of them"), "{page}");

    // No dotfiles repo yet: the page says so, and offers nothing.
    let page = install.page(&token, "/tools").await;
    assert!(
        page.contains("The settings name no dotfiles repo"),
        "{page}"
    );
    assert!(!page.contains("Update now"), "{page}");

    // With one, the page shows that it isn't cloned yet. That's nothing wrong: the next
    // update clones it.
    settle(&db, &source, &repos_dir).await;
    let page = install.page(&token, "/tools").await;
    assert!(page.contains(&source), "{page}");
    let not_cloned = r#"<small id="not-cloned">not cloned yet: the next update clones it</small>"#;
    assert!(page.contains(not_cloned), "{page}");
    assert!(!page.contains("dotfiles</a>:"), "{page}");
    assert!(
        page.contains(r#"<button class="primary" formaction="/tools/update">Update now</button>"#)
    );
    assert!(
        page.contains("None yet: the dotfiles repo isn't cloned."),
        "{page}"
    );

    // "Update now" opens a terminal that runs m8r's own update.
    let (status, terminal, _) = install.ask(&token, "POST", "/tools/update", "").await;
    assert_eq!(status, 303);
    assert!(terminal.starts_with("/terminals/"), "{terminal}");
    // Each terminal that the pages open has its line in the log, whatever it runs.
    opened(&install, &terminal).await;
    // Its name is the button's, and its command is what a person types for the same.
    named(&install, &token, &terminal, "Update now", "m8r task update").await;
    ended(
        &install,
        &token,
        &terminal,
        "m8r task update",
        "exit status 0",
    )
    .await;
    let checkout = repos_dir.join("dotfiles");
    assert!(checkout.join(".git").is_dir());
    assert_eq!(
        read(sandbox, "marks/installed-in").trim(),
        checkout.to_string_lossy()
    );
    assert_eq!(read(sandbox, "marks/alpha.log"), "install\n");
    assert!(record::Model::get(&db)
        .await
        .unwrap()
        .tools_updated_at
        .is_some());
    // What a person saw in the terminal isn't kept, and the steps are.
    let output = read(sandbox, "data/update.out");
    assert!(
        output.starts_with("Update of the tools in a terminal, 20"),
        "{output}"
    );
    assert!(output.contains("$ git clone -- "), "{output}");
    assert!(output.contains("alpha: install"), "{output}");
    assert!(output.ends_with("The update ended.\n"), "{output}");

    // The page shows the checkout, the tool as it is, and a button for each of its
    // commands.
    let page = install.page(&token, "/tools").await;
    assert!(page.contains(r#"<small id="commit">at "#), "{page}");
    assert!(page.contains("Change the dotfiles"), "{page}");
    assert!(
        page.contains(r#"<td data-label="Version">alpha 1.2.3</td>"#),
        "{page}"
    );
    assert!(
        page.contains(r#"<span class="status failed">signed out</span>"#),
        "{page}"
    );
    assert!(
        page.contains(
            r#"<strong><a href="/tools/alpha">tool alpha</a>:</strong> It&#39;s signed out"#
        ),
        "{page}"
    );
    for command in ["install", "update"] {
        let form = format!(r#"<form method="post" action="/tools/alpha/{command}">"#);
        assert!(page.contains(&form), "{page}");
    }
    // "Sign in" goes to the tool's own page, and so does the tool's error. That page has
    // what signs the tool in.
    let to_sign_in = r#"<form method="get" action="/tools/alpha"><button class="primary">Sign in</button></form>"#;
    assert!(page.contains(to_sign_in), "{page}");
    let own = install.page(&token, "/tools/alpha").await;
    for shown in [
        r#"<div class="problem" id="tool-error">"#,
        r#"<span class="status failed">signed out</span>"#,
        r#"<h2 id="sign-in">Sign in</h2>"#,
        r#"<form class="row" method="post" action="/tools/alpha/login"> <button class="primary">Sign in</button>"#,
        r#"<form class="row" method="post" action="/tools/alpha/update">"#,
    ] {
        assert!(
            own.contains(shown) || shown.contains("tool-error"),
            "{shown}: {own}"
        );
    }
    // The tool takes no token, so its page has no form for one.
    assert!(!own.contains("/tools/alpha/token"), "{own}");

    // A tool that takes a token has a form for it: the host's name, and the token. m8r
    // hands both to the tool's `token` command, asks the tool again, and keeps no token:
    // not on the page, and not in the log.
    let own = install.page(&token, "/tools/tok").await;
    for shown in [
        r#"<span class="status failed">signed out</span>"#,
        r#"<form method="post" action="/tools/tok/token" autocomplete="off">"#,
        r#"<input type="password" id="token" name="token""#,
        r#"<button class="primary">Sign in with the token</button>"#,
    ] {
        assert!(own.contains(shown), "{shown}: {own}");
    }
    let secret = "glpat-for-this-test-only";
    let form = format!("host=gitlab.example.com&token={secret}");
    let (status, _, answer) = install.ask(&token, "POST", "/tools/tok/token", &form).await;
    assert_eq!(status, 200, "{answer}");
    let took = r#"<div class="accepted"><p>tok took the token for gitlab.example.com.</p></div>"#;
    assert!(answer.contains(took), "{answer}");
    assert!(
        answer.contains(r#"<span class="status done">signed in</span>"#),
        "{answer}"
    );
    assert!(!answer.contains(secret), "{answer}");
    assert_eq!(read(sandbox, "marks/tok.token"), secret);
    assert_eq!(read(sandbox, "marks/tok.host"), "gitlab.example.com\n");
    assert!(!read(sandbox, "log").contains(secret));
    // A host that's no host's name gets nothing to the tool.
    let (status, _, answer) = install
        .ask(
            &token,
            "POST",
            "/tools/tok/token",
            "host=https%3A%2F%2Fx&token=other",
        )
        .await;
    assert_eq!(status, 200);
    assert!(
        answer.contains(r#"<div class="problem">Give the host&#39;s name"#),
        "{answer}"
    );
    assert_eq!(read(sandbox, "marks/tok.token"), secret);
    // How the last update ended, with what it printed under it. That's the steps only,
    // and the page says where the rest was.
    assert!(
        page.contains(r#"<p id="update-end">The update ended.</p> <details id="update-output">"#),
        "{page}"
    );
    let in_terminal = "</details> <p class=\"muted\" id=\"in-terminal\">This update ran in a \
                       terminal. m8r keeps its steps and what failed. What the commands \
                       printed was in the terminal.</p>";
    assert!(page.contains(in_terminal), "{page}");
    assert!(
        !page.contains("The dotfiles repo isn&#39;t cloned") && !page.contains("dotfiles</a>:")
    );

    // "Sign in" runs the tool's `login` in a terminal. When it ends, m8r asks the tool.
    let (status, terminal, _) = install.ask(&token, "POST", "/tools/alpha/login", "").await;
    assert_eq!(status, 303);
    opened(&install, &terminal).await;
    // The terminal's name is the tool and the button, beside the tool's own command.
    named(&install, &token, &terminal, "alpha: Sign in", "touch ").await;
    ended(&install, &token, &terminal, "alpha.signed", "exit status 0").await;
    until("the tool's answer", || async {
        let row = tool_row(&db, "alpha").await?;
        (row.signed_in == Some(true)).then_some(())
    })
    .await;
    let page = install.page(&token, "/tools").await;
    assert!(
        page.contains(r#"<span class="status done">signed in</span>"#),
        "{page}"
    );
    assert!(page.contains("<pre>Signed in as dev</pre>"), "{page}");
    assert!(!page.contains("tool alpha</a>:"), "{page}");
    // "Update" runs its `update`.
    let (status, terminal, _) = install.ask(&token, "POST", "/tools/alpha/update", "").await;
    assert_eq!(status, 303);
    named(&install, &token, &terminal, "alpha: Update", "echo update ").await;
    ended(&install, &token, &terminal, "alpha.log", "exit status 0").await;
    assert_eq!(read(sandbox, "marks/alpha.log"), "install\nupdate\n");
    // The command has the lock until m8r has asked the tool how it is.
    let free = || async {
        until("the lock's end", || async {
            let page = install.page(&token, "/tools").await;
            (!page.contains(r#"id="updating""#)).then_some(())
        })
        .await;
    };
    free().await;
    // While an update is in progress, the page says so, and m8r starts no command of a tool
    // and no second update.
    let in_progress =
        r#"<p id="updating">An update, or a command of one tool, is in progress now."#;
    let refused = r#"<div class="problem">An update of the tools, or a command of one tool, is in progress. Wait for it to end.</div>"#;
    let commands = [
        "/tools/update",
        "/tools/alpha/install",
        "/tools/alpha/login",
    ];
    // With nothing in progress, `m8r task runs` has no line that the host's `m8r restart`
    // waits for.
    let nothing = "No run is in progress, and none waits.";
    let (said, lines) = runs_listed(&install).await;
    assert!(said.contains(nothing), "{said}");
    assert_eq!(lines, Vec::<String>::new());
    let lock = fs::File::create(sandbox.path("data/update.lock")).unwrap();
    lock.try_lock().unwrap();
    let page = install.page(&token, "/tools").await;
    assert!(page.contains(in_progress), "{page}");
    for path in commands {
        let (status, _, page) = install.ask(&token, "POST", path, "").await;
        assert_eq!(status, 200, "{path}");
        assert!(page.contains(refused), "{path}: {page}");
    }
    // A restart would end what's in progress, so it has a line there, with the id that no
    // run has and since when.
    let update_line = "0\trunning\tan update of the tools, or a command of one tool\t\t20";
    let (said, lines) = runs_listed(&install).await;
    assert!(!said.contains(nothing), "{said}");
    assert_eq!(lines.len(), 1, "{said}");
    assert!(lines[0].starts_with(update_line), "{said}");
    drop(lock);
    let page = install.page(&token, "/tools").await;
    assert!(!page.contains(r#"id="updating""#), "{page}");
    assert_eq!(read(sandbox, "marks/alpha.log"), "install\nupdate\n");
    // A tool's `update` in a terminal is such a command, for as long as its terminal takes:
    // no update of the tools starts under it, and no second command.
    fs::remove_file(marks.join("go")).unwrap();
    fs::remove_file(marks.join("slow.log")).unwrap();
    let (status, terminal, _) = install.ask(&token, "POST", "/tools/slow/update", "").await;
    assert_eq!(status, 303);
    until("the tool's update", || async {
        marks.join("slow.log").exists().then_some(())
    })
    .await;
    assert!(install.page(&token, "/tools").await.contains(in_progress));
    for path in commands {
        let (status, _, page) = install.ask(&token, "POST", path, "").await;
        assert_eq!(status, 200, "{path}");
        assert!(page.contains(refused), "{path}: {page}");
    }
    // The host sees it too, and waits for it as for a run.
    let (said, lines) = runs_listed(&install).await;
    assert_eq!(lines.len(), 1, "{said}");
    assert!(lines[0].starts_with(update_line), "{said}");
    let second = install.m8r(&["task", "update"]).output().await.unwrap();
    assert!(!second.status.success());
    let said = String::from_utf8_lossy(&second.stderr).into_owned()
        + &String::from_utf8_lossy(&second.stdout);
    assert!(
        said.contains("is in progress. Wait for it to end."),
        "{said}"
    );
    fs::write(marks.join("go"), "").unwrap();
    ended(&install, &token, &terminal, "slow.log", "exit status 0").await;
    free().await;
    assert_eq!(read(sandbox, "marks/slow.log"), "started\n");
    assert_eq!(read(sandbox, "marks/alpha.log"), "install\nupdate\n");
    // A sign-in waits for a person, and holds nothing: while it waits, the page says nothing
    // of it, and another command starts.
    fs::remove_file(marks.join("go")).unwrap();
    let (status, signing, _) = install.ask(&token, "POST", "/tools/slow/login", "").await;
    assert_eq!(status, 303);
    until("the tool's login", || async {
        marks.join("slow.signing").exists().then_some(())
    })
    .await;
    let page = install.page(&token, "/tools").await;
    assert!(!page.contains(r#"id="updating""#), "{page}");
    let (status, terminal, page) = install.ask(&token, "POST", "/tools/alpha/update", "").await;
    assert_eq!(status, 303, "{page}");
    ended(&install, &token, &terminal, "alpha.log", "exit status 0").await;
    assert_eq!(
        read(sandbox, "marks/alpha.log"),
        "install\nupdate\nupdate\n"
    );
    fs::write(marks.join("go"), "").unwrap();
    ended(&install, &token, &signing, "slow.signing", "exit status 0").await;
    // A command that the file doesn't give, and one that m8r doesn't know.
    let (status, _, page) = install.ask(&token, "POST", "/tools/beta/install", "").await;
    assert_eq!(status, 200);
    assert!(
        page.contains("The tool beta has no install command."),
        "{page}"
    );
    let (status, _, _) = install
        .ask(&token, "POST", "/tools/alpha/version", "")
        .await;
    assert_eq!(status, 404);

    // A repo's "Clone" clones it in a terminal, and m8r adds the repo when it's there.
    let page = install.page(&token, "/repos").await;
    assert!(
        page.contains(r#"<button formaction="/terminals/clone">Clone</button>"#),
        "{page}"
    );
    let form = format!("path=group/project&url={source}");
    let (status, terminal, page) = install.ask(&token, "POST", "/terminals/clone", &form).await;
    assert_eq!(status, 303, "{page}");
    opened(&install, &terminal).await;
    named(
        &install,
        &token,
        &terminal,
        "Clone group/project",
        "git clone -- ",
    )
    .await;
    ended(
        &install,
        &token,
        &terminal,
        "git clone -- ",
        "exit status 0",
    )
    .await;
    let added = || async { repos::Model::at(&db, "group/project").await.unwrap() };
    let repo = until("the repo", added).await;
    assert!(repos_dir.join("group/project/.git").is_dir());
    // A path on this machine names no project on a forge.
    assert_eq!(
        (repo.path.as_str(), repo.url.as_str()),
        ("group/project", "")
    );
    // A clone that's there is nothing to clone, and what git can't take is refused.
    let (status, _, page) = install.ask(&token, "POST", "/terminals/clone", &form).await;
    assert_eq!(status, 200);
    assert!(
        page.contains("is there already, so there&#39;s nothing to clone."),
        "{page}"
    );
    // So is the checkout of the dotfiles repo, which is no repo, by a clone or by its path.
    let checkout = format!("path={}&url={source}", checkout.display());
    for (path, form) in [("/terminals/clone", &checkout), ("/repos", &checkout)] {
        let (status, _, page) = install.ask(&token, "POST", path, form).await;
        assert_eq!(status, 200);
        assert!(
            page.contains("That&#39;s the checkout of the dotfiles repo, which m8r keeps itself."),
            "{path}: {page}"
        );
    }

    // A repo whose clone isn't there has a Clone of its own, which keeps the repo: the
    // clone goes where the form says now, and the repo is saved with that.
    let missing = crate::support::repo(&db, "group/missing", "").await;
    let page = install.page(&token, "/repos").await;
    let own = format!("/terminals/clone?repo_id={}", missing.id);
    assert!(
        page.contains(&format!(r#"<button formaction="{own}">Clone</button>"#)),
        "{page}"
    );
    let form = format!("path=group/found&url={source}");
    let (status, terminal, page) = install.ask(&token, "POST", &own, &form).await;
    assert_eq!(status, 303, "{page}");
    ended(
        &install,
        &token,
        &terminal,
        "git clone -- ",
        "exit status 0",
    )
    .await;
    until("the repo's new path", || async {
        let repo = repos::Model::find(&db, missing.id).await.unwrap();
        (repo.path == "group/found").then_some(())
    })
    .await;
    assert!(repos_dir.join("group/found/.git").is_dir());
    assert!(!repos_dir.join("group/missing").exists());
    let paths = || async {
        let repos = repos::Model::list(&db).await.unwrap();
        repos.into_iter().map(|repo| repo.path).collect::<Vec<_>>()
    };
    let saved = ["group/found", "group/project"];
    assert_eq!(paths().await, saved);
    // A repo that's gone has no Clone.
    let gone = "/terminals/clone?repo_id=987654";
    let (status, _, _) = install.ask(&token, "POST", gone, &form).await;
    assert_eq!(status, 404);

    // git can fail and leave a directory behind. That's no clone, and m8r saves no repo.
    // It's beside the repo's place, where git clones to, and the place has nothing.
    sandbox.tool(
        "git",
        "mkdir -p \"$4/.git\"\necho 'fatal: early EOF' >&2\nexit 128",
    );
    let form = format!("path=group/broken&url={source}");
    let (status, terminal, page) = install.ask(&token, "POST", "/terminals/clone", &form).await;
    assert_eq!(status, 303, "{page}");
    ended(
        &install,
        &token,
        &terminal,
        "git clone -- ",
        "exit status 128",
    )
    .await;
    sandbox.remove_tool("git");
    let left = repos_dir.join("group/broken.cloning");
    assert!(left.join(".git").is_dir());
    assert!(!repos_dir.join("group/broken").exists());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(paths().await, saved);
    // While it's there, no other clone to that place starts: the page says what to remove.
    let (status, _, page) = install.ask(&token, "POST", "/terminals/clone", &form).await;
    assert_eq!(status, 200);
    let remove = format!("clone again: rm -rf -- &#39;{}&#39;", left.display());
    assert!(page.contains(&remove), "{page}");
    fs::remove_dir_all(&left).unwrap();
    let (status, terminal, page) = install.ask(&token, "POST", "/terminals/clone", &form).await;
    assert_eq!(status, 303, "{page}");
    ended(
        &install,
        &token,
        &terminal,
        "git clone -- ",
        "exit status 0",
    )
    .await;
    assert!(repos_dir.join("group/broken/.git").is_dir());
    assert!(!left.exists());
    let saved = ["group/broken", "group/found", "group/project"];
    until("the repo", || async {
        (paths().await == saved).then_some(())
    })
    .await;
    for form in [
        "path=other&url=",
        "path=other&url=--upload-pack%3Dtouch+x",
        "path=other&url=--upload-pack%3Dx",
        "path=&url=x",
    ] {
        let (status, _, page) = install.ask(&token, "POST", "/terminals/clone", form).await;
        assert_eq!(status, 200);
        assert!(
            page.contains(r#"<div class="problem">Give the "#),
            "{form}: {page}"
        );
    }
    assert!(!repos_dir.join("other").exists());

    pages.kill().await.unwrap();
}

#[tokio::test]
async fn no_run_starts_in_a_repos_clone_while_git_makes_it() {
    let install = Install::new("dotfiles-half-clone");
    let sandbox = &install.sandbox;
    let origin = Origin::new(sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    origin.commit(&[("README", "a repo\n")]);
    let mut pages = install.start().await;
    let db = Database::connect(install.database()).await.unwrap();
    let token = tokens::Model::create(&db, "test", tokens::ALL).await;
    let token = token.unwrap().unwrap();
    let repos_dir = sandbox.path("git");
    settle(&db, "", &repos_dir).await;
    let source = origin.bare.to_string_lossy().into_owned();
    let at = marks.display();

    // A repo whose clone isn't there, with a task, and a run of it that waits: the first
    // day of an install that got its database from another one.
    let command = format!("cat > /dev/null; ls -A > {at}/seen");
    let task = unchecked(&db, "review", "group/slow", &command).await;
    let run = queue_one(&db, &task).await;
    let repo = repos::Model::at(&db, "group/slow").await.unwrap().unwrap();
    // git is slow. It makes its directory at the start of a clone, as the real one does,
    // and fills it later.
    sandbox.tool(
        "git",
        &format!(
            "if [ \"$1\" = clone ]; then\n  for last; do :; done\n  \
             /usr/bin/git init --quiet \"$last\"\n  touch {at}/cloning\n  \
             until test -e {at}/go; do sleep 0.1; done\n  rm -rf \"$last\"\nfi\n\
             exec /usr/bin/git \"$@\""
        ),
    );
    let own = format!("/terminals/clone?repo_id={}", repo.id);
    let form = format!("path=group/slow&url={source}");
    let (status, terminal, page) = install.ask(&token, "POST", &own, &form).await;
    assert_eq!(status, 303, "{page}");
    until("the clone's start", || async {
        marks.join("cloning").exists().then_some(())
    })
    .await;

    // The clone is in progress, and a tick comes. What git has made by now isn't at the
    // repo's place, so the run finds no clone, and its command never starts.
    let dir = repos_dir.join("group/slow");
    assert!(repos_dir.join("group/slow.cloning/.git").is_dir());
    let tick = install.m8r(&["task", "tick"]).output().await.unwrap();
    assert!(tick.status.success());
    let during = runs::Model::find(&db, run.id).await.unwrap();
    assert_eq!(
        (during.status.as_str(), during.error),
        ("failed", format!("{} isn't a directory.", dir.display()))
    );
    assert!(!marks.join("seen").exists());

    // The clone ends, and moves to the repo's place whole. The next run is in it.
    fs::write(marks.join("go"), "").unwrap();
    ended(
        &install,
        &token,
        &terminal,
        "git clone -- ",
        "exit status 0",
    )
    .await;
    sandbox.remove_tool("git");
    assert!(dir.join("README").exists());
    assert!(!repos_dir.join("group/slow.cloning").exists());
    let run = queue_one(&db, &task).await;
    let tick = install.m8r(&["task", "tick"]).output().await.unwrap();
    assert!(tick.status.success());
    let after = runs::Model::find(&db, run.id).await.unwrap();
    assert_eq!((after.status.as_str(), after.error.as_str()), ("done", ""));
    assert_eq!(read(sandbox, "marks/seen"), ".git\nREADME\n");
    pages.kill().await.unwrap();
}

#[tokio::test]
async fn the_update_task_waits_for_the_runs_and_prints_what_it_does() {
    let install = Install::new("dotfiles-task");
    let sandbox = &install.sandbox;
    let origin = Origin::new(sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    let file = format!(
        "install = \"echo the dotfiles are installed\"\n\n{}",
        tool(&marks, "alpha")
    );
    origin.commit(&[("m8r.toml", &file)]);
    let update = |install: &Install| {
        let mut update = install.m8r(&["task", "update"]);
        update.stdout(Stdio::piped()).stderr(Stdio::piped());
        update
    };

    // A task finds the database as a start of the pages left it.
    let migrated = install.m8r(&["db", "migrate"]).output().await.unwrap();
    assert!(migrated.status.success(), "{migrated:?}");

    // With no dotfiles repo, there's nothing to update, and the task says so.
    let refused = update(&install).output().await.unwrap();
    assert!(!refused.status.success());
    let said = String::from_utf8_lossy(&refused.stderr).into_owned()
        + &String::from_utf8_lossy(&refused.stdout);
    assert!(
        said.contains("The settings name no dotfiles repo"),
        "{said}"
    );
    let db = Database::connect(install.database()).await.unwrap();
    settle(&db, &origin.bare.to_string_lossy(), &sandbox.path("git")).await;

    // A tick has runs in progress: it holds the run lock. The update waits for it.
    let lock = fs::File::create(sandbox.path("data/run.lock")).unwrap();
    lock.try_lock().unwrap();
    let mut task = update(&install).spawn().unwrap();
    let mut lines = BufReader::new(task.stdout.take().unwrap()).lines();
    let waits = "A run is in progress. The update starts when it ends.";
    let said_so = async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if line == waits {
                return true;
            }
        }
        false
    };
    assert!(tokio::time::timeout(LIMIT, said_so).await.unwrap());
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(task.try_wait().unwrap().is_none());
    assert!(!sandbox.path("git").exists());
    drop(lock);

    // It prints each step, and each command prints there too.
    let mut printed = Vec::new();
    while let Some(line) = tokio::time::timeout(LIMIT, lines.next_line())
        .await
        .unwrap()
        .unwrap()
    {
        printed.push(line);
    }
    let status = tokio::time::timeout(LIMIT, task.wait())
        .await
        .unwrap()
        .unwrap();
    let printed = printed.join("\n");
    assert!(status.success(), "{printed}");
    for line in [
        "Update of the tools in a terminal, 20",
        "$ git clone -- ",
        "$ echo the dotfiles are installed\nthe dotfiles are installed",
        "alpha: install",
        "The update ended.",
    ] {
        assert!(printed.contains(line), "no {line} in {printed}");
    }
    // A person saw this update: it has no line of its own in the log, which is here too.
    assert!(!printed.contains("An update of the tools"), "{printed}");
    assert_eq!(read(sandbox, "marks/alpha.log"), "install\n");
    assert_eq!(tool_row(&db, "alpha").await.unwrap().installed, Some(true));
    // While the update has the run lock, no tick starts a run. It's free again now.
    let lock = fs::File::create(sandbox.path("data/run.lock")).unwrap();
    lock.try_lock().unwrap();
    drop(lock);

    // A step that fails is the task's failure, and it says which.
    origin.commit(&[(
        "m8r.toml",
        &format!("install = \"exit 7\"\n\n{}", tool(&marks, "alpha")),
    )]);
    let failed = update(&install).output().await.unwrap();
    assert!(!failed.status.success());
    let said = String::from_utf8_lossy(&failed.stderr).into_owned()
        + &String::from_utf8_lossy(&failed.stdout);
    assert!(
        said.contains("The install command of the dotfiles repo failed"),
        "{said}"
    );
    assert_eq!(read(sandbox, "marks/alpha.log"), "install\nupdate\n");
}

#[tokio::test]
async fn a_stop_of_m8r_ends_an_update_and_the_next_tick_updates_again() {
    let install = Install::new("dotfiles-stop");
    let sandbox = &install.sandbox;
    let origin = Origin::new(sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    let at = marks.display();
    // The dotfiles' install command goes on only when someone lets it.
    // The file says when m8r's own task runs, which is the update.
    let every_minute = "[[tasks]]\nname = \"update tools\"\nschedule = \"* * * * *\"\n";
    let file = format!(
        "install = \"echo started >> {at}/started; until test -e {at}/go; do sleep 0.1; done\"\n\
         \n{every_minute}\n{}",
        tool(&marks, "alpha")
    );
    origin.commit(&[("m8r.toml", &file)]);
    let migrated = install.m8r(&["db", "migrate"]).output().await.unwrap();
    assert!(migrated.status.success(), "{migrated:?}");
    let db = Database::connect(install.database()).await.unwrap();
    let repos_dir = sandbox.path("git");
    let source = origin.bare.to_string_lossy().into_owned();
    settle(&db, &source, &repos_dir).await;
    // The checkout is there, and no update ended yet: one is due.
    fs::create_dir_all(&repos_dir).unwrap();
    origin.git(&repos_dir, &["clone", "--quiet", &source, "dotfiles"]);
    let tick = |install: &Install| {
        let mut tick = install.m8r(&["task", "tick"]);
        tick.stdout(Stdio::piped()).stderr(Stdio::piped());
        tick
    };

    // A tick starts the update, and m8r is told to stop while the install command runs.
    let mut first = tick(&install).spawn().unwrap();
    until("the install command", || async {
        marks.join("started").exists().then_some(())
    })
    .await;
    let pid = first.id().unwrap().to_string();
    let told = std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap();
    assert!(told.success());
    let ended = tokio::time::timeout(LIMIT, first.wait()).await;
    assert!(ended.unwrap().unwrap().success());

    // The update ended there, as its output says. It's no failure of the dotfiles, the
    // tools weren't reached, and it doesn't count as an update.
    let output = read(sandbox, "data/update.out");
    assert!(
        output.ends_with("m8r stopped, and the update with it.\n"),
        "{output}"
    );
    assert!(!output.contains("alpha"), "{output}");
    assert_eq!(read(sandbox, "marks/alpha.log"), "");
    let record = record::Model::get(&db).await.unwrap();
    assert_eq!(record.tools_updated_at, None);
    let failed = m8r::models::errors::Model::open_of(&db, "install").await;
    assert_eq!(failed.unwrap(), None);
    // Nothing of the command is left to go on.
    assert_eq!(read(sandbox, "marks/started"), "started\n");
    fs::write(marks.join("go"), "").unwrap();

    // The next tick updates again, from the start.
    let second = tick(&install).output().await.unwrap();
    assert!(second.status.success(), "{second:?}");
    assert_eq!(read(sandbox, "marks/started"), "started\nstarted\n");
    assert_eq!(read(sandbox, "marks/alpha.log"), "install\n");
    let output = read(sandbox, "data/update.out");
    assert!(output.ends_with("The update ended.\n"), "{output}");
    let record = record::Model::get(&db).await.unwrap();
    assert!(record.tools_updated_at.is_some());

    // A stop can come while a tool says its version, where no step of the update runs.
    // The dotfiles get a tool whose `version` answers only when someone lets it, and a run
    // waits for the update.
    let slow = format!(
        "[[tools]]\nname = \"slow\"\ninstall = \"echo install >> {at}/slow.log\"\n\
         version = \"echo asked >> {at}/asked; until test -e {at}/answer; do sleep 0.1; done\"\n"
    );
    let file = format!("{every_minute}\n{slow}");
    origin.commit(&[("m8r.toml", &file)]);
    let long_ago = Utc::now() - chrono::Duration::days(2);
    let mut due = record.into_active_model();
    due.tools_updated_at = Set(Some(long_ago.into()));
    due.update(&db).await.unwrap();
    let repo = sandbox.repo().to_string_lossy().into_owned();
    let run = queue(&db, "triage", &repo, "cat > /dev/null; echo ran").await;
    let mut third = tick(&install).spawn().unwrap();
    until("the version command", || async {
        marks.join("asked").exists().then_some(())
    })
    .await;
    let pid = third.id().unwrap().to_string();
    let told_at = Instant::now();
    let told = std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap();
    assert!(told.success());
    let ended = tokio::time::timeout(LIMIT, third.wait()).await;
    assert!(ended.unwrap().unwrap().success());
    // It ended at the stop, and not when the tool's time to answer was over.
    assert!(told_at.elapsed() < Duration::from_secs(10));

    // The update ended there. What the tool said while m8r ended it says nothing of the
    // tool: it isn't "not installed", so nothing installed it. No run started, and the
    // update comes again.
    let output = read(sandbox, "data/update.out");
    assert!(
        output.ends_with("m8r stopped, and the update with it.\n"),
        "{output}"
    );
    assert_eq!(read(sandbox, "marks/slow.log"), "");
    let slow = tool_row(&db, "slow").await.unwrap();
    assert_eq!((slow.installed, slow.checked_at), (None, None));
    let failed = m8r::models::errors::Model::open_of(&db, "tool slow").await;
    assert_eq!(failed.unwrap(), None);
    let record = record::Model::get(&db).await.unwrap();
    let last = record.tools_updated_at.unwrap();
    assert_eq!(last.timestamp(), long_ago.timestamp());
    let waits = runs::Model::find(&db, run.id).await.unwrap();
    assert_eq!(waits.status, "queued");
    // Nothing of the command is left to ask on.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(read(sandbox, "marks/asked"), "asked\n");

    // The next tick updates, and then starts the run.
    fs::write(marks.join("answer"), "").unwrap();
    let fourth = tick(&install).output().await.unwrap();
    assert!(fourth.status.success(), "{fourth:?}");
    let record = record::Model::get(&db).await.unwrap();
    assert!(record.tools_updated_at.unwrap().timestamp() > long_ago.timestamp());
    assert_eq!(tool_row(&db, "slow").await.unwrap().installed, Some(true));
    let ran = runs::Model::find(&db, run.id).await.unwrap();
    assert_eq!(
        (ran.status.as_str(), ran.output.as_str()),
        ("done", "ran\n")
    );
}
