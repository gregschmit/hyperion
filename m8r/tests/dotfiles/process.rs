//! m8r as a process that manages its account, with a home and a data directory of its own:
//! the Tools page's buttons open terminals that run the file's commands, a tick clones the
//! dotfiles repo and runs its install, a repo's "Clone" clones it, and a stop of m8r ends
//! what a tick runs.
//!
//! Only the pages start here, and one tick at a time: never the scheduler.

use std::{
    fs,
    process::Stdio,
    time::{Duration, Instant},
};

use m8r::models::{
    agent_session_turns, agent_sessions, agent_task_runs, agent_tasks, agents, errors, repos,
    tokens,
};
use sea_orm::{Database, IntoActiveModel};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::{Child, Command},
};

use super::{file, message, read, settle, Origin};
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
        sandbox.stand_in("cat");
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

#[tokio::test]
async fn the_tools_page_runs_the_files_commands_in_terminals() {
    let install = Install::new("dotfiles-pages");
    let sandbox = &install.sandbox;
    let origin = Origin::new(sandbox);
    // The auth goes on only when someone lets it.
    origin.say(&file(
        sandbox,
        "install = \"pwd > {at}/installed-in\"\nupdate = \"echo update >> {at}/updates\"\n\
         auth = \"touch {at}/signing; until test -e {at}/go; do sleep 0.1; done; \
         touch {at}/signed\"\n\
         auth_check = \"test -e {at}/signed && echo 'dotfiles: claude: signed in'\"\n\
         tools = [\"claude\", \"codex\"]\n",
    ));
    let marks = sandbox.path("marks");
    let mut pages = install.start().await;
    let db = Database::connect(install.database()).await.unwrap();
    let token = tokens::Model::create(&db, "test", tokens::ALL).await;
    let token = token.unwrap().unwrap();
    let repos_dir = sandbox.path("git");

    // A new m8r says how to set its account up, and the pages do that here.
    let page = install.page(&token, "/agent_tasks").await;
    assert!(page.contains("has nothing to do yet"), "{page}");
    let by_itself = r#"On <a href="/tools">Tools</a>, m8r clones the dotfiles repo and runs its install by itself"#;
    assert!(page.contains(by_itself), "{page}");
    assert!(!page.contains("It installs none of them"), "{page}");

    // No dotfiles repo yet: the page says so, and offers nothing.
    let page = install.page(&token, "/tools").await;
    assert!(
        page.contains("The settings name no dotfiles repo"),
        "{page}"
    );
    assert!(!page.contains("formaction"), "{page}");

    // With one, the page shows that it isn't cloned yet. That's nothing wrong: a tick
    // clones it. Until then, there's no file to give a command.
    settle(&db, &origin.source(), &repos_dir).await;
    let page = install.page(&token, "/tools").await;
    assert!(page.contains(&origin.source()), "{page}");
    let not_cloned =
        r#"<small id="not-cloned">not cloned yet: m8r clones it within a minute or two</small>"#;
    assert!(page.contains(not_cloned), "{page}");
    assert!(!page.contains("formaction"), "{page}");
    let (status, _, page) = install.ask(&token, "POST", "/tools/auth", "").await;
    assert_eq!(status, 200);
    assert!(page.contains("so it has no command to run."), "{page}");

    // A tick clones the repo, and runs its install in the checkout.
    let tick = install.m8r(&["task", "tick"]).output().await.unwrap();
    assert!(tick.status.success(), "{tick:?}");
    let checkout = repos_dir.join("dotfiles");
    assert!(checkout.join(".git").is_dir());
    assert_eq!(
        fs::canonicalize(read(sandbox, "marks/installed-in").trim()).unwrap(),
        fs::canonicalize(&checkout).unwrap()
    );

    // The page shows the checkout, what the file says by the name of each key, and a
    // button for each command. No tool is signed in, so "Auth" is what to choose.
    let page = install.page(&token, "/tools").await;
    assert!(page.contains(r#"<small id="commit">at "#), "{page}");
    assert!(page.contains("Change the dotfiles"), "{page}");
    for row in [
        r#"<th scope="row">Repos dir</th>"#,
        r#"<th scope="row">Install</th>"#,
        r#"<th scope="row">Update</th>"#,
        r#"<th scope="row">Auth</th>"#,
        r#"<th scope="row">Auth check</th>"#,
        r#"<td class="mono" id="file-tools">claude, codex</td>"#,
        r#"<button class="primary" formaction="/tools/auth">Auth</button>"#,
        r#"<button formaction="/tools/update">Update</button>"#,
        r#"<button formaction="/tools/install">Install</button>"#,
        "<button>Auth check</button>",
        r#"<span class="status failed">exit status 1</span>"#,
        "The last clone or install",
    ] {
        assert!(page.contains(row), "no {row} in {page}");
    }
    let why = message(&db, errors::AUTH).await;
    assert!(why.ends_with("Open Tools, and choose Auth."), "{why}");

    // "Auth" opens a terminal that runs the file's command, where a person answers it.
    let (status, terminal, _) = install.ask(&token, "POST", "/tools/auth", "").await;
    assert_eq!(status, 303);
    assert!(terminal.starts_with("/terminals/"), "{terminal}");
    // Each terminal that the pages open has its line in the log, whatever it runs.
    opened(&install, &terminal).await;
    // Its name is the button's, and its command is the file's.
    named(&install, &token, &terminal, "Auth", "touch ").await;
    until("the auth command", || async {
        marks.join("signing").exists().then_some(())
    })
    .await;
    assert!(!marks.join("signed").exists());
    fs::write(marks.join("go"), "").unwrap();
    ended(&install, &token, &terminal, "touch ", "exit status 0").await;
    // When the command ends, m8r checks the sign-ins by itself.
    let page = until("the check after the auth", || async {
        let page = install.page(&token, "/tools").await;
        page.contains(r#"<span class="status done">signed in</span>"#)
            .then_some(page)
    })
    .await;
    assert!(page.contains("dotfiles: claude: signed in"), "{page}");
    assert!(
        page.contains(r#"<button formaction="/tools/auth">Auth</button>"#),
        "{page}"
    );
    assert_eq!(message(&db, errors::AUTH).await, "");

    // "Update" and "Install" do the same with their commands. The install runs in the
    // checkout.
    let (status, terminal, _) = install.ask(&token, "POST", "/tools/update", "").await;
    assert_eq!(status, 303);
    named(&install, &token, &terminal, "Update", "echo update ").await;
    ended(&install, &token, &terminal, "echo update ", "exit status 0").await;
    assert_eq!(read(sandbox, "marks/updates"), "update\n");
    fs::remove_file(marks.join("installed-in")).unwrap();
    let (status, terminal, _) = install.ask(&token, "POST", "/tools/install", "").await;
    assert_eq!(status, 303);
    named(&install, &token, &terminal, "Install", "cd ").await;
    ended(&install, &token, &terminal, "cd ", "exit status 0").await;
    assert_eq!(
        fs::canonicalize(read(sandbox, "marks/installed-in").trim()).unwrap(),
        fs::canonicalize(&checkout).unwrap()
    );

    // "Auth check" checks now.
    fs::remove_file(marks.join("signed")).unwrap();
    let (status, back, _) = install.ask(&token, "POST", "/tools/check", "").await;
    assert_eq!((status, back.as_str()), (303, "/tools"));
    let page = install.page(&token, "/tools").await;
    assert!(
        page.contains(r#"<span class="status failed">exit status 1</span>"#),
        "{page}"
    );
    // The file has no other command for a person to run.
    for path in ["/tools/auth_check", "/tools/claude", "/tools/claude/login"] {
        let (status, _, _) = install.ask(&token, "POST", path, "").await;
        assert_eq!(status, 404, "{path}");
    }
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
    let source = origin.source();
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
    let during = agent_task_runs::Model::find(&db, run.id).await.unwrap();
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
    let after = agent_task_runs::Model::find(&db, run.id).await.unwrap();
    assert_eq!((after.status.as_str(), after.error.as_str()), ("done", ""));
    assert_eq!(read(sandbox, "marks/seen"), ".git\nREADME\n");
    pages.kill().await.unwrap();
}

#[tokio::test]
async fn a_stop_of_m8r_ends_what_a_tick_runs_and_the_next_tick_runs_it_again() {
    let install = Install::new("dotfiles-stop");
    let sandbox = &install.sandbox;
    let origin = Origin::new(sandbox);
    // The install and the update each go on only when someone lets them.
    origin.say(&file(
        sandbox,
        "install = \"echo started >> {at}/started; until test -e {at}/go; do sleep 0.1; done\"\n\
         update = \"echo update >> {at}/updates; until test -e {at}/answer; do sleep 0.1; \
         done\"\n",
    ));
    let marks = sandbox.path("marks");
    let migrated = install.m8r(&["db", "migrate"]).output().await.unwrap();
    assert!(migrated.status.success(), "{migrated:?}");
    let db = Database::connect(install.database()).await.unwrap();
    let repos_dir = sandbox.path("git");
    settle(&db, &origin.source(), &repos_dir).await;
    let installed = repos_dir.join("dotfiles/.git/m8r-installed");
    let tick = |install: &Install| {
        let mut tick = install.m8r(&["task", "tick"]);
        tick.stdout(Stdio::piped()).stderr(Stdio::piped());
        tick
    };
    // Tell the tick to stop, as the system does when m8r stops.
    let stop = |tick: &Child| {
        let pid = tick.id().unwrap().to_string();
        let told = std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap();
        assert!(told.success());
    };

    // A tick clones the repo and starts its install, and m8r is told to stop.
    let mut first = tick(&install).spawn().unwrap();
    until("the install command", || async {
        marks.join("started").exists().then_some(())
    })
    .await;
    // The host's `m8r restart` waits for each line of `task runs` that starts with an id.
    // The install has one while it's in progress, with the id that no run has.
    let listed = |install: &Install| {
        let runs = install.m8r(&["task", "runs"]).output();
        async { String::from_utf8(runs.await.unwrap().stdout).unwrap() }
    };
    let list = listed(&install).await;
    assert!(
        list.contains("0\trunning\ta command of the dotfiles repo\t\t\n"),
        "{list}"
    );
    stop(&first);
    let ended = tokio::time::timeout(LIMIT, first.wait()).await;
    assert!(ended.unwrap().unwrap().success());
    let list = listed(&install).await;
    assert!(
        list.contains("No run is in progress, and none waits."),
        "{list}"
    );
    // The install ended there. That's no failure of the dotfiles, and no install.
    assert_eq!(message(&db, errors::INSTALL).await, "");
    assert!(!installed.exists());
    // Nothing of the command is left to go on.
    assert_eq!(read(sandbox, "marks/started"), "started\n");
    fs::write(marks.join("go"), "").unwrap();

    // The next tick runs it again, from the start.
    let second = tick(&install).output().await.unwrap();
    assert!(second.status.success(), "{second:?}");
    assert_eq!(read(sandbox, "marks/started"), "started\nstarted\n");
    assert!(installed.exists());
    assert_eq!(read(sandbox, "marks/updates"), "");

    // A stop can come while the update before a run goes on. The run doesn't start under
    // a stop, and waits.
    let repo = sandbox.repo().to_string_lossy().into_owned();
    let run = queue(&db, "triage", &repo, "cat > /dev/null; echo ran").await;
    let mut third = tick(&install).spawn().unwrap();
    until("the update command", || async {
        marks.join("updates").exists().then_some(())
    })
    .await;
    let told_at = Instant::now();
    stop(&third);
    let ended = tokio::time::timeout(LIMIT, third.wait()).await;
    assert!(ended.unwrap().unwrap().success());
    // It ended at the stop, and not when the command's time was over.
    assert!(told_at.elapsed() < Duration::from_secs(10));
    assert_eq!(message(&db, errors::UPDATE).await, "");
    let waits = agent_task_runs::Model::find(&db, run.id).await.unwrap();
    assert_eq!(waits.status, "queued");

    // The next tick updates, and then starts the run.
    fs::write(marks.join("answer"), "").unwrap();
    let fourth = tick(&install).output().await.unwrap();
    assert!(fourth.status.success(), "{fourth:?}");
    assert_eq!(read(sandbox, "marks/updates"), "update\nupdate\n");
    let ran = agent_task_runs::Model::find(&db, run.id).await.unwrap();
    assert_eq!(
        (ran.status.as_str(), ran.output.as_str()),
        ("done", "ran\n")
    );

    // An agent answers in a session. The pages' process has that agent, and a restart
    // would end it, so `task runs` has a line for it too.
    let agent = agents::Model::default(&db).await.unwrap().unwrap();
    let started = agent_sessions::Model::start(&db, &agent, None, "Hello.").await;
    let (session, turn) = started.unwrap().unwrap();
    let list = listed(&install).await;
    let line = format!("0\trunning\tan answer in session {}\t\t", session.id);
    assert!(list.contains(&line), "{list}");
    // The update could change the tools under that agent. So it waits for a later tick,
    // and the run starts without it.
    let (task, _) = agent_tasks::Model::find(&db, ran.agent_task_id)
        .await
        .unwrap();
    let run = queue_one(&db, &task).await;
    let fifth = tick(&install).output().await.unwrap();
    assert!(fifth.status.success(), "{fifth:?}");
    assert_eq!(read(sandbox, "marks/updates"), "update\nupdate\n");
    let ran = agent_task_runs::Model::find(&db, run.id).await.unwrap();
    assert_eq!(ran.status, "done");

    // The answer is out. The next tick that has a run updates first, as before.
    let turn = turn.into_active_model();
    let done = agent_session_turns::Status::Done;
    let over = turn.finished(&db, done, "Hi.".to_string(), String::new());
    over.await.unwrap();
    let list = listed(&install).await;
    assert!(
        list.contains("No run is in progress, and none waits."),
        "{list}"
    );
    queue_one(&db, &task).await;
    let sixth = tick(&install).output().await.unwrap();
    assert!(sixth.status.success(), "{sixth:?}");
    assert_eq!(read(sandbox, "marks/updates"), "update\nupdate\nupdate\n");
}
