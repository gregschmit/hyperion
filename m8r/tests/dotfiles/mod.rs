//! The dotfiles repo, which brings the account's tools: the reader of its `m8r.toml`, the
//! look that a tick takes at it, the clone and the install where m8r manages its account,
//! and the update before runs. The file's commands are lines that leave marks in a sandbox,
//! so no test installs anything, and none touches the developer's home.

mod process;
mod tick;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command as Process,
    time::{Duration, SystemTime},
};

use chrono::Utc;
use loco_rs::prelude::*;
use m8r::{
    app::App,
    dotfiles::{self, Account, Check, Checkout, Command, File, Limits},
    models::{
        errors,
        settings::{self as record, Changes},
        tasks,
    },
    settings::Settings,
    tools::Stop,
};
use serial_test::serial;

use crate::support::{repo, Sandbox};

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

    /// Where m8r clones it from.
    pub fn source(&self) -> String {
        self.bare.to_string_lossy().into_owned()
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

    /// Commit `files` to the repo, each with what it says.
    pub fn commit(&self, files: &[(&str, &str)]) {
        for (name, text) in files {
            fs::write(self.work.join(name), text).unwrap();
        }
        self.git(&self.work, &["add", "--all"]);
        self.git(
            &self.work,
            &["commit", "--quiet", "-m", "Change the dotfiles"],
        );
        self.git(&self.work, &["push", "--quiet", "origin", "main"]);
    }

    /// Commit the repo's `m8r.toml`.
    pub fn say(&self, file: &str) {
        self.commit(&[("m8r.toml", file)]);
    }

    /// Clone the repo to `dir`, as a person does.
    pub fn clone_to(&self, dir: &Path) {
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        let (source, dir) = (self.source(), dir.to_string_lossy());
        self.git(&self.home, &["clone", "--quiet", &source, &dir]);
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

/// The message of the open error of `subject`. Blank: there's none.
pub async fn message(db: &DatabaseConnection, subject: &str) -> String {
    let open = errors::Model::open_of(db, subject).await.unwrap();
    open.map(|error| error.message).unwrap_or_default()
}

/// A sandbox's `m8r.toml`: the repos are in the sandbox's `git`, and `more` is the rest.
/// `{at}` in it stands for the sandbox's `marks`, where the commands leave their marks.
pub fn file(sandbox: &Sandbox, more: &str) -> String {
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    let more = more.replace("{at}", &marks.to_string_lossy());
    format!("repos_dir = \"{}\"\n{more}", sandbox.path("git").display())
}

/// See to the account's environment, as a tick does before runs.
pub async fn set_up(db: &DatabaseConnection, account: &Account) {
    let mut stop = Stop::listen().unwrap();
    let limits = Limits::default();
    let done = dotfiles::set_up(db, account, limits, &mut stop).await;
    done.unwrap();
}

/// Run the file's update, as a tick does before runs.
pub async fn update(db: &DatabaseConnection, account: &Account) {
    let mut stop = Stop::listen().unwrap();
    let limits = Limits::default();
    let done = dotfiles::update(db, account, limits, &mut stop).await;
    done.unwrap();
}

async fn look(db: &DatabaseConnection, account: &Account, all: bool) {
    dotfiles::look(db, account, all).await.unwrap();
}

async fn ran(db: &DatabaseConnection, account: &Account, command: Command, exit_status: i32) {
    let looked = dotfiles::ran(db, account, command, Some(exit_status)).await;
    looked.unwrap();
}

/// Say that the file at `path` was written `ago`.
pub fn aged(path: &Path, ago: Duration) {
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - ago).unwrap();
}

/// The place that `path` names, with no link in it.
fn real(path: &str) -> PathBuf {
    fs::canonicalize(path.trim()).unwrap()
}

fn text(value: &str) -> Option<String> {
    Some(value.to_string())
}

#[test]
fn the_file_gives_each_of_its_keys() {
    let file = File::parse(
        "repos_dir = \" ~/git \"\ninstall = \"./dotfiles install\"\n\
         update = \" dotfiles update auto \"\nauth = \"dotfiles auth\"\n\
         auth_check = \"dotfiles auth check\"\ntools = [\"claude\", \" codex \"]\n",
    )
    .unwrap();
    assert_eq!(file.repos_dir, "~/git");
    assert_eq!(file.install, text("./dotfiles install"));
    assert_eq!(file.update, text("dotfiles update auto"));
    assert_eq!(file.auth, text("dotfiles auth"));
    assert_eq!(file.auth_check, text("dotfiles auth check"));
    assert_eq!(file.tools, ["claude", "codex"]);
    assert_eq!(file.tasks, []);

    // A person runs three of the commands in a terminal, each by the name of its key.
    for command in Command::ALL {
        assert_eq!(Command::parse(command.as_str()), Some(command));
    }
    assert_eq!(Command::parse("auth_check"), None);
    assert_eq!(file.command(Command::Install), Some("./dotfiles install"));
    assert_eq!(file.command(Command::Update), Some("dotfiles update auto"));
    assert_eq!(file.command(Command::Auth), Some("dotfiles auth"));

    // Only the place of the repos is required. A blank command is none.
    let file = File::parse("repos_dir = \"/srv/git\"\ninstall = \"  \"\n").unwrap();
    let only = File {
        repos_dir: "/srv/git".to_string(),
        ..File::default()
    };
    assert_eq!(file, only);
    assert_eq!(file.command(Command::Install), None);
}

#[test]
fn the_file_declares_tasks() {
    let file = File::parse(
        r#"
        repos_dir = "~/git"

        [[tasks]]
        name = " nightly review "
        category = "pull/merge requests"
        action = "review"
        max_items = 5
        repos = ["rgnets/rxg", "gregschmit/hyperion"]
        schedule = ["0 4 * * *", "every saturday at 10:00"]
        enabled = false
        command = "claude -p"
        prompt = """
        Review each one.
        """

        [[tasks]]
        name = "by hand"
        command = "codex exec -"
        "#,
    )
    .unwrap();
    let names: Vec<&str> = file.tasks.iter().map(|task| task.name.as_str()).collect();
    assert_eq!(names, ["nightly review", "by hand"]);
    let review = &file.tasks[0];
    // A time can be cron, as in a task's form, and m8r keeps it in words.
    assert_eq!(
        review.schedule.as_ref().unwrap().kept(),
        "every day at 04:00\nevery saturday at 10:00"
    );
    assert_eq!(review.repos.as_ref().unwrap().len(), 2);
    assert_eq!((review.enabled, review.max_items), (Some(false), Some(5)));
    // A key that the file leaves out is none: the task keeps what it has there.
    assert_eq!(
        (file.tasks[1].schedule.as_ref(), file.tasks[1].enabled),
        (None, None)
    );

    let refused = |text: &str| File::parse(&format!("repos_dir = \"~/git\"\n{text}")).unwrap_err();
    assert_eq!(
        refused("[[tasks]]\ncommand = \"cat\"\n"),
        "Task 1: it has no name, and each task needs one."
    );
    assert_eq!(
        refused("[[tasks]]\nname = \"a\"\n\n[[tasks]]\nname = \" a \"\n"),
        "Two tasks have the name \"a\", and a name is one task."
    );
    let why = refused("[[tasks]]\nname = \"a\"\nschedule = \"whenever\"\n");
    assert!(why.starts_with("Task \"a\": its schedule: "), "{why}");
    assert!(!why.contains('\n'), "{why}");
    let why = refused("[[tasks]]\nname = \"a\"\nwhen = \"0 4 * * *\"\n");
    assert!(why.contains("unknown field `when`"), "{why}");
    let why = refused("[[tasks]]\nname = \"a\"\ncategory = \"requests\"\n");
    assert!(
        why.starts_with("Task \"a\": its category is all, issues or"),
        "{why}"
    );
}

#[test]
fn the_file_refuses_what_m8r_cant_use_and_says_why() {
    let refused = |text: &str| File::parse(text).unwrap_err();

    // The file says where the repos are: nothing else does.
    let no_place = "It doesn't say where the repos are, and it must: repos_dir = \"~/git\".";
    assert_eq!(refused(""), no_place);
    assert_eq!(refused("install = \"./install\"\n"), no_place);
    assert_eq!(refused("repos_dir = \"  \"\n"), no_place);
    assert_eq!(
        refused("repos_dir = \"git\"\n"),
        "repos_dir: A repos dir says its whole place: it starts with ~/ or with /, such as \
         ~/git."
    );

    // A key that m8r doesn't know, by its name and its line.
    let why = refused("install = \"./install\"\nrepo_dir = \"~/git\"\n");
    assert!(why.starts_with("Line 2: unknown field `repo_dir`"), "{why}");
    assert!(why.contains("`repos_dir`"), "{why}");
    // A value of another kind, and what isn't TOML.
    let why = refused("install = 3\n");
    assert!(
        why.starts_with("Line 1: invalid type: integer `3`"),
        "{why}"
    );
    assert!(refused("install = \n").starts_with("Line 1: "));
    // The tools are names, and m8r knows no command of one: a table for a tool, as the
    // file once had, is no name.
    let why = refused("repos_dir = \"~/git\"\n\n[[tools]]\nname = \"claude\"\n");
    assert!(
        why.contains("invalid type: map, expected a string"),
        "{why}"
    );

    let named = |names: &str| format!("repos_dir = \"~/git\"\ntools = [{names}]\n");
    assert_eq!(
        refused(&named("\"gh\", \" gh \"")),
        "tools names gh two times, and a name is one tool."
    );
    let long = "a".repeat(65);
    for name in ["", "a tool", "a/b", "claude;", "é", ".", "..", &long] {
        let why = refused(&named(&format!("\"{name}\"")));
        assert!(why.starts_with("A tool's name is letters, digits"), "{why}");
    }
    assert!(File::parse(&named(&format!("\"{}\"", "a".repeat(64)))).is_ok());
    assert!(File::parse(&named("\"node.js_20-lts\"")).is_ok());
}

#[test]
fn the_readmes_example_is_a_file_that_m8r_reads() {
    let readme = fs::read_to_string("README.md").unwrap();
    let (_, tools) = readme.split_once("\n### Tools\n").unwrap();
    let (_, example) = tools.split_once("```toml\n").unwrap();
    let (example, _) = example.split_once("```").unwrap();
    let file = File::parse(example).unwrap();
    assert_eq!(file.repos_dir, "~/git");
    assert_eq!(file.install, text("./dotfiles install"));
    assert_eq!(file.update, text("dotfiles update auto"));
    assert_eq!(file.auth, text("dotfiles auth"));
    assert_eq!(file.auth_check, text("dotfiles auth check"));
    assert_eq!(file.tools, ["agy", "claude", "codex", "opencode"]);
    let tasks: Vec<&str> = file.tasks.iter().map(|task| task.name.as_str()).collect();
    assert_eq!(tasks, ["nightly review"]);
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
async fn m8r_clones_the_dotfiles_repo_and_runs_its_install_once() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-set-up");
    let origin = Origin::new(&sandbox);
    origin.say(&file(
        &sandbox,
        "install = \"pwd >> {at}/installed-in\"\nupdate = \"echo update >> {at}/updates\"\n",
    ));
    settle(db, &origin.source(), &sandbox.path("git")).await;
    let checkout = sandbox.path("git/dotfiles");

    // Where the account isn't m8r's, m8r clones nothing and runs nothing. A repo that
    // isn't cloned is nothing wrong.
    let unmanaged = account(&sandbox, &boot.app_context, false);
    set_up(db, &unmanaged).await;
    update(db, &unmanaged).await;
    look(db, &unmanaged, true).await;
    assert!(!checkout.exists());
    assert_eq!(open(db).await, []);

    // Where it is, m8r clones the repo, and runs the install in the checkout.
    let account = account(&sandbox, &boot.app_context, true);
    set_up(db, &account).await;
    assert!(checkout.join(".git").is_dir());
    let installed_in = read(&sandbox, "marks/installed-in");
    assert_eq!(real(&installed_in), real(&checkout.to_string_lossy()));
    let printed = read(&sandbox, "data/install.out");
    assert!(printed.contains("$ git clone -- "), "{printed}");
    assert!(printed.contains("$ pwd >> "), "{printed}");
    assert_eq!(open(db).await, []);
    // The install is no update: m8r runs that one only before runs.
    assert_eq!(read(&sandbox, "marks/updates"), "");

    // The install ran, so no tick runs it again: not after a look, and not after a change
    // of the dotfiles, which m8r doesn't pull either.
    look(db, &account, false).await;
    origin.commit(&[("new", "a change")]);
    set_up(db, &account).await;
    assert_eq!(installed_in, read(&sandbox, "marks/installed-in"));
    assert!(!checkout.join("new").exists());

    // The update is the repo's own, and it pulls what's new if it wants to. m8r runs it,
    // and keeps what it printed.
    update(db, &account).await;
    assert_eq!(read(&sandbox, "marks/updates"), "update\n");
    let printed = read(&sandbox, "data/update.out");
    assert!(printed.contains("$ echo update >> "), "{printed}");
    let (install_out, update_out) = dotfiles::printed(&account.settings);
    assert!(install_out.contains("$ git clone -- "), "{install_out}");
    assert_eq!(update_out, printed);

    // The page gets the checkout and its file.
    let record = record::Model::get(db).await.unwrap();
    let state = dotfiles::State::of(&record, &account).await.unwrap();
    assert_eq!((state.dir, state.cloned), (Ok(checkout.clone()), true));
    assert!(
        state.commit.contains("Change the dotfiles"),
        "{}",
        state.commit
    );
    let said = state.file.unwrap().unwrap();
    assert!(said.update.unwrap().starts_with("echo update >> "));

    // A new checkout is one where the install hasn't run: m8r runs it there.
    fs::remove_dir_all(&checkout).unwrap();
    set_up(db, &account).await;
    assert_eq!(read(&sandbox, "marks/installed-in").lines().count(), 2);
    assert!(checkout.join("new").exists());
}

#[tokio::test]
#[serial]
async fn the_sign_ins_are_checked_after_the_install_and_not_before() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-check-after-install");
    let origin = Origin::new(&sandbox);
    // The check needs what the install brings, as `dotfiles auth check` needs `dotfiles`.
    origin.say(&file(
        &sandbox,
        "install = \"touch {at}/tools\"\n\
         auth_check = \"echo check >> {at}/checks; test -e {at}/tools\"\n",
    ));
    settle(db, &origin.source(), &sandbox.path("git")).await;
    let checkout = sandbox.path("git/dotfiles");
    origin.clone_to(&checkout);
    let account = account(&sandbox, &boot.app_context, true);

    // A tick looks first. The install is still to come, so there's nothing to check yet,
    // whoever asks.
    look(db, &account, false).await;
    look(db, &account, true).await;
    assert_eq!(read(&sandbox, "marks/checks"), "");
    assert_eq!(Check::read(&account.settings), None);
    assert_eq!(open(db).await, []);

    // The install ends with a check, which passes.
    set_up(db, &account).await;
    assert_eq!(read(&sandbox, "marks/checks"), "check\n");
    assert!(Check::read(&account.settings).unwrap().passed());
    assert_eq!(open(db).await, []);
    // From then on a look checks, as often as it does.
    look(db, &account, true).await;
    assert_eq!(read(&sandbox, "marks/checks"), "check\ncheck\n");

    // Where the account isn't m8r's, nothing is to come: a look checks at once.
    fs::remove_file(checkout.join(".git/m8r-installed")).unwrap();
    let unmanaged = self::account(&sandbox, &boot.app_context, false);
    look(db, &unmanaged, true).await;
    assert_eq!(read(&sandbox, "marks/checks").lines().count(), 3);

    // An install that fails ends with a check too: what it got done may be enough.
    origin.say(&file(
        &sandbox,
        "install = \"exit 3\"\nauth_check = \"echo check >> {at}/checks\"\n",
    ));
    fs::remove_dir_all(&checkout).unwrap();
    set_up(db, &account).await;
    assert_eq!(read(&sandbox, "marks/checks").lines().count(), 4);
    assert!(message(db, errors::INSTALL)
        .await
        .contains("exited with status 3"));
    assert_eq!(message(db, errors::AUTH).await, "");
    // And a look checks from then on, while m8r waits to try the install again.
    look(db, &account, true).await;
    assert_eq!(read(&sandbox, "marks/checks").lines().count(), 5);
}

#[tokio::test]
#[serial]
async fn a_fresh_checkout_moves_to_the_repos_dir_that_its_file_says() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-moves");
    let origin = Origin::new(&sandbox);
    // The record has the place that a new m8r starts with, and the file says another.
    let code = sandbox.path("code");
    let says = |repos_dir: &Path| {
        format!(
            "repos_dir = \"{}\"\ninstall = \"pwd > {}/installed-in\"\n",
            repos_dir.display(),
            sandbox.dir.display()
        )
    };
    origin.say(&says(&code));
    settle(db, &origin.source(), &sandbox.path("git")).await;
    let account = account(&sandbox, &boot.app_context, true);

    set_up(db, &account).await;
    let record = record::Model::get(db).await.unwrap();
    assert_eq!(record.repos_dir, code.to_string_lossy());
    assert!(!sandbox.path("git/dotfiles").exists());
    assert!(code.join("dotfiles/.git").is_dir());
    assert_eq!(
        real(&read(&sandbox, "installed-in")),
        real(&code.join("dotfiles").to_string_lossy())
    );
    assert_eq!(open(db).await, []);

    // Later the file says a third place. The record takes it at a look, and nothing moves:
    // the next tick clones the repo there, and runs its install there.
    let third = sandbox.path("third");
    origin.say(&says(&third));
    origin.git(&code.join("dotfiles"), &["pull", "--quiet"]);
    look(db, &account, false).await;
    let record = record::Model::get(db).await.unwrap();
    assert_eq!(record.repos_dir, third.to_string_lossy());
    assert!(code.join("dotfiles/.git").is_dir());
    assert!(!third.exists());
    assert_eq!(open(db).await, []);
    set_up(db, &account).await;
    assert!(third.join("dotfiles/.git").is_dir());
    assert_eq!(
        real(&read(&sandbox, "installed-in")),
        real(&third.join("dotfiles").to_string_lossy())
    );
}

#[tokio::test]
#[serial]
async fn the_record_never_takes_a_repos_dir_that_makes_two_repos_one_clone() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-one-clone");
    let origin = Origin::new(&sandbox);
    let code = sandbox.path("code");
    origin.say(&format!("repos_dir = \"{}\"\n", code.display()));
    let git = sandbox.path("git");
    settle(db, &origin.source(), &git).await;
    origin.clone_to(&git.join("dotfiles"));
    // One repo's path is from the repos dir, and the other's says its whole place.
    repo(db, "group/project", "").await;
    repo(db, &code.join("group/project").to_string_lossy(), "").await;
    let account = account(&sandbox, &boot.app_context, false);

    look(db, &account, false).await;
    let record = record::Model::get(db).await.unwrap();
    assert_eq!(record.repos_dir, git.to_string_lossy());
    let why = message(db, errors::FILE).await;
    let start = format!(
        "m8r.toml says that the repos are in {0}, and m8r can't take that: With the repos \
         dir {0}, the repos ",
        code.display()
    );
    assert!(why.starts_with(&start), "{why}");
    assert!(
        why.ends_with(
            "are one clone, and a clone is one repo. Change or remove one of them first."
        ),
        "{why}"
    );

    // The place itself gets the same check from whoever sets it.
    let refused = record::Model::keep_repos_in(db, "git").await.unwrap();
    let refused = refused.unwrap_err();
    assert!(
        refused.starts_with("A repos dir says its whole place"),
        "{refused}"
    );
    let same = record::Model::keep_repos_in(db, &git.to_string_lossy()).await;
    assert_eq!(same.unwrap(), Ok(()));
}

#[tokio::test]
#[serial]
async fn an_install_that_fails_is_an_error_and_m8r_tries_again_after_a_time() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-install-fails");
    let origin = Origin::new(&sandbox);
    let failing = "install = \"echo try >> {at}/tries; echo no network >&2; exit 3\"\n";
    origin.say(&file(&sandbox, failing));
    settle(db, &origin.source(), &sandbox.path("git")).await;
    let account = account(&sandbox, &boot.app_context, true);

    set_up(db, &account).await;
    assert_eq!(read(&sandbox, "marks/tries"), "try\n");
    assert_eq!(
        message(db, errors::INSTALL).await,
        "The install command of the dotfiles repo failed: it exited with status 3: no \
         network. m8r pulls the repo and tries again in 60 minutes. To run it now, open \
         Tools, and choose Install."
    );
    let printed = read(&sandbox, "data/install.out");
    assert!(
        printed.ends_with("Failed: it exited with status 3.\n"),
        "{printed}"
    );

    // Not at the next tick: an install can take long, and the runs wait for it.
    origin.say(&file(&sandbox, "install = \"echo fixed >> {at}/tries\"\n"));
    set_up(db, &account).await;
    assert_eq!(read(&sandbox, "marks/tries"), "try\n");
    assert!(!message(db, errors::INSTALL).await.is_empty());

    // After the time, m8r pulls first, so a fix that was pushed is what it runs.
    aged(
        &sandbox.path("data/dotfiles/install"),
        Duration::from_secs(61 * 60),
    );
    set_up(db, &account).await;
    assert_eq!(read(&sandbox, "marks/tries"), "try\nfixed\n");
    assert_eq!(open(db).await, []);
    let printed = read(&sandbox, "data/install.out");
    assert!(printed.contains("pull --ff-only origin"), "{printed}");
    set_up(db, &account).await;
    assert_eq!(read(&sandbox, "marks/tries"), "try\nfixed\n");
}

#[tokio::test]
#[serial]
async fn a_person_runs_the_files_commands_and_one_that_goes_well_ends_its_error() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-ran");
    let origin = Origin::new(&sandbox);
    origin.say(&file(
        &sandbox,
        "install = \"echo try >> {at}/tries; exit 3\"\nauth = \"dotfiles auth\"\n",
    ));
    settle(db, &origin.source(), &sandbox.path("git")).await;
    let account = account(&sandbox, &boot.app_context, true);
    let record = record::Model::get(db).await.unwrap();

    // With no checkout, there's no file to give a command.
    let none = dotfiles::line(&record, &account, Command::Auth).await;
    assert_eq!(
        none.unwrap_err(),
        "m8r can't read the m8r.toml of the dotfiles repo now, so it has no command to run."
    );

    set_up(db, &account).await;
    assert!(!message(db, errors::INSTALL).await.is_empty());
    let checkout = sandbox.path("git/dotfiles");
    let marks = sandbox.path("marks");
    // A terminal runs the install where m8r runs it: in the checkout.
    let line = dotfiles::line(&record, &account, Command::Install).await;
    assert_eq!(
        line.unwrap(),
        format!(
            "cd '{}' && echo try >> {}/tries; exit 3",
            checkout.display(),
            marks.display()
        )
    );
    let line = dotfiles::line(&record, &account, Command::Auth).await;
    assert_eq!(line.unwrap(), "dotfiles auth");
    let none = dotfiles::line(&record, &account, Command::Update).await;
    assert_eq!(
        none.unwrap_err(),
        "The m8r.toml of the dotfiles repo gives no update command."
    );

    // The person's install failed too: nothing changes.
    ran(db, &account, Command::Install, 3).await;
    assert!(!message(db, errors::INSTALL).await.is_empty());
    // It went well: that's the install that m8r waited for, so no tick runs another.
    ran(db, &account, Command::Install, 0).await;
    assert_eq!(open(db).await, []);
    assert!(!sandbox.path("data/dotfiles/install").exists());
    set_up(db, &account).await;
    assert_eq!(read(&sandbox, "marks/tries"), "try\n");

    // An update that failed before runs is an error until one goes well, by m8r or by a
    // person.
    origin.say(&file(
        &sandbox,
        "update = \"echo update >> {at}/updates; test -e {at}/ok\"\n",
    ));
    origin.git(&checkout, &["pull", "--quiet"]);
    update(db, &account).await;
    let why = message(db, errors::UPDATE).await;
    assert!(
        why.starts_with(
            "The update command of the dotfiles repo failed before the runs started: it \
             exited with status 1."
        ),
        "{why}"
    );
    assert!(why.ends_with("open Tools, and choose Update."), "{why}");
    ran(db, &account, Command::Update, 0).await;
    assert_eq!(open(db).await, []);
    update(db, &account).await;
    assert!(!message(db, errors::UPDATE).await.is_empty());
    fs::write(marks.join("ok"), "").unwrap();
    update(db, &account).await;
    assert_eq!(open(db).await, []);
    assert_eq!(read(&sandbox, "marks/updates"), "update\nupdate\nupdate\n");
}

#[tokio::test]
#[serial]
async fn m8r_pulls_a_checkout_whose_file_it_cant_use_until_a_fix_arrives() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-unusable");
    let origin = Origin::new(&sandbox);
    // The file as it once was: a table for each tool, and no place for the repos.
    origin.say("install = \"./install\"\n\n[[tools]]\nname = \"claude\"\n");
    settle(db, &origin.source(), &sandbox.path("git")).await;
    let checkout = sandbox.path("git/dotfiles");
    origin.clone_to(&checkout);
    let account = account(&sandbox, &boot.app_context, true);

    // A look says what's wrong, and what puts it right.
    look(db, &account, false).await;
    let why = message(db, errors::FILE).await;
    assert!(
        why.starts_with("Line 3: invalid type: map, expected a string"),
        "{why}"
    );
    assert!(
        why.ends_with(
            "Until m8r can use the file, the tasks are as they were, and m8r runs none of \
             the file's commands. Push the fix: m8r pulls the repo every 10 minutes until it \
             can use the file."
        ),
        "{why}"
    );
    // The file's own update would pull, and m8r can't read it. So m8r pulls.
    origin.commit(&[("first", "pulled")]);
    set_up(db, &account).await;
    assert!(checkout.join("first").exists());
    // Not at each tick.
    origin.say(&file(
        &sandbox,
        "install = \"echo install >> {at}/installs\"\n",
    ));
    set_up(db, &account).await;
    assert!(!message(db, errors::FILE).await.is_empty());
    assert_eq!(read(&sandbox, "marks/installs"), "");

    // After the time it pulls the fix, and the tick after that one uses the file.
    aged(
        &sandbox.path("data/dotfiles/pull"),
        Duration::from_secs(11 * 60),
    );
    set_up(db, &account).await;
    assert_eq!(read(&sandbox, "marks/installs"), "");
    look(db, &account, false).await;
    assert_eq!(open(db).await, []);
    set_up(db, &account).await;
    assert_eq!(read(&sandbox, "marks/installs"), "install\n");

    // Where the account isn't m8r's, the same file is the person's to fix in the checkout.
    fs::write(checkout.join("m8r.toml"), "repos_dir = 3\n").unwrap();
    let unmanaged = self::account(&sandbox, &boot.app_context, false);
    look(db, &unmanaged, false).await;
    let why = message(db, errors::FILE).await;
    assert!(
        why.ends_with("Put the file right in the checkout."),
        "{why}"
    );
    // A checkout with no file is one of these too.
    fs::remove_file(checkout.join("m8r.toml")).unwrap();
    look(db, &unmanaged, false).await;
    let why = message(db, errors::FILE).await;
    assert!(
        why.starts_with("The dotfiles repo has no m8r.toml: "),
        "{why}"
    );
}

#[tokio::test]
#[serial]
async fn a_clone_that_fails_is_an_error_and_m8r_tries_again_after_a_time() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-clone-fails");
    let origin = Origin::new(&sandbox);
    origin.say(&file(&sandbox, ""));
    let marks = sandbox.path("marks");
    // This git counts its clones.
    sandbox.tool(
        "git",
        &format!(
            "[ \"$1\" = clone ] && echo clone >> {}/clones\nexec /usr/bin/git \"$@\"",
            marks.display()
        ),
    );
    let nowhere = sandbox.path("nowhere/dotfiles.git");
    let nowhere = nowhere.to_string_lossy().into_owned();
    settle(db, &nowhere, &sandbox.path("git")).await;
    let account = account(&sandbox, &boot.app_context, true);

    set_up(db, &account).await;
    let why = message(db, errors::DOTFILES).await;
    let start = format!("m8r couldn't clone the dotfiles repo {nowhere}: it exited with status ");
    assert!(why.starts_with(&start), "{why}");
    assert!(why.ends_with("m8r tries again in 10 minutes."), "{why}");
    assert!(!sandbox.path("git/dotfiles").exists());
    assert!(!sandbox.path("git/dotfiles.cloning").exists());
    // A look keeps what m8r said of the clone, and the next tick doesn't clone again.
    look(db, &account, false).await;
    set_up(db, &account).await;
    assert_eq!(message(db, errors::DOTFILES).await, why);
    assert_eq!(read(&sandbox, "marks/clones"), "clone\n");
    // After the time, it does.
    aged(
        &sandbox.path("data/dotfiles/clone"),
        Duration::from_secs(11 * 60),
    );
    set_up(db, &account).await;
    assert_eq!(read(&sandbox, "marks/clones"), "clone\nclone\n");

    // Another repo is another try, at once. Its errors start anew.
    let another = Changes {
        dotfiles_repo: Some(origin.source()),
        ..Changes::default()
    };
    let saved = record::Model::change(db, None, another).await;
    saved.unwrap().unwrap();
    assert_eq!(open(db).await, []);
    set_up(db, &account).await;
    assert_eq!(read(&sandbox, "marks/clones"), "clone\nclone\nclone\n");
    assert!(sandbox.path("git/dotfiles/.git").is_dir());
    assert_eq!(open(db).await, []);
}

#[tokio::test]
#[serial]
async fn a_look_keeps_the_files_tasks_and_checks_the_sign_ins() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-look");
    let origin = Origin::new(&sandbox);
    let check = "auth_check = \"echo asked >> {at}/asked; echo 'dotfiles: claude: signed in'; \
                 test -e {at}/signed || { echo 'dotfiles: gh: not signed in'; exit 1; }\"\n";
    let task = format!(
        "\n[[tasks]]\nname = \"nightly review\"\nrepos = [\"{}\"]\ncommand = \"cat\"\n",
        sandbox.repo().display()
    );
    origin.say(&file(&sandbox, &format!("{check}{task}")));
    settle(db, &origin.source(), &sandbox.path("git")).await;
    let checkout = sandbox.path("git/dotfiles");
    origin.clone_to(&checkout);
    repo(db, &sandbox.repo().to_string_lossy(), "").await;
    // m8r checks the sign-ins wherever it can read the file, also in an account that
    // isn't its own.
    let account = account(&sandbox, &boot.app_context, false);
    assert_eq!(Check::read(&account.settings), None);

    look(db, &account, false).await;
    // The file's task is a builtin one.
    let listed = tasks::Model::list(db).await.unwrap();
    let kept: Vec<_> = listed
        .iter()
        .map(|(task, _)| (task.name.as_str(), task.builtin))
        .collect();
    assert_eq!(kept, [("nightly review", true)]);
    let record = record::Model::get(db).await.unwrap();
    assert_eq!(
        dotfiles::task_says(&record, &account, "nightly review").await,
        Some((false, false))
    );
    // A tool isn't signed in: that's an error, which says what the check said.
    assert_eq!(
        message(db, errors::AUTH).await,
        "The auth check of the dotfiles repo fails, so a tool isn't signed in, or isn't \
         there. It said: dotfiles: claude: signed in dotfiles: gh: not signed in. Open \
         Tools, and choose Auth."
    );
    let last = Check::read(&account.settings).unwrap();
    assert_eq!(
        (last.code, last.said.as_str(), last.passed()),
        (
            Some(1),
            "dotfiles: claude: signed in\ndotfiles: gh: not signed in",
            false
        )
    );
    // What the check said is in a file of the data directory, and in no table.
    assert!(read(&sandbox, "data/auth_check.out").starts_with("1\ndotfiles: claude"));

    // The person signs in. A tick that comes soon after the last check asks nothing, and
    // "Auth check" asks now.
    fs::write(sandbox.path("marks/signed"), "").unwrap();
    look(db, &account, false).await;
    assert_eq!(read(&sandbox, "marks/asked"), "asked\n");
    assert!(!message(db, errors::AUTH).await.is_empty());
    look(db, &account, true).await;
    assert_eq!(read(&sandbox, "marks/asked"), "asked\nasked\n");
    assert_eq!(open(db).await, []);
    let last = Check::read(&account.settings).unwrap();
    assert_eq!(
        (last.code, last.said.as_str(), last.passed()),
        (Some(0), "dotfiles: claude: signed in", true)
    );
    // A tick asks again when the last check is old.
    aged(
        &sandbox.path("data/auth_check.out"),
        Duration::from_secs(11 * 60),
    );
    look(db, &account, false).await;
    assert_eq!(read(&sandbox, "marks/asked"), "asked\nasked\nasked\n");
    // And a command that a person ran in a terminal is a reason to ask now.
    ran(db, &account, Command::Auth, 0).await;
    assert_eq!(read(&sandbox, "marks/asked").lines().count(), 4);

    // The file gives no check: m8r can't tell, and says nothing. A task that the file no
    // longer declares is the person's own.
    fs::remove_file(sandbox.path("marks/signed")).unwrap();
    look(db, &account, true).await;
    assert!(!message(db, errors::AUTH).await.is_empty());
    origin.say(&file(&sandbox, ""));
    origin.git(&checkout, &["pull", "--quiet"]);
    look(db, &account, false).await;
    assert_eq!(open(db).await, []);
    assert_eq!(Check::read(&account.settings), None);
    let listed = tasks::Model::list(db).await.unwrap();
    assert!(!listed[0].0.builtin);

    // With no dotfiles repo, nothing says anything of one.
    origin.say(&file(&sandbox, "auth_check = \"exit 1\"\n"));
    origin.git(&checkout, &["pull", "--quiet"]);
    look(db, &account, true).await;
    assert!(!message(db, errors::AUTH).await.is_empty());
    settle(db, "", &sandbox.path("git")).await;
    look(db, &account, false).await;
    assert_eq!(open(db).await, []);
    assert_eq!(Check::read(&account.settings), None);
    let record = record::Model::get(db).await.unwrap();
    assert!(dotfiles::State::of(&record, &account).await.is_none());
    assert_eq!(dotfiles::file(&record, &account).await, None);
}

#[tokio::test]
#[serial]
async fn m8r_runs_nothing_from_what_is_at_the_checkouts_place_and_isnt_the_checkout() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-something-else");
    let origin = Origin::new(&sandbox);
    origin.say(&file(
        &sandbox,
        "install = \"echo install >> {at}/ran\"\nupdate = \"echo update >> {at}/ran\"\n\
         auth_check = \"echo check >> {at}/ran\"\n",
    ));
    let repos_dir = sandbox.path("git");
    let checkout = repos_dir.join("dotfiles");
    origin.clone_to(&checkout);
    // The settings name another repo, whose checkout has the same name. The clone that's
    // there isn't that repo's, so m8r reads nothing of its file and runs nothing there.
    let source = origin.source();
    let other = sandbox.path("elsewhere/dotfiles.git");
    let other = other.to_string_lossy().into_owned();
    settle(db, &other, &repos_dir).await;
    let account = account(&sandbox, &boot.app_context, true);

    look(db, &account, true).await;
    set_up(db, &account).await;
    update(db, &account).await;
    let why = format!(
        "Something else is at the place of the dotfiles repo's checkout: {} is a clone of \
         {source}, and the settings name {other}. m8r reads nothing from it and runs nothing \
         there. Move it away, or name its repo in the settings.",
        checkout.display()
    );
    assert_eq!(message(db, errors::DOTFILES).await, why);
    assert_eq!(read(&sandbox, "marks/ran"), "");
    let record = record::Model::get(db).await.unwrap();
    assert_eq!(dotfiles::file(&record, &account).await, None);
    let state = dotfiles::State::of(&record, &account).await.unwrap();
    assert_eq!((state.dir, state.cloned), (Err(why), false));
    assert_eq!(state.file, None);

    // The settings name the clone's repo again, and a look takes the error back. Then
    // m8r runs what the file says.
    settle(db, &source, &repos_dir).await;
    look(db, &account, true).await;
    assert_eq!(open(db).await, []);
    set_up(db, &account).await;
    assert_eq!(read(&sandbox, "marks/ran"), "install\ncheck\n");

    // A directory that's no clone is the same.
    fs::remove_dir_all(checkout.join(".git")).unwrap();
    look(db, &account, true).await;
    set_up(db, &account).await;
    let why = message(db, errors::DOTFILES).await;
    assert!(why.contains("is no clone of a repo"), "{why}");
    assert_eq!(read(&sandbox, "marks/ran"), "install\ncheck\n");
}

#[tokio::test]
#[serial]
async fn a_command_that_m8r_runs_ends_at_its_time_limit() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("dotfiles-limit");
    let origin = Origin::new(&sandbox);
    origin.say(&file(&sandbox, "update = \"sleep 30\"\n"));
    settle(db, &origin.source(), &sandbox.path("git")).await;
    origin.clone_to(&sandbox.path("git/dotfiles"));
    let account = account(&sandbox, &boot.app_context, true);

    let limits = Limits {
        command: Duration::from_secs(1),
    };
    let mut stop = Stop::listen().unwrap();
    let started = std::time::Instant::now();
    let done = dotfiles::update(db, &account, limits, &mut stop).await;
    done.unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    let why = message(db, errors::UPDATE).await;
    assert!(why.contains("it passed the time limit of "), "{why}");
}
