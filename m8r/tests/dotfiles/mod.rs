//! The dotfiles repo and the tools that its `m8r.toml` declares: the file's reader, what an
//! update runs for a tool, when an update is due, and whole updates of a dotfiles repo in a
//! sandbox. Its commands are lines that leave marks in the sandbox, so no test installs
//! anything, and none touches the developer's home.

mod task;
mod tick;

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command as Process,
};

use chrono::{Duration, Utc};
use jiff::Zoned;
use loco_rs::prelude::*;
use m8r::{
    app::App,
    dotfiles::{self, Account, Alone, Checkout, Command, File, Limits, Outcome, Tool, Way},
    models::{
        errors, repos,
        settings::{self as record, Managed},
        tools as rows,
    },
    settings::Settings,
    tools::Stop,
};
use serial_test::serial;

use crate::support::Sandbox;

/// A dotfiles repo on this machine: a bare repo for m8r to clone, and a clone of it where a
/// test commits.
pub struct Origin {
    home: PathBuf,
    pub bare: PathBuf,
    work: PathBuf,
}

impl Origin {
    /// A new one in `sandbox`, with no commit yet. The sandbox's shell gets a home of its
    /// own and no git config, so what m8r runs reads nothing of the developer's.
    pub fn new(sandbox: &Sandbox) -> Self {
        let home = sandbox.path("home");
        fs::create_dir_all(&home).unwrap();
        sandbox.tool(
            "shell",
            &format!(
                "PATH=\"{}:/usr/bin:/bin\"\nHOME=\"{}\"\nGIT_CONFIG_GLOBAL=/dev/null\n\
                 GIT_CONFIG_SYSTEM=/dev/null\nexport PATH HOME GIT_CONFIG_GLOBAL \
                 GIT_CONFIG_SYSTEM\n[ \"$1\" = -lc ] && shift\nexec /bin/sh -c \"$@\"",
                sandbox.path("bin").display(),
                home.display()
            ),
        );
        let origin = Self {
            home,
            bare: sandbox.path("origin/dotfiles.git"),
            work: sandbox.path("origin/work"),
        };
        fs::create_dir_all(&origin.bare).unwrap();
        origin.git(&origin.bare, &["init", "--quiet", "--bare", "-b", "main"]);
        let (bare, work) = (origin.bare.to_string_lossy(), origin.work.to_string_lossy());
        origin.git(&origin.bare, &["clone", "--quiet", &bare, &work]);
        origin
    }

    /// Run git in `dir` with a home of its own and no config, as the sandbox's shell does.
    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = Process::new("/usr/bin/git")
            .args(args)
            .current_dir(dir)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Dev")
            .env("GIT_AUTHOR_EMAIL", "dev@example.com")
            .env("GIT_COMMITTER_NAME", "Dev")
            .env("GIT_COMMITTER_EMAIL", "dev@example.com")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stdout).into_owned();
        let complaint = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "git {args:?}: {said}{complaint}");
        said
    }

    /// Commit `files` to the repo, each with what it says. A file named `install` can run.
    pub fn commit(&self, files: &[(&str, &str)]) {
        for (name, text) in files {
            let path = self.work.join(name);
            fs::write(&path, text).unwrap();
            if *name == "install" {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        self.git(&self.work, &["add", "--all"]);
        self.git(
            &self.work,
            &["commit", "--quiet", "-m", "Change the dotfiles"],
        );
        self.git(&self.work, &["push", "--quiet", "origin", "main"]);
    }
}

/// The account that the sandbox stands for: its shell, its data directory, and a home of its
/// own.
pub fn account(sandbox: &Sandbox, ctx: &AppContext, managed: bool) -> Account {
    let mut settings = Settings::from_context(&sandbox.context(ctx, "cat")).unwrap();
    settings.managed = managed;
    let home = sandbox.path("home");
    fs::create_dir_all(&home).unwrap();
    Account { settings, home }
}

/// Say the dotfiles repo and the repos dir in the settings record.
pub async fn settle(db: &DatabaseConnection, dotfiles_repo: &str, repos_dir: &Path) {
    let mut row = record::Model::get(db).await.unwrap().into_active_model();
    row.dotfiles_repo = Set(dotfiles_repo.to_string());
    row.repos_dir = Set(repos_dir.to_string_lossy().into_owned());
    row.update(db).await.unwrap();
}

/// A file's text read from the sandbox, or blank with no such file.
pub fn read(sandbox: &Sandbox, name: &str) -> String {
    fs::read_to_string(sandbox.path(name)).unwrap_or_default()
}

/// The open errors: each one's subject and message.
pub async fn open(db: &DatabaseConnection) -> Vec<(String, String)> {
    let open = errors::Model::open(db).await.unwrap();
    let mut open: Vec<_> = open
        .into_iter()
        .map(|error| (error.subject, error.message))
        .filter(|(subject, _)| subject != errors::TASKS)
        .collect();
    open.sort();
    open
}

/// The message of the open error of `subject`.
async fn message(db: &DatabaseConnection, subject: &str) -> String {
    let open = errors::Model::open_of(db, subject).await.unwrap();
    open.map(|error| error.message).unwrap_or_default()
}

async fn row(db: &DatabaseConnection, name: &str) -> rows::Model {
    rows::Model::named(db, name).await.unwrap().unwrap()
}

async fn names(db: &DatabaseConnection) -> Vec<String> {
    let rows = rows::Model::list(db).await.unwrap();
    rows.into_iter().map(|row| row.name).collect()
}

/// A tool whose commands leave marks in the sandbox at `at`: it's installed when the file
/// `<name>` is there, and signed in when `<name>.signed` is. Its `install` makes the first
/// file, and each command that runs adds its own name to `<name>.log`.
pub fn tool(at: &Path, name: &str) -> String {
    let at = at.display();
    format!(
        "[[tools]]\nname = \"{name}\"\n\
         install = \"touch {at}/{name} && echo install >> {at}/{name}.log\"\n\
         update = \"echo update >> {at}/{name}.log\"\n\
         version = \"test -e {at}/{name} && echo '{name} 1.2.3'\"\n\
         login = \"touch {at}/{name}.signed\"\n\
         status = \"test -e {at}/{name}.signed && echo 'Signed in as dev'\"\n\n"
    )
}

/// The way of an update with nobody there, with the time that a tick gives it.
pub fn alone() -> Way {
    within(Limits::default())
}

/// The same, with `limits` for its time.
fn within(limits: Limits) -> Way {
    Way::Unattended(Alone {
        limits,
        stop: Stop::listen().unwrap(),
    })
}

/// An update with nobody there, which must start.
pub async fn update(db: &DatabaseConnection, account: &Account) -> Outcome {
    let updated = dotfiles::update(db, account, alone()).await;
    updated.unwrap().unwrap()
}

fn text(value: &str) -> Option<String> {
    Some(value.to_string())
}

#[test]
fn the_file_gives_each_of_its_keys() {
    let file = File::parse(
        r#"
        repos_dir = " ~/src "
        install = "./install"
        update_when = "every day at 04:00"

        [[tools]]
        name = "claude"
        install = "install_tool claude"
        update = "claude update"
        version = "claude --version"
        login = "claude auth login"
        status = "claude auth status"

        [[tools]]
        name = " uv "
        install = "   "
        "#,
    )
    .unwrap();
    assert_eq!(
        file,
        File {
            repos_dir: text("~/src"),
            install: text("./install"),
            update_when: text("every day at 04:00"),
            tools: vec![
                Tool {
                    name: "claude".to_string(),
                    install: text("install_tool claude"),
                    update: text("claude update"),
                    version: text("claude --version"),
                    login: text("claude auth login"),
                    status: text("claude auth status"),
                },
                // A name is all that a tool needs, and a blank command is none.
                Tool {
                    name: "uv".to_string(),
                    ..Tool::default()
                },
            ],
        }
    );
    // Every key is optional, so a file that says nothing is a file.
    assert_eq!(File::parse("").unwrap(), File::default());
    assert_eq!(File::parse("# Nothing yet.\n").unwrap(), File::default());
    // A time can be cron, as a task's.
    let file = File::parse("update_when = \"0 4 * * *\"").unwrap();
    assert_eq!(file.update_when, text("0 4 * * *"));
    // And it can be more than one, one to a line.
    let both = "update_when = \"\"\"\n0 4 * * *\n\n  every monday at 16:00\n\"\"\"\n";
    let file = File::parse(both).unwrap();
    assert_eq!(
        file.update_when,
        text("0 4 * * *\n\n  every monday at 16:00")
    );
}

#[test]
fn the_file_refuses_what_m8r_cant_use_and_says_why() {
    let refused = |text: &str| File::parse(text).unwrap_err();

    // A key that m8r doesn't know, by its name and its line.
    let why = refused("install = \"./install\"\nupdate_wen = \"every day at 04:00\"\n");
    assert!(
        why.starts_with("Line 2: unknown field `update_wen`"),
        "{why}"
    );
    assert!(why.contains("`update_when`"), "{why}");
    let why = refused("[[tools]]\nname = \"claude\"\nupgrade = \"claude update\"\n");
    assert!(why.contains("unknown field `upgrade`"), "{why}");
    assert!(why.contains("`update`"), "{why}");
    // A value of another kind, and what isn't TOML.
    let why = refused("install = 3\n");
    assert!(
        why.starts_with("Line 1: invalid type: integer `3`"),
        "{why}"
    );
    assert!(refused("install = \n").starts_with("Line 1: "));
    assert!(!refused("[tools]\nname = \"claude\"\n").is_empty());

    assert_eq!(
        refused("[[tools]]\nname = \"claude\"\n\n[[tools]]\nversion = \"uv --version\"\n"),
        "Tool 2 has no name, and each tool needs one."
    );
    assert_eq!(
        refused("[[tools]]\nname = \"  \"\n"),
        "Tool 1 has no name, and each tool needs one."
    );
    assert_eq!(
        refused("[[tools]]\nname = \"gh\"\n\n[[tools]]\nname = \"gh\"\n"),
        "Two tools have the name gh, and a name is one tool."
    );
    // A name goes into a page's address and an error's subject.
    for name in ["a tool", "a/b", "claude;", "é", ".", "..", &"a".repeat(65)] {
        let why = refused(&format!("[[tools]]\nname = \"{name}\"\n"));
        assert!(why.starts_with("A tool's name is letters, digits"), "{why}");
    }
    assert!(File::parse(&format!("[[tools]]\nname = \"{}\"\n", "a".repeat(64))).is_ok());
    assert!(File::parse("[[tools]]\nname = \"node.js_20-lts\"\n").is_ok());

    let why = refused("update_when = \"whenever\"\n");
    assert!(why.starts_with("update_when: "), "{why}");
    assert!(!why.contains('\n'), "{why}");
    let why = refused("update_when = \"61 4 * * *\"\n");
    assert!(
        why.starts_with("update_when: m8r can't use that cron expression"),
        "{why}"
    );
    // Each of its lines is a time.
    let why = refused("update_when = \"\"\"\n0 4 * * *\n61 4 * * *\n\"\"\"\n");
    assert!(
        why.starts_with("update_when: m8r can't use that cron expression"),
        "{why}"
    );
    assert_eq!(
        refused("repos_dir = \"git\"\n"),
        "repos_dir: A repos dir says its whole place: it starts with ~/ or with /, such as \
         ~/git."
    );
}

#[test]
fn the_readmes_example_is_a_file_that_m8r_reads() {
    let readme = fs::read_to_string("README.md").unwrap();
    let (_, tools) = readme.split_once("\n### Tools\n").unwrap();
    let (_, example) = tools.split_once("```toml\n").unwrap();
    let (example, _) = example.split_once("```").unwrap();
    let file = File::parse(example).unwrap();
    assert_eq!(file.repos_dir, text("~/git"));
    assert_eq!(file.install, text("./install"));
    assert!(file.update_when.is_some());
    let names: Vec<&str> = file.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(
        names,
        ["agy", "claude", "codex", "herdr", "uv", "mise", "opencode", "rustup", "gh", "glab"]
    );
    // Each has a way to be installed, which is all that m8r needs to bring it up to date.
    assert!(file.tools.iter().all(|tool| tool.install.is_some()));
}

#[test]
fn an_update_runs_one_command_for_each_state_of_a_tool() {
    let tool = |install: bool, update: bool| Tool {
        name: "claude".to_string(),
        install: install.then(|| "install it".to_string()),
        update: update.then(|| "update it".to_string()),
        ..Tool::default()
    };
    let (install, update) = (
        Some((Command::Install, "install it")),
        Some((Command::Update, "update it")),
    );
    let both = tool(true, true);
    // `version` failed: the tool isn't installed.
    assert_eq!(both.at_update(Some(false)), install);
    // `version` succeeded.
    assert_eq!(both.at_update(Some(true)), update);
    // No `version`: m8r takes it that the tool is installed.
    assert_eq!(both.at_update(None), update);

    // Without `update`, `install` runs again.
    let only_install = tool(true, false);
    assert_eq!(only_install.at_update(Some(false)), install);
    assert_eq!(only_install.at_update(Some(true)), install);
    assert_eq!(only_install.at_update(None), install);

    // `update` never installs.
    let only_update = tool(false, true);
    assert_eq!(only_update.at_update(Some(false)), None);
    assert_eq!(only_update.at_update(Some(true)), update);
    assert_eq!(only_update.at_update(None), update);

    let neither = tool(false, false);
    for installed in [Some(false), Some(true), None] {
        assert_eq!(neither.at_update(installed), None);
    }

    assert_eq!(both.command(Command::Login), None);
    assert_eq!(Command::parse("login"), Some(Command::Login));
    assert_eq!(Command::parse("version"), None);
}

#[test]
fn the_checkout_has_the_repos_name_in_the_repos_dir() {
    let dir = |source: &str, repos_dir: &str| {
        let record = record::Model {
            created_at: Utc::now().into(),
            updated_at: Utc::now().into(),
            id: 1,
            username: String::new(),
            dotfiles_repo: source.to_string(),
            repos_dir: repos_dir.to_string(),
            ssh_public_key: String::new(),
            ssh_private_key: String::new(),
            fqdn: String::new(),
            memory_limit_gb: None,
            tools_updated_at: None,
        };
        Checkout::of(&record, Path::new("/home/dev")).map(|checkout| checkout.map(|at| at.dir))
    };
    let at = |path: &str| Some(Ok(PathBuf::from(path)));
    assert_eq!(
        dir("git@git.example.com:you/dotfiles.git", "~/git"),
        at("/home/dev/git/dotfiles")
    );
    assert_eq!(
        dir("git@git.example.com:dotfiles", "~/git"),
        at("/home/dev/git/dotfiles")
    );
    assert_eq!(
        dir(" https://git.example.com/you/my.dotfiles/ ", "/srv/clones"),
        at("/srv/clones/my.dotfiles")
    );
    assert_eq!(dir("/srv/git/dotfiles.git", "~"), at("/home/dev/dotfiles"));
    // No dotfiles repo: no checkout.
    assert_eq!(dir("  ", "~/git"), None);
    // A name that would leave the repos dir is none.
    for source in [
        "git@git.example.com:you/..",
        "https://git.example.com/~you",
        ".",
    ] {
        let refused = dir(source, "~/git").unwrap().unwrap_err();
        assert!(refused.contains("m8r can't tell the name"), "{refused}");
    }
}

#[tokio::test]
#[serial]
async fn an_update_is_due_when_a_time_of_the_file_has_come_since_the_last_one() {
    let boot = boot_test::<App>().await.unwrap();
    let mut record = record::Model::get(&boot.app_context.db).await.unwrap();
    let at = |time: &str| -> Zoned { format!("{time}[UTC]").parse().unwrap() };
    let file = |when: &str| File {
        update_when: text(when),
        ..File::default()
    };
    let daily = file("every day at 04:00");

    // No time in the file: only a person updates.
    assert!(!dotfiles::due(
        &File::default(),
        &record,
        &at("2026-12-29T04:00:00")
    ));
    // Never updated: the first tick does it.
    assert!(dotfiles::due(&daily, &record, &at("2026-12-29T03:00:00")));

    record.tools_updated_at = Some("2026-12-28T05:00:00+00:00".parse().unwrap());
    assert!(!dotfiles::due(&daily, &record, &at("2026-12-28T05:01:00")));
    assert!(!dotfiles::due(&daily, &record, &at("2026-12-29T03:59:00")));
    assert!(dotfiles::due(&daily, &record, &at("2026-12-29T04:00:00")));
    // A time that m8r missed while it was down still counts.
    assert!(dotfiles::due(&daily, &record, &at("2026-12-29T11:30:00")));
    assert!(dotfiles::due(&daily, &record, &at("2027-01-05T00:00:00")));
    // A person updated after today's time, so the next one is tomorrow's.
    record.tools_updated_at = Some("2026-12-29T04:20:00+00:00".parse().unwrap());
    assert!(!dotfiles::due(&daily, &record, &at("2026-12-29T23:59:00")));
    assert!(dotfiles::due(&daily, &record, &at("2026-12-30T04:00:00")));

    assert!(dotfiles::due(
        &file("0 * * * *"),
        &record,
        &at("2026-12-29T05:00:00")
    ));
    assert!(!dotfiles::due(
        &file("0 * * * *"),
        &record,
        &at("2026-12-29T04:59:00")
    ));

    // With more than one time, the one that comes first counts, whatever its line.
    for both in [
        "every day at 04:00\n0 16 * * *",
        "0 16 * * *\nevery day at 04:00",
    ] {
        let both = file(both);
        assert!(!dotfiles::due(&both, &record, &at("2026-12-29T15:59:00")));
        assert!(dotfiles::due(&both, &record, &at("2026-12-29T16:00:00")));
    }
}

#[tokio::test]
#[serial]
async fn the_first_update_clones_the_dotfiles_and_installs_what_they_declare() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-first");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    // `beta` is installed already, and `gamma` too, which has no `update`. `delta` has only
    // a `version`, which fails.
    fs::write(marks.join("beta"), "").unwrap();
    fs::write(marks.join("gamma"), "").unwrap();
    let at = marks.display();
    let file = format!(
        "install = \"./install\"\n\n{}{}\
         [[tools]]\nname = \"gamma\"\ninstall = \"echo install >> {at}/gamma.log\"\n\
         version = \"test -e {at}/gamma && echo; echo 'gamma v7' >&2\"\n\n\
         [[tools]]\nname = \"delta\"\nversion = \"delta --version\"\n",
        tool(&marks, "alpha"),
        tool(&marks, "beta"),
    );
    let install = format!(
        "#!/bin/sh\necho \"installed in $(pwd)\" | tee -a {at}/install.log\n\
         echo \"prompt: $GIT_TERMINAL_PROMPT\" > {at}/env\n"
    );
    origin.commit(&[("m8r.toml", &file), ("install", &install)]);
    let repos_dir = sandbox.path("git");
    settle(db, &origin.bare.to_string_lossy(), &repos_dir).await;
    let account = account(&sandbox, &boot.app_context, true);
    assert_eq!(record::Model::get(db).await.unwrap().tools_updated_at, None);

    let before = Utc::now();
    let outcome = update(db, &account).await;

    assert_eq!(outcome, Outcome::default());
    // The checkout is the repo's name in the repos dir, and `install` ran in it.
    let checkout = repos_dir.join("dotfiles");
    assert!(checkout.join(".git").is_dir());
    assert_eq!(
        read(&sandbox, "marks/install.log"),
        format!("installed in {}\n", checkout.display())
    );
    // Nobody is there, so git asks nobody for a password.
    assert_eq!(read(&sandbox, "marks/env"), "prompt: 0\n");
    // A tool that isn't installed gets its `install`, one that is gets its `update`, and
    // one that has no `update` gets its `install` again.
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\n");
    assert_eq!(read(&sandbox, "marks/beta.log"), "update\n");
    assert_eq!(read(&sandbox, "marks/gamma.log"), "install\n");

    // m8r asked each tool again after that, and kept what it said.
    assert_eq!(names(db).await, ["alpha", "beta", "delta", "gamma"]);
    let alpha = row(db, "alpha").await;
    assert_eq!(alpha.version, "alpha 1.2.3");
    assert_eq!(alpha.installed, Some(true));
    assert_eq!(alpha.signed_in, Some(false));
    assert_eq!(alpha.error, "");
    assert!(alpha.checked_at.unwrap() >= before);
    // A version on stderr counts, when stdout says nothing.
    let gamma = row(db, "gamma").await;
    assert_eq!(
        (gamma.version.as_str(), gamma.installed),
        ("gamma v7", Some(true))
    );
    // No `status`: m8r doesn't know, and says nothing.
    assert_eq!((gamma.status.as_str(), gamma.signed_in), ("", None));
    // One that isn't installed has no login to ask about.
    let delta = row(db, "delta").await;
    assert_eq!((delta.version.as_str(), delta.installed), ("", Some(false)));
    assert_eq!(delta.signed_in, None);

    // What's wrong with a tool is its error.
    let signed_out = "It's signed out: its status command fails.".to_string();
    assert_eq!(
        open(db).await,
        [
            ("tool alpha".to_string(), signed_out.clone()),
            ("tool beta".to_string(), signed_out),
            (
                "tool delta".to_string(),
                "It isn't installed: its version command fails.".to_string()
            ),
        ]
    );
    let updated_at = record::Model::get(db).await.unwrap().tools_updated_at;
    assert!(updated_at.unwrap() >= before);

    // The page shows what the update did: each command, and what it printed.
    let state = dotfiles::State::of(&record::Model::get(db).await.unwrap(), &account).await;
    let state = state.unwrap();
    assert!(state.cloned);
    assert!(
        state.commit.contains("Change the dotfiles"),
        "{}",
        state.commit
    );
    assert_eq!(state.file.unwrap().tools.len(), 4);
    // Nobody was there, so the commands printed to this file, and to no terminal.
    assert!(!state.in_terminal);
    let output = state.output;
    let lines: Vec<&str> = output.lines().collect();
    let place = |line: &str| {
        let found = lines.iter().position(|said| said.contains(line));
        found.unwrap_or_else(|| panic!("no {line} in {output}"))
    };
    assert!(lines[0].starts_with("Update of the tools, 20"), "{output}");
    let steps = [
        "$ git clone -- ",
        "$ ./install",
        &format!("installed in {}", checkout.display()),
        "alpha: install",
        "beta: update",
        "gamma: install",
        "The update ended.",
    ];
    let places: Vec<usize> = steps.iter().map(|step| place(step)).collect();
    assert!(places.is_sorted(), "{output}");
    assert!(!output.contains("delta:"), "{output}");
}

#[tokio::test]
#[serial]
async fn the_files_repos_dir_wins_and_the_fresh_checkout_moves_there_before_install() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-repos-dir");
    let origin = Origin::new(&sandbox);
    let (first, wanted) = (sandbox.path("git"), sandbox.path("src/clones"));
    let file = format!(
        "repos_dir = \"{}\"\ninstall = \"pwd > {}\"\n",
        wanted.display(),
        sandbox.path("installed-in").display()
    );
    origin.commit(&[("m8r.toml", &file)]);
    let source = origin.bare.to_string_lossy().into_owned();
    settle(db, &source, &first).await;
    let account = account(&sandbox, &boot.app_context, true);

    assert_eq!(update(db, &account).await, Outcome::default());

    // The record takes the file's value, and the checkout is in that place.
    let record = record::Model::get(db).await.unwrap();
    assert_eq!(record.repos_dir, wanted.to_string_lossy());
    assert!(wanted.join("dotfiles/.git").is_dir());
    assert!(!first.join("dotfiles").exists());
    assert_eq!(
        read(&sandbox, "installed-in").trim(),
        wanted.join("dotfiles").to_string_lossy()
    );
    let output = read(&sandbox, "data/update.out");
    assert!(output.contains("The repos are in "), "{output}");
    assert_eq!(open(db).await, []);

    // While the file says where the repos are, the record takes no other place.
    assert_eq!(
        dotfiles::repos_dir(&record, &account.settings.shell, &account.home).await,
        Some(record.repos_dir.clone())
    );
    let managed = Managed {
        username: "dev".to_string(),
        home: account.home.clone(),
        shell: account.settings.shell.clone(),
        data: account.settings.data.clone(),
        url: account.settings.url.clone(),
    };
    let change = |repos_dir: &Path| record::Changes {
        repos_dir: Some(repos_dir.to_string_lossy().into_owned()),
        ..record::Changes::default()
    };
    let refused = record::Model::change(db, Some(&managed), change(&first)).await;
    let refused = refused.unwrap().unwrap_err();
    assert!(refused.starts_with("The dotfiles repo's m8r.toml says that the repos are in "));
    assert!(
        refused.ends_with("Change the repos dir there."),
        "{refused}"
    );
    assert_eq!(
        record::Model::get(db).await.unwrap().repos_dir,
        record.repos_dir
    );
    // The same value is no change, and where m8r manages no account the file wins nothing.
    let same = record::Model::change(db, Some(&managed), change(&wanted)).await;
    assert!(same.unwrap().is_ok());
    let unmanaged = record::Model::change(db, None, change(&first)).await;
    assert!(unmanaged.unwrap().is_ok());

    // The record says the first place again, so the next update clones there. The file
    // still wins, but the place that it names has the old checkout, and nothing moves over
    // that.
    let before = Utc::now();
    let outcome = update(db, &account).await;
    assert_eq!(outcome.problems.len(), 1, "{outcome:?}");
    let why = message(db, errors::DOTFILES).await;
    assert!(
        why.contains("is there already, so the checkout can't move there"),
        "{why}"
    );
    // The update ended, so it counts: the next one comes at its time, and not at each tick.
    let record = record::Model::get(db).await.unwrap();
    assert!(record.tools_updated_at.unwrap() >= before);
    assert!(first.join("dotfiles/.git").is_dir());
    assert!(wanted.join("dotfiles/.git").is_dir());
    assert_eq!(
        record::Model::get(db).await.unwrap().repos_dir,
        first.to_string_lossy()
    );
    // With the place free, the update moves the checkout, and the error is over.
    fs::remove_dir_all(wanted.join("dotfiles")).unwrap();
    assert_eq!(update(db, &account).await, Outcome::default());
    assert!(wanted.join("dotfiles/.git").is_dir());
    assert!(!first.join("dotfiles").exists());
    assert_eq!(
        record::Model::get(db).await.unwrap().repos_dir,
        wanted.to_string_lossy()
    );
    assert_eq!(open(db).await, []);

    // The record names that place in another way: by a link to it. The checkout is there
    // already, so nothing moves, and the record takes the file's value.
    let link = sandbox.path("link");
    std::os::unix::fs::symlink(&wanted, &link).unwrap();
    let linked = record::Model::change(db, None, change(&link)).await;
    assert!(linked.unwrap().is_ok());
    assert_eq!(update(db, &account).await, Outcome::default());
    assert!(wanted.join("dotfiles/.git").is_dir());
    assert_eq!(
        record::Model::get(db).await.unwrap().repos_dir,
        wanted.to_string_lossy()
    );
    assert_eq!(open(db).await, []);
}

#[tokio::test]
#[serial]
async fn a_second_update_only_pulls_and_follows_the_tools_that_come_and_go() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-second");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    let file = format!("{}{}", tool(&marks, "alpha"), tool(&marks, "beta"));
    origin.commit(&[("m8r.toml", &file)]);
    let repos_dir = sandbox.path("git");
    settle(db, &origin.bare.to_string_lossy(), &repos_dir).await;
    let account = account(&sandbox, &boot.app_context, true);
    assert_eq!(update(db, &account).await, Outcome::default());
    assert_eq!(names(db).await, ["alpha", "beta"]);
    // Both are signed out, so both have an error.
    assert_eq!(open(db).await.len(), 2);
    let checkout = repos_dir.join("dotfiles");
    // A file of the checkout that git doesn't know: a new clone would lose it.
    fs::write(checkout.join("kept"), "still here").unwrap();

    // `beta` leaves the file, and `epsilon` comes.
    let file = format!("{}{}", tool(&marks, "alpha"), tool(&marks, "epsilon"));
    origin.commit(&[("m8r.toml", &file), ("new", "from the second commit")]);
    assert_eq!(update(db, &account).await, Outcome::default());

    let output = read(&sandbox, "data/update.out");
    assert!(output.contains("pull --ff-only"), "{output}");
    assert!(!output.contains("git clone"), "{output}");
    assert_eq!(
        fs::read_to_string(checkout.join("kept")).unwrap(),
        "still here"
    );
    assert_eq!(
        fs::read_to_string(checkout.join("new")).unwrap(),
        "from the second commit"
    );
    // A tool that left the file left the table, and its error is over.
    assert_eq!(names(db).await, ["alpha", "epsilon"]);
    let subjects: Vec<String> = open(db)
        .await
        .into_iter()
        .map(|(subject, _)| subject)
        .collect();
    assert_eq!(subjects, ["tool alpha", "tool epsilon"]);
    // Installed the first time, updated the second.
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");
    assert_eq!(read(&sandbox, "marks/beta.log"), "install\n");
    assert_eq!(read(&sandbox, "marks/epsilon.log"), "install\n");

    // The file goes. That's an error, and no file that declares nothing: the tools stay as
    // they were, and nothing runs.
    origin.git(&origin.work, &["rm", "--quiet", "m8r.toml"]);
    origin.git(&origin.work, &["commit", "--quiet", "-m", "Lose the file"]);
    origin.git(&origin.work, &["push", "--quiet", "origin", "main"]);
    let outcome = update(db, &account).await;
    assert_eq!(outcome.problems.len(), 1, "{outcome:?}");
    let why = message(db, errors::FILE).await;
    assert!(
        why.starts_with("The dotfiles repo has no m8r.toml: "),
        "{why}"
    );
    assert!(
        why.ends_with(
            "m8r updates nothing by itself until it can use the file: push the fix, and \
             choose Update now on the Tools page."
        ),
        "{why}"
    );
    assert_eq!(names(db).await, ["alpha", "epsilon"]);
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");
    // A look says the same, and nothing reads a file's values where there's none.
    dotfiles::look(db, &account, true).await.unwrap();
    assert_eq!(message(db, errors::FILE).await, why);
    let record = record::Model::get(db).await.unwrap();
    let (shell, home) = (&account.settings.shell, &account.home);
    assert_eq!(dotfiles::file(&record, shell, home).await, None);

    // A file that's there and declares nothing is another thing: m8r keeps no tool.
    origin.commit(&[("m8r.toml", "# Nothing to install.\n")]);
    assert_eq!(update(db, &account).await, Outcome::default());
    assert_eq!(names(db).await, Vec::<String>::new());
    assert_eq!(open(db).await, []);
}

#[tokio::test]
#[serial]
async fn a_step_that_fails_is_an_error_and_the_others_still_run() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-failing");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    let at = marks.display();
    // `broken` can't be installed, as a tool that has no build for this machine. It's the
    // first of the tools.
    let broken = format!(
        "[[tools]]\nname = \"broken\"\n\
         install = \"echo 'no build for this machine' >&2; exit 4\"\n\
         version = \"test -e {at}/broken\"\n\n"
    );
    let file = format!(
        "install = \"./install\"\n\n{broken}{}",
        tool(&marks, "alpha")
    );
    let install = "#!/bin/sh\necho 'no such directory: src' >&2\nexit 3\n";
    origin.commit(&[("m8r.toml", &file), ("install", install)]);
    settle(db, &origin.bare.to_string_lossy(), &sandbox.path("git")).await;
    let account = account(&sandbox, &boot.app_context, true);
    fs::write(marks.join("alpha.signed"), "").unwrap();

    let outcome = update(db, &account).await;

    // Both failures are in the outcome, and the tool after them was installed all the same.
    assert_eq!(outcome.problems.len(), 2, "{outcome:?}");
    assert!(!outcome.stopped);
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\n");
    assert_eq!(row(db, "alpha").await.installed, Some(true));
    let install_failed = "The install command of the dotfiles repo failed at the last update \
                          of the tools: it exited with status 3: no such directory: src.";
    let tool_failed = "Its install command failed at the last update of the tools: it exited \
                       with status 4: no build for this machine. It isn't installed: its \
                       version command fails.";
    assert_eq!(
        open(db).await,
        [
            ("install".to_string(), install_failed.to_string()),
            ("tool broken".to_string(), tool_failed.to_string()),
        ]
    );
    assert!(row(db, "broken")
        .await
        .error
        .starts_with("Its install command failed"));
    // An update that ended is an update, whatever failed in it.
    assert!(record::Model::get(db)
        .await
        .unwrap()
        .tools_updated_at
        .is_some());
    let output = read(&sandbox, "data/update.out");
    assert!(
        output.contains("Failed: it exited with status 4."),
        "{output}"
    );
    assert!(
        output.contains("The update ended. What failed: 2."),
        "{output}"
    );

    // The dotfiles are put right, and each error clears itself at the next update.
    let fixed = format!(
        "install = \"./install\"\n\n{}{}",
        tool(&marks, "broken"),
        tool(&marks, "alpha")
    );
    origin.commit(&[("m8r.toml", &fixed), ("install", "#!/bin/sh\ntrue\n")]);
    fs::write(marks.join("broken.signed"), "").unwrap();
    assert_eq!(update(db, &account).await, Outcome::default());
    assert_eq!(open(db).await, []);
    assert_eq!(row(db, "broken").await.error, "");

    // A file that m8r can't use stops the update before it runs anything, and says why.
    origin.commit(&[("m8r.toml", "instal = \"./install\"\n")]);
    let outcome = update(db, &account).await;
    assert_eq!(outcome.problems.len(), 1);
    let why = message(db, errors::FILE).await;
    assert!(why.starts_with("Line 1: unknown field `instal`"), "{why}");
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");
    // The tools are as they were.
    assert_eq!(names(db).await, ["alpha", "broken"]);
    origin.commit(&[("m8r.toml", &fixed)]);
    assert_eq!(update(db, &account).await, Outcome::default());
    assert_eq!(open(db).await, []);
}

#[tokio::test]
#[serial]
async fn a_checkout_with_changes_of_its_own_is_an_error_and_is_never_forced() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-local-changes");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    let file = tool(&marks, "alpha");
    origin.commit(&[("m8r.toml", &file), ("profile", "one\n")]);
    let repos_dir = sandbox.path("git");
    settle(db, &origin.bare.to_string_lossy(), &repos_dir).await;
    let account = account(&sandbox, &boot.app_context, true);
    fs::write(marks.join("alpha.signed"), "").unwrap();
    assert_eq!(update(db, &account).await, Outcome::default());

    // Someone changed a file in the checkout, and the repo changed the same file.
    let checkout = repos_dir.join("dotfiles");
    fs::write(checkout.join("profile"), "mine\n").unwrap();
    origin.commit(&[("profile", "two\n")]);
    let outcome = update(db, &account).await;

    assert_eq!(outcome.problems.len(), 1, "{outcome:?}");
    let why = message(db, errors::DOTFILES).await;
    assert!(
        why.starts_with("m8r couldn't pull the dotfiles repo: "),
        "{why}"
    );
    assert!(why.contains("it exited with status 1"), "{why}");
    assert!(why.contains("profile"), "{why}");
    let went_on = format!(
        "The checkout is {}. The update went on with what's there.",
        checkout.display()
    );
    assert!(why.ends_with(&went_on), "{why}");
    // The change is still there, and the tools were updated all the same.
    assert_eq!(
        fs::read_to_string(checkout.join("profile")).unwrap(),
        "mine\n"
    );
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");

    // The checkout is put right, and the error clears itself.
    origin.git(&checkout, &["checkout", "--quiet", "profile"]);
    assert_eq!(update(db, &account).await, Outcome::default());
    assert_eq!(
        fs::read_to_string(checkout.join("profile")).unwrap(),
        "two\n"
    );
    assert_eq!(open(db).await, []);

    // git pulls beside a change to another file, and says nothing. m8r does: the change
    // is an error, it stays, and what the repo got is pulled.
    // The error ends with what puts the checkout right, and with what clears it then.
    let uncommitted = format!(
        "The checkout of the dotfiles repo has changes that aren't committed, and m8r pulls \
         over nothing. {went_on} Commit and push the changes, or take them back. Then choose \
         Update now on the Tools page."
    );
    fs::write(checkout.join("profile"), "mine\n").unwrap();
    origin.commit(&[("other", "pulled\n")]);
    let outcome = update(db, &account).await;
    assert_eq!(outcome.problems, std::slice::from_ref(&uncommitted));
    assert_eq!(message(db, errors::DOTFILES).await, uncommitted);
    assert_eq!(
        fs::read_to_string(checkout.join("profile")).unwrap(),
        "mine\n"
    );
    assert_eq!(
        fs::read_to_string(checkout.join("other")).unwrap(),
        "pulled\n"
    );
    // The same when the repo got nothing since. A look leaves what an update said.
    assert_eq!(
        update(db, &account).await.problems,
        std::slice::from_ref(&uncommitted)
    );
    dotfiles::look(db, &account, true).await.unwrap();
    assert_eq!(message(db, errors::DOTFILES).await, uncommitted);
    let output = read(&sandbox, "data/update.out");
    assert!(output.contains(&uncommitted), "{output}");
    // A file that git doesn't know is no change.
    origin.git(&checkout, &["checkout", "--quiet", "profile"]);
    fs::write(checkout.join("kept"), "still here").unwrap();
    assert_eq!(update(db, &account).await, Outcome::default());

    // A commit that the origin doesn't have: git says that all is up to date.
    fs::write(checkout.join("profile"), "mine\n").unwrap();
    origin.git(&checkout, &["commit", "--quiet", "-am", "Change it here"]);
    let outcome = update(db, &account).await;
    let unpushed = format!(
        "The checkout of the dotfiles repo has commits that its origin doesn't have. \
         {went_on} Push the commits, or take them back. Then choose Update now on the Tools \
         page."
    );
    assert_eq!(outcome.problems, std::slice::from_ref(&unpushed));
    assert_eq!(message(db, errors::DOTFILES).await, unpushed);
    assert_eq!(
        fs::read_to_string(checkout.join("profile")).unwrap(),
        "mine\n"
    );
    // The tools were updated each time, whatever the checkout had.
    assert_eq!(
        read(&sandbox, "marks/alpha.log"),
        "install\nupdate\nupdate\nupdate\nupdate\nupdate\nupdate\n"
    );
    // The commit is taken back, and the error clears itself.
    origin.git(&checkout, &["reset", "--quiet", "--hard", "origin/main"]);
    assert_eq!(update(db, &account).await, Outcome::default());
    assert_eq!(open(db).await, []);

    // git can fail to say how the checkout is. That's an error too: m8r can't say then
    // that the checkout is as its origin.
    for (command, what) in [
        ("diff", "changes that aren't committed"),
        ("merge-base", "commits that its origin doesn't have"),
    ] {
        sandbox.tool(
            "git",
            &format!("[ \"$3\" = {command} ] && exit 128\nexec /usr/bin/git \"$@\""),
        );
        let unseen = format!(
            "m8r couldn't see whether the checkout of the dotfiles repo has {what}: git gave \
             no answer. {went_on}"
        );
        let outcome = update(db, &account).await;
        assert_eq!(outcome.problems, std::slice::from_ref(&unseen));
        assert_eq!(message(db, errors::DOTFILES).await, unseen);
    }
    sandbox.remove_tool("git");
    assert_eq!(update(db, &account).await, Outcome::default());
    assert_eq!(open(db).await, []);

    // A repo that can't be cloned is an error too, with what git said.
    let gone = sandbox.path("origin/gone.git");
    settle(db, &gone.to_string_lossy(), &repos_dir).await;
    let outcome = update(db, &account).await;
    assert_eq!(outcome.problems.len(), 1, "{outcome:?}");
    let why = message(db, errors::DOTFILES).await;
    assert!(
        why.starts_with("m8r couldn't clone the dotfiles repo "),
        "{why}"
    );
    assert!(why.contains("gone.git"), "{why}");
    assert!(!repos_dir.join("gone").exists());
}

#[tokio::test]
#[serial]
async fn m8r_updates_only_where_it_manages_the_account_and_one_update_at_a_time() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-refusals");
    let origin = Origin::new(&sandbox);
    origin.commit(&[("m8r.toml", "install = \"touch installed\"\n")]);
    let repos_dir = sandbox.path("git");
    let managed = account(&sandbox, &boot.app_context, true);
    let start = |account: Account| async move {
        let updated = dotfiles::update(db, &account, alone()).await;
        updated.unwrap().unwrap_err()
    };

    // No dotfiles repo: nothing to update.
    assert_eq!(
        start(managed.clone()).await,
        "The settings name no dotfiles repo, so there's nothing to update."
    );
    settle(db, &origin.bare.to_string_lossy(), &repos_dir).await;

    // The account isn't m8r's: it clones nothing and runs nothing.
    let unmanaged = account(&sandbox, &boot.app_context, false);
    let why = start(unmanaged).await;
    assert!(why.starts_with("m8r updates the tools only where it manages its account"));
    assert!(!repos_dir.exists());
    assert!(!sandbox.path("data/update.out").exists());

    // Another update has the lock.
    fs::create_dir_all(&managed.settings.data).unwrap();
    let lock = fs::File::create(managed.settings.update_lock_file()).unwrap();
    lock.try_lock().unwrap();
    assert_eq!(
        start(managed.clone()).await,
        "An update of the tools, or a command of one tool, is in progress. Wait for it to end."
    );
    assert!(!repos_dir.exists());
    assert!(dotfiles::updating(&managed.settings));
    drop(lock);
    assert!(!dotfiles::updating(&managed.settings));
    // A look shares the lock: while one looks, another doesn't take it for an update. A
    // restart and the host ask with such a look, and so does each tick.
    let look = fs::File::open(managed.settings.update_lock_file()).unwrap();
    look.lock_shared().unwrap();
    assert!(!dotfiles::updating(&managed.settings));
    drop(look);
    assert_eq!(update(db, &managed).await, Outcome::default());
    assert!(repos_dir.join("dotfiles/installed").exists());
}

#[tokio::test]
#[serial]
async fn a_look_keeps_the_tools_and_their_errors_as_they_are_now() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-look");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    origin.commit(&[("m8r.toml", &tool(&marks, "alpha"))]);
    let repos_dir = sandbox.path("git");
    let source = origin.bare.to_string_lossy().into_owned();
    let unmanaged = account(&sandbox, &boot.app_context, false);
    let managed = account(&sandbox, &boot.app_context, true);

    // With no dotfiles repo, a look says nothing.
    dotfiles::look(db, &unmanaged, false).await.unwrap();
    dotfiles::look(db, &managed, false).await.unwrap();
    assert_eq!((open(db).await, names(db).await), (vec![], vec![]));

    // Not cloned. Where the account is m8r's, that's an error, which says what to do.
    settle(db, &source, &repos_dir).await;
    dotfiles::look(db, &unmanaged, false).await.unwrap();
    assert_eq!(open(db).await, []);
    dotfiles::look(db, &managed, false).await.unwrap();
    let not_cloned =
        format!("The dotfiles repo {source} isn't cloned. Open Tools, and choose Update now.");
    assert_eq!(open(db).await, [("dotfiles".to_string(), not_cloned)]);
    assert!(!repos_dir.exists());
    // Where it isn't, m8r has nothing to say of the clone.
    dotfiles::look(db, &unmanaged, false).await.unwrap();
    assert_eq!(open(db).await, []);

    // The error is about the repo that the settings name now.
    let other = sandbox.path("origin/other.git");
    let other = other.to_string_lossy().into_owned();
    settle(db, &other, &repos_dir).await;
    dotfiles::look(db, &managed, false).await.unwrap();
    let said = message(db, errors::DOTFILES).await;
    assert!(
        said.starts_with(&format!("The dotfiles repo {other} isn't cloned.")),
        "{said}"
    );
    // An update that can't clone it says why, and a look keeps that for as long as it's
    // true of this repo.
    assert_eq!(update(db, &managed).await.problems.len(), 1);
    let why = message(db, errors::DOTFILES).await;
    assert!(
        why.starts_with(&format!("m8r couldn't clone the dotfiles repo {other}: ")),
        "{why}"
    );
    dotfiles::look(db, &managed, false).await.unwrap();
    assert_eq!(message(db, errors::DOTFILES).await, why);
    settle(db, &source, &repos_dir).await;
    dotfiles::look(db, &managed, false).await.unwrap();
    let said = message(db, errors::DOTFILES).await;
    assert!(
        said.starts_with(&format!("The dotfiles repo {source} isn't cloned.")),
        "{said}"
    );
    // An address that gives the checkout no name is an error, until the address is right.
    settle(db, "git@git.example.com:..", &repos_dir).await;
    dotfiles::look(db, &managed, false).await.unwrap();
    let said = message(db, errors::DOTFILES).await;
    assert!(
        said.ends_with("m8r can't tell the name of git@git.example.com:..."),
        "{said}"
    );
    settle(db, &source, &repos_dir).await;

    // The developer cloned it. m8r reads its file, and asks each tool how it is.
    dotfiles::look(db, &managed, false).await.unwrap();
    fs::create_dir_all(&repos_dir).unwrap();
    let checkout = repos_dir.join("dotfiles");
    origin.git(&repos_dir, &["clone", "--quiet", &source, "dotfiles"]);
    for account in [&managed, &unmanaged] {
        dotfiles::look(db, account, false).await.unwrap();
        let not_installed = "It isn't installed: its version command fails.".to_string();
        assert_eq!(open(db).await, [("tool alpha".to_string(), not_installed)]);
    }
    // A look installs nothing.
    assert_eq!(read(&sandbox, "marks/alpha.log"), "");
    let asked = row(db, "alpha").await.checked_at.unwrap();

    // The tool is installed by hand. A look asks again only after a while, unless it's
    // told to ask now.
    fs::write(marks.join("alpha"), "").unwrap();
    dotfiles::look(db, &unmanaged, false).await.unwrap();
    assert_eq!(row(db, "alpha").await.checked_at.unwrap(), asked);
    assert_eq!(row(db, "alpha").await.installed, Some(false));
    dotfiles::look(db, &unmanaged, true).await.unwrap();
    let alpha = row(db, "alpha").await;
    assert!(alpha.checked_at.unwrap() > asked);
    assert_eq!(
        (alpha.version.as_str(), alpha.installed),
        ("alpha 1.2.3", Some(true))
    );
    assert_eq!(alpha.signed_in, Some(false));
    assert_eq!(alpha.status, "");
    let signed_out = "It's signed out: its status command fails.".to_string();
    assert_eq!(open(db).await, [("tool alpha".to_string(), signed_out)]);
    // An answer that's old is asked for again.
    let mut old = alpha.into_active_model();
    old.checked_at = Set(Some((Utc::now() - Duration::minutes(11)).into()));
    old.update(db).await.unwrap();
    fs::write(marks.join("alpha.signed"), "").unwrap();
    dotfiles::look(db, &unmanaged, false).await.unwrap();
    let alpha = row(db, "alpha").await;
    assert_eq!(
        (alpha.status.as_str(), alpha.signed_in),
        ("Signed in as dev", Some(true))
    );
    assert_eq!(open(db).await, []);

    // A file that m8r can't use is an error, and the tools stay as they were.
    fs::write(checkout.join("m8r.toml"), "[[tools]]\n").unwrap();
    dotfiles::look(db, &unmanaged, false).await.unwrap();
    let no_name = "Tool 1 has no name, and each tool needs one. Put the file right in the \
                   checkout."
        .to_string();
    assert_eq!(open(db).await, [("m8r.toml".to_string(), no_name)]);
    assert_eq!(names(db).await, ["alpha"]);
    // So is a checkout with no file. Where the account is m8r's, the error says how a fix
    // gets there.
    fs::remove_file(checkout.join("m8r.toml")).unwrap();
    dotfiles::look(db, &managed, false).await.unwrap();
    let no_file = message(db, errors::FILE).await;
    assert!(
        no_file.starts_with("The dotfiles repo has no m8r.toml: "),
        "{no_file}"
    );
    assert!(no_file.ends_with("choose Update now on the Tools page."));
    assert_eq!(names(db).await, ["alpha"]);
    // While an update is in progress, a look leaves all of it alone.
    let lock = fs::File::create(unmanaged.settings.update_lock_file()).unwrap();
    lock.try_lock().unwrap();
    fs::write(checkout.join("m8r.toml"), "").unwrap();
    dotfiles::look(db, &unmanaged, true).await.unwrap();
    assert_eq!(open(db).await.len(), 1);
    drop(lock);
    dotfiles::look(db, &unmanaged, false).await.unwrap();
    assert_eq!((open(db).await, names(db).await), (vec![], vec![]));

    // A person ran a tool's command in a terminal: m8r keeps how it ended, and asks.
    origin.git(&checkout, &["checkout", "--quiet", "m8r.toml"]);
    fs::remove_file(marks.join("alpha")).unwrap();
    dotfiles::look(db, &unmanaged, false).await.unwrap();
    let ran = |command, exit_status| dotfiles::ran(db, &managed, "alpha", command, exit_status);
    ran(Command::Install, Some(2)).await.unwrap();
    let why = message(db, "tool alpha").await;
    assert_eq!(
        why,
        "Its install command failed when someone ran it: it exited with status 2. It isn't \
         installed: its version command fails."
    );
    // A sign-in that failed is no error of its own: the status says whether it's signed in.
    fs::write(marks.join("alpha"), "").unwrap();
    ran(Command::Login, Some(1)).await.unwrap();
    assert!(message(db, "tool alpha")
        .await
        .starts_with("Its install command failed"));
    ran(Command::Install, Some(0)).await.unwrap();
    assert_eq!(open(db).await, []);
    assert_eq!(row(db, "alpha").await.installed, Some(true));

    // The settings name no dotfiles repo any more: all of it is off.
    fs::remove_file(marks.join("alpha.signed")).unwrap();
    dotfiles::look(db, &managed, true).await.unwrap();
    assert_eq!(open(db).await.len(), 1);
    settle(db, "", &repos_dir).await;
    dotfiles::look(db, &managed, false).await.unwrap();
    assert_eq!((open(db).await, names(db).await), (vec![], vec![]));
}

#[tokio::test]
#[serial]
async fn m8r_runs_nothing_from_what_is_at_the_checkouts_place_and_isnt_the_checkout() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-something-else");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    fs::write(marks.join("alpha.signed"), "").unwrap();
    origin.commit(&[("m8r.toml", &tool(&marks, "alpha"))]);
    let repos_dir = sandbox.path("git");
    let source = origin.bare.to_string_lossy().into_owned();
    settle(db, &source, &repos_dir).await;
    let unmanaged = account(&sandbox, &boot.app_context, false);
    let account = account(&sandbox, &boot.app_context, true);
    let (shell, home) = (&account.settings.shell, &account.home);
    assert_eq!(update(db, &account).await, Outcome::default());
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\n");
    let checkout = repos_dir.join("dotfiles");
    let asked = row(db, "alpha").await.checked_at;

    // The settings name another repo, whose checkout has the same name. The clone that's
    // there isn't that repo's, so m8r pulls nothing there and runs nothing of its file.
    let other = sandbox.path("elsewhere/dotfiles.git");
    let other = other.to_string_lossy().into_owned();
    settle(db, &other, &repos_dir).await;
    let outcome = update(db, &account).await;
    let why = format!(
        "Something else is at the place of the dotfiles repo's checkout: {} is a clone of \
         {source}, and the settings name {other}. m8r reads nothing from it and runs nothing \
         there. Move it away, or name its repo in the settings.",
        checkout.display()
    );
    assert_eq!(outcome.problems, std::slice::from_ref(&why));
    assert_eq!(message(db, errors::DOTFILES).await, why);
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\n");
    let output = read(&sandbox, "data/update.out");
    assert!(!output.contains("$ "), "{output}");
    // A look says the same and asks no tool, here and where the account isn't m8r's.
    for account in [&account, &unmanaged] {
        dotfiles::look(db, account, true).await.unwrap();
        assert_eq!(message(db, errors::DOTFILES).await, why);
        assert_eq!(row(db, "alpha").await.checked_at, asked);
    }
    // Nothing reads the file, and the page gets the reason.
    let record = record::Model::get(db).await.unwrap();
    assert_eq!(dotfiles::file(&record, shell, home).await, None);
    let state = dotfiles::State::of(&record, &account).await.unwrap();
    assert_eq!((state.dir, state.cloned), (Err(why), false));
    assert_eq!(state.file, Ok(File::default()));

    // The settings name the clone's repo again, and a look takes the error back.
    settle(db, &source, &repos_dir).await;
    dotfiles::look(db, &account, true).await.unwrap();
    assert_eq!(open(db).await, []);
    assert!(row(db, "alpha").await.checked_at > asked);

    // A forge has an address for each protocol, and they're one repo.
    let set = |url: &str| origin.git(&checkout, &["remote", "set-url", "origin", url]);
    set("git@git.example.com:you/dotfiles.git");
    let there = |source: &str| {
        let checkout = Checkout {
            source: source.to_string(),
            dir: checkout.clone(),
        };
        async move { checkout.there(shell, home).await }
    };
    assert_eq!(
        there("https://git.example.com/you/dotfiles").await,
        Ok(true)
    );
    assert_eq!(
        there("ssh://git@git.example.com:2222/You/dotfiles.git/").await,
        Ok(true)
    );
    assert!(there("https://git.example.com/them/dotfiles")
        .await
        .is_err());
    // git reads an address with no scheme and no colon as a path of this machine, which
    // is no project on a forge.
    assert!(there("git.example.com/you/dotfiles").await.is_err());
    // An origin with two addresses: git pulls from the first one, and it gives the last one
    // when it's asked for the address. m8r takes the clone for neither repo.
    set("https://git.example.com/them/dotfiles");
    let ours = "https://git.example.com/you/dotfiles";
    origin.git(&checkout, &["config", "--add", "remote.origin.url", ours]);
    for source in [ours, "https://git.example.com/them/dotfiles"] {
        let why = there(source).await.unwrap_err();
        assert!(why.contains("has more than one address"), "{why}");
    }
    origin.git(
        &checkout,
        &["config", "--replace-all", "remote.origin.url", &source],
    );

    // A path of this machine is the repo of its directory, however the path is written:
    // from the home, as git reads it there, or without the `.git` that the directory has.
    assert_eq!(there("~/../origin/dotfiles.git").await, Ok(true));
    assert_eq!(there("../origin/dotfiles.git").await, Ok(true));
    let bare = source.strip_suffix(".git").unwrap();
    assert_eq!(there(bare).await, Ok(true));
    // Two directories are two repos, whatever their names share.
    fs::create_dir_all(bare).unwrap();
    assert!(there(bare).await.is_err());
    fs::remove_dir(bare).unwrap();
    // And a path is no address of another machine.
    assert!(there(&format!("ssh://localhost{source}")).await.is_err());
    // git reads a `file://` address as the path in it: the same directories, by the same
    // rule.
    assert_eq!(there(&format!("file://{source}")).await, Ok(true));
    set(&format!("file://{source}"));
    assert_eq!(there(&source).await, Ok(true));
    assert_eq!(there(&format!("file://{bare}")).await, Ok(true));
    fs::create_dir_all(bare).unwrap();
    assert!(there(&format!("file://{bare}")).await.is_err());
    fs::remove_dir(bare).unwrap();
    set(&source);

    // A directory that's no clone, with a file that says what to run.
    let plain = repos_dir.join("plain");
    fs::create_dir_all(&plain).unwrap();
    fs::write(plain.join("m8r.toml"), tool(&marks, "planted")).unwrap();
    let named = sandbox.path("origin/plain.git");
    let named = named.to_string_lossy().into_owned();
    settle(db, &named, &repos_dir).await;
    let outcome = update(db, &account).await;
    let why = format!(
        "Something else is at the place of the dotfiles repo's checkout: {} is no clone of a \
         repo. m8r reads nothing from it and runs nothing there. Move it away, or put the \
         clone of {named} there.",
        plain.display()
    );
    assert_eq!(outcome.problems, std::slice::from_ref(&why));
    assert_eq!(message(db, errors::DOTFILES).await, why);
    dotfiles::look(db, &account, true).await.unwrap();
    assert_eq!(message(db, errors::DOTFILES).await, why);
    assert!(!marks.join("planted.log").exists());
    assert!(!plain.join(".git").exists());
    // The tools are as they were.
    assert_eq!(names(db).await, ["alpha"]);

    // It's moved away: the repo isn't cloned, and a look says that.
    fs::remove_dir_all(&plain).unwrap();
    dotfiles::look(db, &account, false).await.unwrap();
    let said = message(db, errors::DOTFILES).await;
    assert!(
        said.ends_with("isn't cloned. Open Tools, and choose Update now."),
        "{said}"
    );
}

#[tokio::test]
#[serial]
async fn a_clone_of_the_dotfiles_repo_that_was_cut_off_is_no_checkout() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-cut-clone");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    let file = format!("install = \"touch {}/installed\"\n", marks.display());
    origin.commit(&[("m8r.toml", &file)]);
    let repos_dir = sandbox.path("git");
    let source = origin.bare.to_string_lossy().into_owned();
    settle(db, &source, &repos_dir).await;
    let account = account(&sandbox, &boot.app_context, true);
    let (checkout, part) = (
        repos_dir.join("dotfiles"),
        repos_dir.join("dotfiles.cloning"),
    );

    // Something kills git in its clone, as the machine does when it goes down. What git
    // made by then stays: a directory that says where it came from, and has no file yet.
    sandbox.tool(
        "git",
        "if [ \"$1\" = clone ]; then\n  for last; do :; done\n  \
         /usr/bin/git init --quiet \"$last\"\n  \
         /usr/bin/git -C \"$last\" remote add origin \"$3\"\n  kill -KILL $$\nfi\n\
         exec /usr/bin/git \"$@\"",
    );
    let outcome = update(db, &account).await;
    sandbox.remove_tool("git");
    assert_eq!(outcome.problems.len(), 1, "{outcome:?}");
    let failed = format!("m8r couldn't clone the dotfiles repo {source}: ");
    assert!(outcome.problems[0].starts_with(&failed), "{outcome:?}");
    // It's beside the checkout's place, where git clones to. The place has nothing, so a
    // look takes nothing for the checkout, and reads no file from half of one.
    assert!(part.join(".git").is_dir());
    assert!(!checkout.exists());
    dotfiles::look(db, &account, true).await.unwrap();
    let record = record::Model::get(db).await.unwrap();
    let state = dotfiles::State::of(&record, &account).await.unwrap();
    assert!(!state.cloned);

    // The next update clones nothing over it and removes nothing: it says what to remove.
    let outcome = update(db, &account).await;
    let left = format!(
        "{failed}{} is there, and a clone that was cut off left it. Remove it, and update \
         again (rm -rf -- '{}').",
        part.display(),
        part.display()
    );
    assert_eq!(outcome.problems, std::slice::from_ref(&left));
    assert_eq!(message(db, errors::DOTFILES).await, left);
    assert!(part.join(".git").is_dir());
    assert!(!checkout.exists());
    assert!(!marks.join("installed").exists());

    // Without it, the update clones, and the clone moves to its place when it's whole.
    fs::remove_dir_all(&part).unwrap();
    assert_eq!(update(db, &account).await, Outcome::default());
    assert!(checkout.join("m8r.toml").exists());
    assert!(!part.exists());
    assert!(marks.join("installed").exists());
    assert_eq!(open(db).await, []);

    // A dotfiles repo whose name is one of those is none that m8r clones.
    let odd = sandbox.path("origin/odd.cloning.git");
    let odd = odd.to_string_lossy().into_owned();
    settle(db, &odd, &repos_dir).await;
    let outcome = update(db, &account).await;
    let refused = format!(
        "m8r couldn't clone the dotfiles repo {odd}: its checkout would be {}, and m8r keeps \
         such a name for the clones that are in progress. Give the repo another name.",
        repos_dir.join("odd.cloning").display()
    );
    assert_eq!(outcome.problems, [refused]);
    assert!(!repos_dir.join("odd.cloning").exists());
}

#[tokio::test]
#[serial]
async fn an_update_with_nobody_there_starts_no_command_after_its_time() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-time");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    let at = marks.display();
    // Each command of the tool leaves a mark, its `version` too.
    let alpha = format!(
        "[[tools]]\nname = \"alpha\"\ninstall = \"echo install >> {at}/alpha.log\"\n\
         version = \"echo version >> {at}/alpha.log\"\n"
    );
    origin.commit(&[("m8r.toml", &alpha)]);
    settle(db, &origin.bare.to_string_lossy(), &sandbox.path("git")).await;
    let account = account(&sandbox, &boot.app_context, true);
    assert_eq!(update(db, &account).await, Outcome::default());
    let in_time = "version\ninstall\nversion\n";
    assert_eq!(read(&sandbox, "marks/alpha.log"), in_time);

    // The dotfiles' install command hangs, and takes all of the update's time.
    let hangs = format!("install = \"sleep 60\"\n\n{alpha}");
    origin.commit(&[("m8r.toml", &hangs)]);
    let limits = Limits {
        command: std::time::Duration::from_secs(120),
        update: std::time::Duration::from_secs(6),
    };
    let started = std::time::Instant::now();
    let updated = dotfiles::update(db, &account, within(limits)).await;
    let outcome = updated.unwrap().unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(40));
    assert!(!outcome.stopped);
    assert_eq!(outcome.problems.len(), 2, "{outcome:?}");
    let why = message(db, errors::INSTALL).await;
    assert!(why.contains("time limit"), "{why}");
    // The tool's turn came after the time. m8r started none of its commands: not the one
    // that asks its version, then or at the end. Its error says that m8r didn't get to it.
    assert_eq!(read(&sandbox, "marks/alpha.log"), in_time);
    let not_reached = "m8r didn't get to it at the last update of the tools, which passed \
                       its time limit of 1 minutes.";
    assert_eq!(row(db, "alpha").await.error, not_reached);
    assert_eq!(message(db, "tool alpha").await, not_reached);
    let output = read(&sandbox, "data/update.out");
    assert!(
        output.contains(&format!("alpha: {not_reached}")),
        "{output}"
    );
    // It ended, so it counts: the next one comes at its time.
    assert!(record::Model::get(db)
        .await
        .unwrap()
        .tools_updated_at
        .is_some());

    // The next update in its time puts all of it right.
    origin.commit(&[("m8r.toml", &alpha)]);
    assert_eq!(update(db, &account).await, Outcome::default());
    assert_eq!(open(db).await, []);
}

#[tokio::test]
#[serial]
async fn an_update_asks_no_tool_after_its_time() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-last-asks");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    let at = marks.display();
    // A tool's `version` answers at once the first time, and hangs after that. The `status`
    // of `alpha` leaves a mark, and `beta` has none.
    let version = |name: &str| {
        format!(
            "version = \"if test -e {at}/{name}; then sleep 60; fi; touch {at}/{name}; echo 1\"\n"
        )
    };
    let file = format!(
        "[[tools]]\nname = \"alpha\"\n{}status = \"echo status >> {at}/alpha.log\"\n\n\
         [[tools]]\nname = \"beta\"\n{}",
        version("alpha"),
        version("beta")
    );
    origin.commit(&[("m8r.toml", &file)]);
    settle(db, &origin.bare.to_string_lossy(), &sandbox.path("git")).await;
    let account = account(&sandbox, &boot.app_context, true);
    let limits = Limits {
        command: std::time::Duration::from_secs(120),
        update: std::time::Duration::from_secs(6),
    };
    let updated = dotfiles::update(db, &account, within(limits)).await;
    assert_eq!(updated.unwrap().unwrap(), Outcome::default());

    // The update's last look at the tools ended with the update's time, in each `version`.
    // The `status` after it never started. An answer that the time cut short is none, and
    // so is half an answer: the rows have nothing.
    assert!(marks.join("alpha").exists() && marks.join("beta").exists());
    assert!(!marks.join("alpha.log").exists());
    for name in ["alpha", "beta"] {
        let asked = row(db, name).await;
        assert_eq!(
            (asked.installed, asked.signed_in, asked.checked_at),
            (None, None, None),
            "{name}"
        );
    }

    // A look asks the tools in its own time.
    for name in ["alpha", "beta"] {
        fs::remove_file(marks.join(name)).unwrap();
    }
    dotfiles::look(db, &account, false).await.unwrap();
    let asked = row(db, "alpha").await;
    assert_eq!((asked.installed, asked.signed_in), (Some(true), Some(true)));
    assert_eq!(read(&sandbox, "marks/alpha.log"), "status\n");
    assert_eq!(row(db, "beta").await.installed, Some(true));
}

#[tokio::test]
#[serial]
async fn a_command_of_an_update_that_prints_too_much_ends_there() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-flood");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    let at = marks.display();
    // The `install` prints 20 MB, as a command does that asks its question again and again
    // with nobody there, and it would go on after that. The `version` of `loud` prints 2 MB.
    let flood = |bytes: u64| format!("head -c {bytes} /dev/zero | tr '\\\\0' x");
    let file = format!(
        "install = \"{}; sleep 30; touch {at}/went-on\"\n\n\
         [[tools]]\nname = \"loud\"\nversion = \"{}\"\n\n\
         [[tools]]\nname = \"quiet\"\nversion = \"echo 'quiet 1.0'\"\n",
        flood(20_000_000),
        flood(2_000_000)
    );
    origin.commit(&[("m8r.toml", &file)]);
    settle(db, &origin.bare.to_string_lossy(), &sandbox.path("git")).await;
    let account = account(&sandbox, &boot.app_context, true);
    let started = std::time::Instant::now();
    let outcome = update(db, &account).await;

    // m8r ended the `install` where it passed 16 MiB, and the error says why. The file of
    // the update's output keeps that much of the command, and no more.
    assert_eq!(outcome.problems.len(), 1, "{outcome:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    assert!(!marks.join("went-on").exists());
    let why = message(db, errors::INSTALL).await;
    assert!(why.contains(": it printed more than 16 MiB: xxx"), "{why}");
    let most = 16 * 1024 * 1024;
    let kept = fs::metadata(sandbox.path("data/update.out")).unwrap().len();
    assert!((most..most + 4096).contains(&kept), "{kept}");
    let output = read(&sandbox, "data/update.out");
    assert!(output.ends_with("The update ended. What failed: 1.\n"));

    // A `version` that prints more than m8r reads of an answer is none: m8r can't tell
    // whether the tool is installed, and keeps nothing of what it printed. The other tools
    // have their answers.
    let loud = row(db, "loud").await;
    assert_eq!((loud.installed, loud.version.as_str()), (None, ""));
    let quiet = row(db, "quiet").await;
    assert_eq!(
        (quiet.installed, quiet.version.as_str()),
        (Some(true), "quiet 1.0")
    );
    fs::remove_file(sandbox.path("data/update.out")).unwrap();
}

#[tokio::test]
#[serial]
async fn the_dotfiles_repo_can_be_a_path_from_the_accounts_home() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-home-path");
    let origin = Origin::new(&sandbox);
    origin.commit(&[("m8r.toml", "# Nothing to install.\n")]);
    // m8r quotes the address for the shell, which then reads no `~`, so m8r reads it.
    settle(db, "~/../origin/dotfiles.git", &sandbox.path("git")).await;
    let account = account(&sandbox, &boot.app_context, true);
    assert_eq!(update(db, &account).await, Outcome::default());
    assert!(sandbox.path("git/dotfiles/m8r.toml").exists());
    // The clone is that repo's, so the next update pulls there.
    origin.commit(&[("profile", "one\n")]);
    assert_eq!(update(db, &account).await, Outcome::default());
    assert!(sandbox.path("git/dotfiles/profile").exists());
    assert_eq!(open(db).await, []);
}

#[tokio::test]
#[serial]
async fn m8r_pulls_only_from_the_repo_that_the_settings_name() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-fork");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    fs::write(marks.join("alpha.signed"), "").unwrap();
    origin.commit(&[("m8r.toml", &tool(&marks, "alpha"))]);
    let repos_dir = sandbox.path("git");
    let source = origin.bare.to_string_lossy().into_owned();
    settle(db, &source, &repos_dir).await;
    let account = account(&sandbox, &boot.app_context, true);
    assert_eq!(update(db, &account).await, Outcome::default());
    let checkout = repos_dir.join("dotfiles");

    // Another repo has a commit that the settings' repo doesn't have: its file declares one
    // more tool. The checkout's branch follows that repo.
    let fork = sandbox.path("origin/fork.git");
    let fork = fork.to_string_lossy().into_owned();
    origin.git(
        &sandbox.path("origin"),
        &["clone", "--quiet", "--bare", &source, &fork],
    );
    let more = format!("{}{}", tool(&marks, "alpha"), tool(&marks, "beta"));
    fs::write(origin.work.join("m8r.toml"), &more).unwrap();
    origin.git(&origin.work, &["commit", "--quiet", "-am", "Add a tool"]);
    origin.git(&origin.work, &["push", "--quiet", &fork, "main"]);
    origin.git(&checkout, &["remote", "add", "fork", &fork]);
    origin.git(&checkout, &["fetch", "--quiet", "fork"]);
    origin.git(
        &checkout,
        &["branch", "--quiet", "--set-upstream-to=fork/main"],
    );

    // m8r looked at `origin`, and pulls from nothing else. git refuses, and that's the
    // error: the other repo's file isn't read, and nothing of it runs.
    let outcome = update(db, &account).await;
    assert_eq!(outcome.problems.len(), 1, "{outcome:?}");
    let why = message(db, errors::DOTFILES).await;
    assert!(
        why.starts_with("m8r couldn't pull the dotfiles repo: "),
        "{why}"
    );
    assert_eq!(names(db).await, ["alpha"]);
    assert!(!marks.join("beta.log").exists());
    let file = fs::read_to_string(checkout.join("m8r.toml")).unwrap();
    assert!(!file.contains("beta"), "{file}");
    // The update went on with what's there.
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");
}

#[tokio::test]
#[serial]
async fn an_update_ends_when_the_settings_name_another_repo_under_it() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-settings-change");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    let at = marks.display();
    let file = format!(
        "install = \"touch {at}/installed\"\n\n{}",
        tool(&marks, "alpha")
    );
    origin.commit(&[("m8r.toml", &file)]);
    let repos_dir = sandbox.path("git");
    settle(db, &origin.bare.to_string_lossy(), &repos_dir).await;
    let account = account(&sandbox, &boot.app_context, true);
    // git waits in its clone, as it does for a person's answer, until someone lets it.
    sandbox.tool(
        "git",
        &format!(
            "if [ \"$1\" = clone ]; then\n  touch {at}/cloning\n  \
             until test -e {at}/go; do sleep 0.1; done\nfi\nexec /usr/bin/git \"$@\""
        ),
    );

    // While it waits, the settings get another dotfiles repo.
    let other = sandbox.path("origin/other.git");
    let changes = async {
        while !marks.join("cloning").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        settle(db, &other.to_string_lossy(), &repos_dir).await;
        fs::write(marks.join("go"), "").unwrap();
    };
    let (updated, ()) = tokio::join!(dotfiles::update(db, &account, alone()), changes);
    sandbox.remove_tool("git");

    // The clone is of the repo that the update started with, and the file in it is that
    // repo's. The update ends before it reads the file: nothing of it runs, no tool is
    // declared, and the settings' repo has no update to its name.
    let outcome = updated.unwrap().unwrap();
    let why = "The dotfiles repo or the repos dir of the settings changed while an update of \
               the tools was in progress, so the update ended there. Update again.";
    assert_eq!(outcome.problems, [why]);
    assert!(repos_dir.join("dotfiles/m8r.toml").exists());
    assert!(!marks.join("installed").exists());
    assert!(names(db).await.is_empty());
    let record = record::Model::get(db).await.unwrap();
    assert_eq!(record.tools_updated_at, None);
}

#[tokio::test]
#[serial]
async fn the_time_of_one_dotfiles_repo_starts_no_update_of_another() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-due-change");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    fs::write(marks.join("alpha.signed"), "").unwrap();
    let at = marks.display();
    let file = format!("update_when = \"* * * * *\"\n\n{}", tool(&marks, "alpha"));
    origin.commit(&[("m8r.toml", &file)]);
    let repos_dir = sandbox.path("git");
    let source = origin.bare.to_string_lossy().into_owned();
    settle(db, &source, &repos_dir).await;
    let account = account(&sandbox, &boot.app_context, true);
    assert_eq!(update(db, &account).await, Outcome::default());
    // Its last update was an hour ago, so one is due.
    let mut row = record::Model::get(db).await.unwrap().into_active_model();
    row.tools_updated_at = Set(Some((Utc::now() - Duration::hours(1)).into()));
    row.update(db).await.unwrap();
    let now = Zoned::now();
    let if_due = || {
        let alone = Alone {
            limits: Limits::default(),
            stop: Stop::listen().unwrap(),
        };
        dotfiles::update_if_due(db, &account, alone, &now)
    };

    // git takes its time to say whose clone the checkout is. While it does, the settings
    // get another dotfiles repo.
    sandbox.tool(
        "git",
        &format!(
            "if [ \"$3\" = config ]; then\n  touch {at}/asked\n  \
             until test -e {at}/go; do sleep 0.1; done\nfi\nexec /usr/bin/git \"$@\""
        ),
    );
    let other = sandbox.path("origin/other.git");
    let changes = async {
        while !marks.join("asked").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        settle(db, &other.to_string_lossy(), &repos_dir).await;
        fs::write(marks.join("go"), "").unwrap();
    };
    let (updated, ()) = tokio::join!(if_due(), changes);
    sandbox.remove_tool("git");

    // The time that came was the first repo's. Nothing starts for the other one: no clone,
    // no command and no error.
    assert_eq!(updated.unwrap(), None);
    assert!(!repos_dir.join("other").exists());
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\n");
    assert_eq!(open(db).await, []);

    // With the first repo in the settings again, its time has come.
    settle(db, &source, &repos_dir).await;
    assert_eq!(if_due().await.unwrap(), Some(Ok(Outcome::default())));
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");
    // And then it hasn't, until the next one.
    assert_eq!(if_due().await.unwrap(), None);
    // m8r updates by itself only where it manages the account.
    let mut row = record::Model::get(db).await.unwrap().into_active_model();
    row.tools_updated_at = Set(None);
    row.update(db).await.unwrap();
    let unmanaged = Account {
        settings: Settings {
            managed: false,
            ..account.settings.clone()
        },
        home: account.home.clone(),
    };
    let alone = Alone {
        limits: Limits::default(),
        stop: Stop::listen().unwrap(),
    };
    let updated = dotfiles::update_if_due(db, &unmanaged, alone, &now).await;
    assert_eq!(updated.unwrap(), None);
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");
}

/// A thread that waits until an update has started, which then waits itself: the file of
/// its output is a pipe at `output` that nobody reads yet. Then the checkout at `from` moves
/// to `to`, and the update goes on. This gives the pipe's reader, for as long as the update
/// writes.
fn move_under_an_update(
    lock: PathBuf,
    output: PathBuf,
    from: PathBuf,
    to: PathBuf,
) -> std::thread::JoinHandle<Option<fs::File>> {
    let held_at = |lock: &Path| fs::metadata(lock).and_then(|lock| lock.modified()).ok();
    let before = held_at(&lock);
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        // An update says when it took its lock.
        while held_at(&lock) == before {
            if started.elapsed() > std::time::Duration::from_secs(60) {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        fs::rename(&from, &to).unwrap();
        Some(fs::File::open(&output).unwrap())
    })
}

#[tokio::test]
#[serial]
async fn an_update_by_itself_never_clones_the_dotfiles_repo() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-never-clones");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    let file = format!("update_when = \"* * * * *\"\n\n{}", tool(&marks, "alpha"));
    origin.commit(&[("m8r.toml", &file)]);
    let repos_dir = sandbox.path("git");
    let source = origin.bare.to_string_lossy().into_owned();
    settle(db, &source, &repos_dir).await;
    let account = account(&sandbox, &boot.app_context, true);
    // An update that someone asked for clones it.
    assert_eq!(update(db, &account).await, Outcome::default());
    let mut row = record::Model::get(db).await.unwrap().into_active_model();
    row.tools_updated_at = Set(Some((Utc::now() - Duration::hours(1)).into()));
    row.update(db).await.unwrap();

    // The checkout is there when a tick reads the time of the next update from its file,
    // and that time has come. Then someone moves the checkout away, before the update
    // looks at it. The update's output goes to a pipe here, so that the update waits at
    // its start until that's done.
    let output = sandbox.path("data/update.out");
    fs::remove_file(&output).unwrap();
    let made = Process::new("mkfifo").arg(&output).status().unwrap();
    assert!(made.success());
    let (checkout, away) = (repos_dir.join("dotfiles"), repos_dir.join("away"));
    let moved = move_under_an_update(
        sandbox.path("data/update.lock"),
        output.clone(),
        checkout.clone(),
        away.clone(),
    );
    let alone = Alone {
        limits: Limits::default(),
        stop: Stop::listen().unwrap(),
    };
    let updated = dotfiles::update_if_due(db, &account, alone, &Zoned::now()).await;
    let reader = moved.join().unwrap();
    assert!(reader.is_some(), "no update started");

    // Nobody asked for that update, and nobody is there to answer git: it clones nothing.
    // The error says what does.
    let why =
        format!("The dotfiles repo {source} isn't cloned. Open Tools, and choose Update now.");
    let outcome = updated.unwrap().unwrap().unwrap();
    assert_eq!(outcome.problems, std::slice::from_ref(&why));
    assert_eq!(message(db, errors::DOTFILES).await, why);
    assert!(!checkout.exists());
    assert!(!repos_dir.join("dotfiles.cloning").exists());
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\n");
    drop(reader);
    fs::remove_file(&output).unwrap();
}

#[tokio::test]
#[serial]
async fn the_errors_of_one_dotfiles_repo_end_when_the_settings_name_another() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-other-repo");
    let origin = Origin::new(&sandbox);
    // The first repo: its `install` fails, its tool `broken` can't be installed, and then
    // its pull fails, because the checkout and the repo changed the same file.
    let broken = "[[tools]]\nname = \"broken\"\ninstall = \"echo 'no build' >&2; exit 4\"\n\
                  version = \"false\"\n\n";
    let file = format!("install = \"./install\"\n\n{broken}");
    origin.commit(&[
        ("m8r.toml", &file),
        (
            "install",
            "#!/bin/sh\necho 'from the first repo' >&2\nexit 3\n",
        ),
        ("profile", "one\n"),
    ]);
    let repos_dir = sandbox.path("git");
    let source = origin.bare.to_string_lossy().into_owned();
    settle(db, &source, &repos_dir).await;
    let account = account(&sandbox, &boot.app_context, true);
    assert_eq!(update(db, &account).await.problems.len(), 2);
    fs::write(repos_dir.join("dotfiles/profile"), "mine\n").unwrap();
    origin.commit(&[("profile", "two\n")]);
    assert_eq!(update(db, &account).await.problems.len(), 3);
    let subjects = || async {
        let open = open(db).await;
        open.into_iter()
            .map(|(subject, _)| subject)
            .collect::<Vec<_>>()
    };
    let of_the_first = ["dotfiles", "install", "tool broken"];
    assert_eq!(subjects().await, of_the_first);
    let failed = "Its install command failed at the last update of the tools: it exited with \
                  status 4: no build.";
    let not_installed = "It isn't installed: its version command fails.";
    assert_eq!(row(db, "broken").await.error, failed);
    assert_eq!(
        message(db, "tool broken").await,
        format!("{failed} {not_installed}")
    );
    // And a look can't use its file.
    let unusable = errors::Model::raise(db, errors::FILE, "m8r can't use this file.", None);
    unusable.await.unwrap();
    let save = |repo: &str| {
        let changes = record::Changes {
            dotfiles_repo: Some(repo.to_string()),
            ..record::Changes::default()
        };
        async { record::Model::change(db, None, changes).await.unwrap() }
    };

    // A save that names the same repo keeps what m8r said of it.
    assert!(save(&source).await.is_ok());
    assert_eq!(
        subjects().await,
        ["dotfiles", "install", "m8r.toml", "tool broken"]
    );
    assert_eq!(row(db, "broken").await.error, failed);

    // The settings name another repo, which is healthy: it has no `install`, and its tool
    // `broken` is installed and signed in. What m8r said of the first repo's pull, of its
    // file and of its commands says nothing of this one, and ends with the save. What m8r
    // asked the tool is still so, until a look asks it again.
    let other = sandbox.path("origin/other.git");
    let other = other.to_string_lossy().into_owned();
    origin.git(
        &sandbox.path("origin"),
        &["clone", "--quiet", "--bare", &source, &other],
    );
    let healthy = "[[tools]]\nname = \"broken\"\nversion = \"echo 'broken 2.0'\"\n\
                   status = \"echo 'Signed in as dev'\"\n\n";
    fs::write(origin.work.join("m8r.toml"), healthy).unwrap();
    origin.git(&origin.work, &["commit", "--quiet", "-am", "Healthy"]);
    origin.git(&origin.work, &["push", "--quiet", &other, "main"]);
    assert!(save(&other).await.is_ok());
    assert_eq!(
        open(db).await,
        [("tool broken".to_string(), not_installed.to_string())]
    );
    assert_eq!(row(db, "broken").await.error, "");

    // Its checkout is there: someone cloned it. A look finds nothing wrong.
    origin.git(&repos_dir, &["clone", "--quiet", &other, "other"]);
    dotfiles::look(db, &account, true).await.unwrap();
    assert_eq!(open(db).await, []);
    let asked = row(db, "broken").await;
    assert_eq!(
        (asked.installed, asked.signed_in, asked.error.as_str()),
        (Some(true), Some(true), "")
    );
}

#[tokio::test]
#[serial]
async fn another_dotfiles_repo_has_had_no_update() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let ours = "git@git.example.com:you/dotfiles.git";
    let mut row = record::Model::get(db).await.unwrap().into_active_model();
    row.dotfiles_repo = Set(ours.to_string());
    row.tools_updated_at = Set(Some(Utc::now().into()));
    row.update(db).await.unwrap();
    let updated_at = || async { record::Model::get(db).await.unwrap().tools_updated_at };
    // What a save says that it changed, for the log.
    let change = |changes: record::Changes| async {
        let saved = record::Model::change(db, None, changes).await;
        saved.unwrap().unwrap().changed
    };
    let repo = |repo: &str| record::Changes {
        dotfiles_repo: Some(repo.to_string()),
        ..record::Changes::default()
    };

    // The time of the last update stays with a save of something else, and with a save of
    // the same repo.
    let changed = change(record::Changes {
        repos_dir: Some("~/src".to_string()),
        ..record::Changes::default()
    });
    assert_eq!(changed.await, ["repos_dir"]);
    assert!(updated_at().await.is_some());
    assert!(change(repo(&format!(" {ours} "))).await.is_empty());
    assert!(updated_at().await.is_some());
    // That time is of the repo that the tools updated from. Another repo has had no update,
    // so its first one is due. The save changed both columns, and says so.
    let changed = change(repo("git@git.example.com:you/other.git")).await;
    assert_eq!(changed, ["dotfiles_repo", "tools_updated_at"]);
    assert_eq!(updated_at().await, None);
}

#[tokio::test]
#[serial]
async fn what_holds_the_updates_lock_for_long_is_an_error_until_it_ends() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-held-long");
    let origin = Origin::new(&sandbox);
    origin.commit(&[("m8r.toml", "# Nothing to install.\n")]);
    settle(db, &origin.bare.to_string_lossy(), &sandbox.path("git")).await;
    let account = account(&sandbox, &boot.app_context, true);
    assert_eq!(update(db, &account).await, Outcome::default());

    // An update in a terminal has the lock, or a tool's command from its button. It has
    // no time limit, and a look says nothing of it at first.
    let lock = dotfiles::lock(&account.settings).unwrap().unwrap();
    dotfiles::look(db, &account, false).await.unwrap();
    assert_eq!(message(db, errors::UPDATE).await, "");

    // Two hours later it still has the lock: perhaps it asked something, and nobody is
    // there. That's an error, which says where to look.
    let hours = std::time::Duration::from_secs(2 * 60 * 60);
    lock.set_modified(std::time::SystemTime::now() - hours)
        .unwrap();
    dotfiles::look(db, &account, false).await.unwrap();
    assert_eq!(
        message(db, errors::UPDATE).await,
        "An update of the tools, or a command of one tool, has been in progress for more than \
         90 minutes. No run starts while an update is in progress, and the tools don't update \
         by themselves while a command is. If it waits in a terminal, answer it there or close \
         that terminal: see Terminals."
    );

    // It ends, and so does the error.
    drop(lock);
    dotfiles::look(db, &account, false).await.unwrap();
    assert_eq!(message(db, errors::UPDATE).await, "");

    // The next one that takes the lock has its own time.
    let lock = dotfiles::lock(&account.settings).unwrap().unwrap();
    let since = lock.metadata().unwrap().modified().unwrap();
    assert!(since.elapsed().unwrap() < std::time::Duration::from_secs(60));
    dotfiles::look(db, &account, false).await.unwrap();
    assert_eq!(message(db, errors::UPDATE).await, "");
}

#[tokio::test]
#[serial]
async fn a_tool_whose_version_gives_no_answer_isnt_taken_for_one_that_isnt_installed() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-no-answer");
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    let at = marks.display();
    let alpha = |version: &str| {
        format!(
            "[[tools]]\nname = \"alpha\"\ninstall = \"echo install >> {at}/alpha.log\"\n\
             update = \"echo update >> {at}/alpha.log\"\nversion = \"{version}\"\n"
        )
    };
    origin.commit(&[("m8r.toml", &alpha("echo alpha 1"))]);
    settle(db, &origin.bare.to_string_lossy(), &sandbox.path("git")).await;
    let account = account(&sandbox, &boot.app_context, true);
    assert_eq!(update(db, &account).await, Outcome::default());
    assert_eq!(read(&sandbox, "marks/alpha.log"), "update\n");

    // Its `version` hangs now, for as long as the update has. That's no answer, and it
    // doesn't say that the tool is missing: m8r goes to the tool's `update`, never to an
    // `install` over a tool that may be there.
    origin.commit(&[("m8r.toml", &alpha("sleep 60"))]);
    let limits = Limits {
        command: std::time::Duration::from_secs(120),
        update: std::time::Duration::from_secs(6),
    };
    let updated = dotfiles::update(db, &account, within(limits)).await;
    let outcome = updated.unwrap().unwrap();
    assert_eq!(outcome.problems.len(), 1, "{outcome:?}");
    let output = read(&sandbox, "data/update.out");
    assert!(output.contains("alpha: update\n"), "{output}");
    assert!(!output.contains("alpha: install"), "{output}");
    let row = row(db, "alpha").await;
    assert!(
        row.error.starts_with("Its update command failed"),
        "{}",
        row.error
    );
    // The time was over, so the command itself never started, and the row keeps what the
    // tool last said.
    assert_eq!(read(&sandbox, "marks/alpha.log"), "update\n");
    assert_eq!(
        (row.installed, row.version.as_str()),
        (Some(true), "alpha 1")
    );
}

#[tokio::test]
#[serial]
async fn the_checkout_of_the_dotfiles_repo_is_no_repo_for_a_task() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-no-repo");
    let origin = Origin::new(&sandbox);
    origin.commit(&[("m8r.toml", "# Nothing to install.\n")]);
    let repos_dir = sandbox.path("git");
    let source = origin.bare.to_string_lossy().into_owned();
    settle(db, &source, &repos_dir).await;
    let account = account(&sandbox, &boot.app_context, true);
    let shell = &account.settings.shell;
    assert_eq!(update(db, &account).await, Outcome::default());
    let checkout = repos_dir.join("dotfiles");
    let refused = "That's the checkout of the dotfiles repo, which m8r keeps itself. It's no \
                   repo for a task.";
    let params = |path: &str, url: &str| repos::Params {
        path: path.to_string(),
        url: url.to_string(),
    };

    // No repo is added at the checkout, however its path is written.
    let whole = checkout.to_string_lossy().into_owned();
    for path in ["dotfiles", "./dotfiles", &whole] {
        let added = repos::Model::create(db, shell, &params(path, "")).await;
        assert_eq!(added.unwrap().unwrap_err(), refused, "{path}");
    }
    // And none is cloned to where the checkout goes, when it isn't there yet.
    let later = sandbox.path("origin/later.git");
    settle(db, &later.to_string_lossy(), &repos_dir).await;
    let line = params("later", &source).clone_line(db, None).await;
    assert_eq!(line.unwrap().unwrap_err(), refused);
    // By another name of the repos dir too: a link to it.
    let link = sandbox.path("link");
    std::os::unix::fs::symlink(&repos_dir, &link).unwrap();
    let by_link = link.join("later").to_string_lossy().into_owned();
    let line = params(&by_link, &source).clone_line(db, None).await;
    assert_eq!(line.unwrap().unwrap_err(), refused);
    // Nor beside it: git clones a repo to `<its directory>.cloning` first, and the checkout
    // of a dotfiles repo with such a name is nothing to clone over or to remove.
    let beside = sandbox.path("origin/later.cloning.git");
    settle(db, &beside.to_string_lossy(), &repos_dir).await;
    let line = params("later", &source).clone_line(db, None).await;
    assert_eq!(
        line.unwrap().unwrap_err(),
        format!(
            "git clones to {} first, and that's the checkout of the dotfiles repo. Give the \
             repo another path.",
            repos_dir.join("later.cloning").display()
        )
    );
    settle(db, &source, &repos_dir).await;

    // The other way: the settings can't put the checkout at a repo's clone, by another
    // dotfiles repo or by another repos dir.
    origin.git(&repos_dir, &["clone", "--quiet", &source, "work"]);
    let work = repos::Model::create(db, shell, &params("work", "")).await;
    let work = work.unwrap().unwrap();
    let named = sandbox.path("origin/work.git");
    let changes = record::Changes {
        dotfiles_repo: Some(named.to_string_lossy().into_owned()),
        ..record::Changes::default()
    };
    let why = record::Model::change(db, None, changes).await.unwrap();
    assert_eq!(
        why.unwrap_err(),
        format!(
            "With these settings, the checkout of the dotfiles repo is {}, and that's the \
             clone of the repo work. m8r keeps the checkout itself, so remove that repo or \
             change its path first.",
            repos_dir.join("work").display()
        )
    );
    let elsewhere = sandbox.path("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    origin.git(&elsewhere, &["clone", "--quiet", &source, "dotfiles"]);
    let there = elsewhere.join("dotfiles").to_string_lossy().into_owned();
    let added = repos::Model::create(db, shell, &params(&there, "")).await;
    let added = added.unwrap().unwrap();
    let changes = record::Changes {
        repos_dir: Some(elsewhere.to_string_lossy().into_owned()),
        ..record::Changes::default()
    };
    let why = record::Model::change(db, None, changes).await.unwrap();
    assert!(why
        .unwrap_err()
        .starts_with("With these settings, the checkout of the dotfiles repo is "));
    let record = record::Model::get(db).await.unwrap();
    assert_eq!(
        (record.dotfiles_repo.as_str(), record.repos_dir.as_str()),
        (source.as_str(), repos_dir.to_string_lossy().as_ref())
    );
    for repo in [work, added] {
        repo.removed(db).await.unwrap().unwrap();
    }
    // Nor does the file's `repos_dir` move the checkout to a repo's place. The repo's clone
    // isn't there, so nothing else stops the move.
    let wanted = sandbox.path("wanted");
    let taken = wanted.join("dotfiles").to_string_lossy().into_owned();
    let waits = crate::support::repo(db, &taken, "").await;
    origin.commit(&[(
        "m8r.toml",
        &format!("repos_dir = \"{}\"\n", wanted.display()),
    )]);
    let outcome = update(db, &account).await;
    assert_eq!(outcome.problems.len(), 1, "{outcome:?}");
    let why = message(db, errors::DOTFILES).await;
    assert!(
        why.contains("the settings can't take that: With these settings, the checkout of"),
        "{why}"
    );
    assert!(checkout.join(".git").is_dir() && !wanted.join("dotfiles").exists());
    let record = record::Model::get(db).await.unwrap();
    assert_eq!(record.repos_dir, repos_dir.to_string_lossy());
    waits.removed(db).await.unwrap().unwrap();
    origin.commit(&[("m8r.toml", "# Nothing to install.\n")]);
    assert_eq!(update(db, &account).await, Outcome::default());

    // The data can have a repo at the checkout's place, which no form saves. It has an
    // error of its own until it goes, and it stops no other save of the settings.
    let old = crate::support::repo(db, &whole, "").await;
    repos::Model::check(db, shell).await.unwrap();
    let said = message(db, &errors::repo(&whole)).await;
    assert!(
        said.starts_with("Its clone is the checkout of the dotfiles repo, which m8r keeps"),
        "{said}"
    );
    let changes = record::Changes {
        fqdn: Some("m8r.example.com".to_string()),
        ..record::Changes::default()
    };
    let saved = record::Model::change(db, None, changes).await.unwrap();
    assert!(saved.is_ok());
    old.removed(db).await.unwrap().unwrap();
    assert_eq!(open(db).await, []);
}

#[tokio::test]
#[serial]
async fn an_answer_never_replaces_one_that_was_asked_for_later() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    // A page and a tick can both see a new tool first: its name has one row.
    rows::Model::keep(db, &["alpha"]).await.unwrap();
    rows::Model::keep(db, &["alpha"]).await.unwrap();
    assert_eq!(names(db).await, ["alpha"]);
    let answer = |version: &str| rows::Answer {
        version: version.to_string(),
        installed: Some(!version.is_empty()),
        ..rows::Answer::default()
    };
    let asked_at = Utc::now();
    let answered = |answer: rows::Answer, asked_at| async move {
        let kept = rows::Model::answered(db, "alpha", &answer, asked_at).await;
        kept.unwrap();
        let alpha = row(db, "alpha").await;
        (alpha.version, alpha.installed)
    };

    // An update asked the tool after it installed it.
    let new = ("alpha 2".to_string(), Some(true));
    assert_eq!(answered(answer("alpha 2"), asked_at).await, new);
    // A look asked before that, while the tool wasn't there, and its answer comes last.
    let before = asked_at - Duration::seconds(20);
    assert_eq!(answered(answer(""), before).await, new);
    let checked_at = row(db, "alpha").await.checked_at.unwrap();
    assert_eq!(checked_at.timestamp_micros(), asked_at.timestamp_micros());
    // What's asked later is kept.
    let after = asked_at + Duration::seconds(20);
    assert_eq!(
        answered(answer(""), after).await,
        (String::new(), Some(false))
    );
}

#[tokio::test]
#[serial]
async fn a_clone_is_refused_before_git_runs_where_m8r_couldnt_save_the_repo_after_it() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-clone-line");
    settle(db, "", &sandbox.path("git")).await;
    let params = |path: &str, url: &str| repos::Params {
        path: path.to_string(),
        url: url.to_string(),
    };
    let ssh = "git@git.example.com:group/project.git";
    let project = "https://git.example.com/group/project";
    let has = crate::support::repo(db, "group/project", project).await;

    // The project has a repo, whose clone isn't there. Its own Clone clones it, to the
    // path that the form says now. git clones to a directory beside that place, and the
    // clone moves there when it's whole: a directory at a repo's path is never half a clone.
    let moved = || async {
        let moved = params("group/moved", ssh);
        moved.clone_line(db, Some(has.id)).await.unwrap()
    };
    let dir = sandbox.path("git/group/moved");
    let part = sandbox.path("git/group/moved.cloning");
    let (to, beside) = (dir.display(), part.display());
    assert_eq!(
        moved().await.unwrap(),
        (
            format!(
                "git clone -- '{ssh}' '{beside}' && test ! -e '{to}' && mv -- '{beside}' '{to}'"
            ),
            dir.clone()
        )
    );
    // The shell reads nothing in the line, so m8r reads the `~/` of an address.
    let near = params("group/near", "~/bare/near.git");
    let home = std::env::home_dir().unwrap();
    let to = sandbox.path("git/group/near");
    assert_eq!(
        near.clone_line(db, None).await.unwrap().unwrap().0,
        format!(
            "git clone -- '{}/bare/near.git' '{to}.cloning' && test ! -e '{to}' && mv -- \
             '{to}.cloning' '{to}'",
            home.display(),
            to = to.display()
        )
    );
    // While the directory beside the place is there, a clone to the place is in progress,
    // or one was cut off. m8r starts no other one, and it removes nothing by itself.
    fs::create_dir_all(&part).unwrap();
    assert_eq!(
        moved().await.unwrap_err(),
        format!(
            "{beside} is there: git clones to it, and the clone moves to {} when it's whole. \
             So a clone to this place is in progress, or one was cut off. If no terminal has \
             one (see Terminals), remove what it left, and clone again: rm -rf -- '{beside}'",
            dir.display()
        )
    );
    fs::remove_dir(&part).unwrap();
    assert!(moved().await.is_ok());
    // No repo has a directory with such a name, so no run starts in half a clone: m8r
    // clones none to one, and adds none by its path.
    let half = sandbox.path("git/group/half.cloning");
    let no_place = format!(
        "{} is no place for a repo's clone: m8r keeps the names that end with .cloning for \
         the clones that are in progress, and a directory must have a name. Give the repo \
         another path.",
        half.display()
    );
    let line = params("group/half.cloning", "git@git.example.com:group/half.git");
    assert_eq!(
        line.clone_line(db, None).await.unwrap().unwrap_err(),
        no_place
    );
    fs::create_dir_all(half.join(".git")).unwrap();
    let by_path = params("group/half.cloning", "");
    let added = repos::Model::create(db, &sandbox.shell(), &by_path).await;
    assert_eq!(added.unwrap().unwrap_err(), no_place);
    fs::remove_dir_all(&half).unwrap();
    // A new repo can't take its project, by any of the project's addresses, or its path.
    for url in [ssh, project] {
        let line = params("another", url).clone_line(db, None).await;
        assert_eq!(
            line.unwrap().unwrap_err(),
            format!(
                "{project} is the project of the repo group/project, and a project has one repo."
            )
        );
    }
    let line = params("group/project", "git@git.example.com:group/fork.git");
    assert_eq!(
        line.clone_line(db, None).await.unwrap().unwrap_err(),
        "m8r already has a repo at that path: group/project. Use its own Clone."
    );

    // After the clone, the repo that it was for is saved with what the form said, and no
    // other repo comes of it.
    fs::create_dir_all(dir.join(".git")).unwrap();
    let shell = sandbox.shell();
    let moved = params("group/moved", ssh);
    // The repos dir changed while git cloned: the path names another directory now, which
    // has a clone too. That isn't the clone that git made, and m8r saves nothing.
    let elsewhere = sandbox.path("src");
    fs::create_dir_all(elsewhere.join("group/moved/.git")).unwrap();
    settle(db, "", &elsewhere).await;
    let saved = repos::Model::cloned(db, &shell, &moved, Some(&has), &dir).await;
    assert_eq!(
        saved.unwrap().unwrap_err(),
        format!(
            "The repos dir changed while git cloned to {}. The clone is there: add the repo \
             by its path.",
            dir.display()
        )
    );
    let kept = repos::Model::find(db, has.id).await.unwrap();
    assert_eq!(kept.path, "group/project");
    settle(db, "", &sandbox.path("git")).await;
    // Someone gave the repo another path while git cloned. What they said stays.
    let changed = format!(
        "The repo group/project was changed or removed while git cloned to {}. The clone is \
         there: add the repo by its path.",
        dir.display()
    );
    let mut row = has.clone().into_active_model();
    row.path = Set("group/edited".to_string());
    let edited = row.update(db).await.unwrap();
    let saved = repos::Model::cloned(db, &shell, &moved, Some(&has), &dir).await;
    assert_eq!(saved.unwrap().unwrap_err(), changed);
    let kept = repos::Model::find(db, has.id).await.unwrap();
    assert_eq!(
        (kept.path.as_str(), kept.url.as_str()),
        ("group/edited", project)
    );
    // The repo is as it was when its clone started: the clone is its own now.
    let saved = repos::Model::cloned(db, &shell, &moved, Some(&edited), &dir).await;
    let saved = saved.unwrap().unwrap().unwrap();
    assert_eq!(
        (saved.id, saved.path.as_str(), saved.url.as_str()),
        (has.id, "group/moved", project)
    );
    assert_eq!(repos::Model::list(db).await.unwrap().len(), 1);
    // A repo that someone removed while git cloned stays removed.
    assert!(saved.clone().removed(db).await.unwrap().is_ok());
    let again = repos::Model::cloned(db, &shell, &moved, Some(&saved), &dir).await;
    assert_eq!(
        again.unwrap().unwrap_err(),
        changed.replace("group/project", "group/moved")
    );
    assert_eq!(repos::Model::list(db).await.unwrap(), []);
    // A repo with no project gets the one of its clone.
    let blank = crate::support::repo(db, "group/blank", "").await;
    let filled = sandbox.path("git/group/blank");
    fs::create_dir_all(filled.join(".git")).unwrap();
    let form = params("group/blank", "git@git.example.com:group/blank.git");
    let saved = repos::Model::cloned(db, &shell, &form, Some(&blank), &filled).await;
    let saved = saved.unwrap().unwrap().unwrap();
    assert_eq!(
        (saved.id, saved.url.as_str()),
        (blank.id, "https://git.example.com/group/blank")
    );
    // Not when someone gave it a project while git cloned: what they said stays.
    let theirs = "https://git.example.com/upstream/blank";
    let mut row = saved.into_active_model();
    row.url = Set(theirs.to_string());
    row.update(db).await.unwrap();
    let saved = repos::Model::cloned(db, &shell, &form, Some(&blank), &filled).await;
    assert_eq!(
        saved.unwrap().unwrap_err(),
        format!(
            "The repo group/blank was changed or removed while git cloned to {}. The clone \
             is there: add the repo by its path.",
            filled.display()
        )
    );
    let kept = repos::Model::find(db, blank.id).await.unwrap();
    assert_eq!(kept.url, theirs);

    // git reads an address with no scheme and no colon as a path of this machine. It names
    // no project on a forge, though it can read as a host with one.
    let mirror = "mirrors/team/project.git";
    let near = sandbox.path("git/near");
    // A clone with no origin, so that git says nothing of a project either.
    let made = Process::new("/usr/bin/git")
        .args(["init", "--quiet"])
        .arg(&near)
        .status();
    assert!(made.unwrap().success());
    let saved = repos::Model::cloned(db, &shell, &params("near", mirror), None, &near).await;
    assert_eq!(saved.unwrap().unwrap().unwrap().url, "");
    // Nor does the origin of a clone, when it's a path of this machine: git reads no host
    // in a `file://` address.
    let local = "file://localhost/srv/git/team/local.git";
    let copy = sandbox.path("git/copy");
    for args in [
        vec!["init", "--quiet"],
        vec!["remote", "add", "origin", local],
    ] {
        fs::create_dir_all(&copy).unwrap();
        let made = Process::new("/usr/bin/git")
            .args(["-C", &copy.to_string_lossy()])
            .args(args)
            .status();
        assert!(made.unwrap().success());
    }
    let saved = repos::Model::cloned(db, &shell, &params("copy", local), None, &copy).await;
    assert_eq!(saved.unwrap().unwrap().unwrap().url, "");
    // So a repo with that project is no reason to refuse the clone.
    crate::support::repo(db, "mirrored", "https://mirrors/team/project").await;
    let line = params("another", mirror).clone_line(db, None).await;
    assert!(line.unwrap().is_ok());

    // A directory that's no clone is nothing to save.
    fs::create_dir_all(sandbox.path("git/plain")).unwrap();
    let plain = sandbox.path("git/plain");
    let saved = repos::Model::cloned(db, &shell, &params("plain", ""), None, &plain).await;
    assert_eq!(saved.unwrap().unwrap(), None);
}
