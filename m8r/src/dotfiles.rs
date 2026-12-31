//! The dotfiles repo: the developer's environment, which sees to its tools itself.
//!
//! The settings record names a dotfiles repo. A file at its root, `m8r.toml`, says what m8r
//! needs to know of it: where the repos are, the commands that install the environment,
//! update it, sign its tools in, and check that they're signed in, which tools an agent can
//! be, and which tasks m8r keeps. Each command runs in a login shell of its own, as the
//! account (see `tools`). What a command does is the repo's own matter: m8r knows no tool.
//!
//! The checkout is `<repos_dir>/<the repo's name>`. It's no row of `repos`, and m8r reads
//! and runs what's there only while it's a clone of the settings' repo.
//!
//! Where m8r manages its account (see `settings::Managed`), it clones the repo and runs the
//! file's `install` (see `set_up`), and runs the file's `update` before runs start (see
//! `update`). Anywhere else it reads the file, if the checkout is there, and runs only the
//! check of the sign-ins.

use std::{
    fs::{self, TryLockError},
    io::{self, Read as _, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use loco_rs::prelude::*;
use serde::Deserialize;

use crate::{
    models::{errors, repos, settings as record, tasks, Checked},
    settings::Settings,
    tools::{self, Apart, End, Stop},
};

/// The file's name, at the root of the dotfiles repo.
pub const FILE: &str = "m8r.toml";

/// The longest name of a tool.
const NAME_LENGTH: usize = 64;

/// How much m8r keeps of what the check of the sign-ins prints, and of a commit's line, in
/// characters.
const CHECK_LENGTH: usize = 4000;
const COMMIT_LENGTH: usize = 200;

/// How much of what a failed command printed its error says, in characters.
const SAID_LENGTH: usize = 300;

/// How often a tick checks the sign-ins.
const CHECK_EVERY: Duration = Duration::from_secs(10 * 60);

/// How long the check of the sign-ins gets: it asks each tool, and some ask their service.
const CHECK_LIMIT: Duration = Duration::from_secs(60);

/// How long a command gets that m8r runs with nobody there: a clone or a pull of the
/// dotfiles repo, its `install`, or its `update`. The runs wait for it, so one that hangs
/// mustn't hold them for long.
const COMMAND_LIMIT: Duration = Duration::from_secs(60 * 60);

/// How long m8r waits before it tries again what failed: a clone or a pull of the dotfiles
/// repo, and its `install`, which holds the runs for as long as it takes.
const AGAIN: Duration = Duration::from_secs(10 * 60);
const INSTALL_AGAIN: Duration = Duration::from_secs(60 * 60);

/// The most that one such command prints. What it prints goes to a file of the data
/// directory, and one that prints without end would fill the disk before its time limit.
const PRINTED_LIMIT: u64 = 16 * 1024 * 1024;

/// How much of what such a command printed a page shows: its end.
const OUTPUT_BYTES: u64 = 64 * 1024;

/// The file in the checkout's `.git` that says that the file's `install` ran there and went
/// well. git leaves it alone, and it goes with the checkout.
const INSTALLED: &str = "m8r-installed";

/// The time that a command gets which m8r runs with nobody there: a clone or a pull of the
/// dotfiles repo, its `install`, or its `update`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub command: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            command: COMMAND_LIMIT,
        }
    }
}

/// What `m8r.toml` says. Only `repos_dir` is required.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    /// Where the repos are, and the checkout of the dotfiles repo with them.
    #[serde(default)]
    pub repos_dir: String,
    /// What installs the environment. m8r runs it in the checkout, after it clones the repo.
    pub install: Option<String>,
    /// What updates the environment. m8r runs it before runs start, and it decides itself
    /// whether there's something to do.
    pub update: Option<String>,
    /// What signs the tools in. It needs a person, so it runs in a terminal.
    pub auth: Option<String>,
    /// What succeeds when every tool is signed in.
    pub auth_check: Option<String>,
    /// The names of the tools that an agent can be.
    #[serde(default)]
    pub tools: Vec<String>,
    /// The tasks that m8r keeps by their names, with what the file says of each.
    #[serde(default)]
    pub tasks: Vec<tasks::Declared>,
}

/// One of the file's commands that a person starts in a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Install,
    Update,
    Auth,
}

impl Command {
    pub const ALL: [Self; 3] = [Self::Install, Self::Update, Self::Auth];

    /// The key that the file has for it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update => "update",
            Self::Auth => "auth",
        }
    }

    /// What its button says on the Tools page, and its terminal's name.
    #[must_use]
    pub const fn button(self) -> &'static str {
        match self {
            Self::Install => "Install",
            Self::Update => "Update",
            Self::Auth => "Auth",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|command| command.as_str() == text)
    }
}

/// A value of the file as m8r keeps it: with no space around it, and none if it's blank.
fn given(value: &mut Option<String>) {
    *value = value
        .take()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
}

/// A text on one line.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The end of a text on one line: `SAID_LENGTH` characters of it at most.
fn end_of(text: &str) -> String {
    let said: Vec<char> = one_line(text).chars().collect();
    let end = &said[said.len().saturating_sub(SAID_LENGTH)..];
    end.iter().collect()
}

impl File {
    /// Read the file's text, or say why m8r can't use it. A key that m8r doesn't know is
    /// an error that names it: a misspelled key would else do nothing, and nobody would
    /// know.
    ///
    /// # Errors
    /// What's wrong with the file, for the developer to fix.
    pub fn parse(text: &str) -> Checked<Self> {
        let mut file: Self = toml::from_str(text).map_err(|err| {
            let message = one_line(err.message());
            let Some(span) = err.span() else {
                return message;
            };
            let before = &text.as_bytes()[..span.start.min(text.len())];
            let line = before.iter().filter(|byte| **byte == b'\n').count() + 1;
            format!("Line {line}: {message}")
        })?;
        for value in [
            &mut file.install,
            &mut file.update,
            &mut file.auth,
            &mut file.auth_check,
        ] {
            given(value);
        }
        if file.repos_dir.trim().is_empty() {
            return Err(
                "It doesn't say where the repos are, and it must: repos_dir = \"~/git\"."
                    .to_string(),
            );
        }
        file.repos_dir =
            record::whole_place(&file.repos_dir).map_err(|why| format!("repos_dir: {why}"))?;
        let mut named: Vec<String> = Vec::new();
        for (index, task) in file.tasks.iter_mut().enumerate() {
            let problem = task.problem();
            let which = match task.name.as_str() {
                "" => format!("Task {}", index + 1),
                name => format!("Task \"{name}\""),
            };
            if let Some(problem) = problem {
                return Err(format!("{which}: {problem}"));
            }
            if named.contains(&task.name) {
                return Err(format!(
                    "Two tasks have the name \"{}\", and a name is one task.",
                    task.name
                ));
            }
            named.push(task.name.clone());
        }
        let mut names: Vec<String> = Vec::new();
        for name in &mut file.tools {
            *name = name.trim().to_string();
            let plain = name
                .chars()
                .all(|letter| letter.is_ascii_alphanumeric() || "-_.".contains(letter));
            let dots = name.chars().all(|letter| letter == '.');
            if name.is_empty() || !plain || dots || name.len() > NAME_LENGTH {
                return Err(format!(
                    "A tool's name is letters, digits, -, _ and ., and {NAME_LENGTH} \
                     characters at most. \"{name}\" isn't one."
                ));
            }
            if names.contains(name) {
                return Err(format!(
                    "tools names {name} two times, and a name is one tool."
                ));
            }
            names.push(name.clone());
        }
        Ok(file)
    }

    /// The file of the checkout at `dir`.
    ///
    /// # Errors
    /// Why m8r can't read the file or can't use it. A checkout with no file is one of
    /// these: a file that went away by mistake must not read as one that says nothing.
    pub fn read(dir: &Path) -> Checked<Self> {
        let path = dir.join(FILE);
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Err(format!(
                "The dotfiles repo has no {FILE}: {} isn't there. That file says what m8r \
                 needs to know of the repo.",
                path.display()
            )),
            Err(err) => Err(format!("m8r can't read {}: {err}", path.display())),
        }
    }

    /// The line of one of its commands, if the file gives it.
    #[must_use]
    pub fn command(&self, command: Command) -> Option<&str> {
        match command {
            Command::Install => self.install.as_deref(),
            Command::Update => self.update.as_deref(),
            Command::Auth => self.auth.as_deref(),
        }
    }
}

/// Who runs the commands, and where: m8r's settings, and the account's home.
#[derive(Debug, Clone)]
pub struct Account {
    pub settings: Settings,
    pub home: PathBuf,
}

impl Account {
    /// The account that this process runs as.
    ///
    /// # Errors
    /// When the `settings:` block is missing a key.
    pub fn of(ctx: &AppContext) -> Result<Self> {
        Ok(Self {
            settings: Settings::from_context(ctx)?,
            home: std::env::home_dir().unwrap_or_default(),
        })
    }
}

/// Where the dotfiles repo is cloned from, and the directory of its checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub source: String,
    pub dir: PathBuf,
}

impl Checkout {
    /// The checkout of the record's dotfiles repo, with the account's home at `home`. None:
    /// the record names no dotfiles repo.
    ///
    /// # Errors
    /// In the answer: why the repo's address names no checkout.
    #[must_use]
    pub fn of(record: &record::Model, home: &Path) -> Option<Checked<Self>> {
        let source = record.dotfiles_repo.trim();
        (!source.is_empty()).then(|| Self::at(source, &record.repos_dir, home))
    }

    fn at(source: &str, repos_dir: &str, home: &Path) -> Checked<Self> {
        let Some(name) = name_of(source) else {
            return Err(format!(
                "{NO_NAME}, and m8r can't tell the name of {source}."
            ));
        };
        Ok(Self {
            source: source.to_string(),
            dir: record::dir_of(repos_dir, name, home),
        })
    }

    /// Whether the checkout is there: its directory is a clone of this repo. `shell` starts
    /// `git`, which says where a clone came from, and `home` is the account's.
    ///
    /// # Errors
    /// In the answer: what's at the checkout's place that isn't the checkout. m8r runs what
    /// the checkout's file says, so it reads nothing from another repo's clone, and
    /// nothing from a directory that's no clone.
    pub async fn there(&self, shell: &str, home: &Path) -> Checked<bool> {
        if !self.dir.exists() {
            return Ok(false);
        }
        let dir = self.dir.display();
        let unused = "m8r reads nothing from it and runs nothing there.";
        // git would look in the directories above too, and answer for a clone that holds
        // this one.
        if !self.dir.join(".git").exists() {
            return Err(format!(
                "{SOMETHING_ELSE} {dir} is no clone of a repo. {unused} Move it away, or put \
                 the clone of {} there.",
                self.source
            ));
        }
        // Each address that the origin has. git pulls from the first one, and one question
        // for "the" address would give the last.
        let argv = [
            "git",
            "-C",
            &dir.to_string(),
            "config",
            "--get-regexp",
            r"^remote\.origin\.url$",
        ];
        let said = tools::run(shell, &argv.map(str::to_string), tools::ANSWER_LIMIT).await;
        let said = said.as_ref().ok().filter(|said| said.ok());
        // A login shell may print something of its own first. git's lines start with the key.
        let origins: Vec<&str> = said.map_or_else(Vec::new, |said| {
            let lines = said.stdout.lines();
            lines
                .filter_map(|line| line.strip_prefix("remote.origin.url "))
                .map(str::trim)
                .collect()
        });
        match origins[..] {
            [origin] if same_repo(origin, &self.source, home) => Ok(true),
            [origin] => Err(format!(
                "{SOMETHING_ELSE} {dir} is a clone of {origin}, and the settings name {}. \
                 {unused} Move it away, or name its repo in the settings.",
                self.source
            )),
            [] => Err(format!(
                "{SOMETHING_ELSE} git can't say where the clone in {dir} came from. {unused}"
            )),
            _ => Err(format!(
                "{SOMETHING_ELSE} the origin of the clone in {dir} has more than one address, \
                 so m8r can't tell which repo git pulls. {unused} Give the origin one address."
            )),
        }
    }
}

/// How the error starts that says that the checkout's place has something else.
const SOMETHING_ELSE: &str = "Something else is at the place of the dotfiles repo's checkout:";

/// Whether two addresses that `git clone` takes are one repo. Two paths of this machine are
/// one repo when they're one directory. Two addresses of another machine are one when
/// they're the same text, or the same project on a forge, which has an address for each
/// protocol.
fn same_repo(one: &str, other: &str, home: &Path) -> bool {
    match (local(one, home), local(other, home)) {
        (Some(one), Some(other)) => return one == other,
        (None, None) => {}
        _ => return false,
    }
    let plain = |text: &str| {
        let text = text.trim().trim_end_matches('/');
        text.strip_suffix(".git").unwrap_or(text).to_string()
    };
    if plain(one) == plain(other) {
        return true;
    }
    match (repos::project_url(one), repos::project_url(other)) {
        (Some(one), Some(other)) => one.eq_ignore_ascii_case(&other),
        _ => false,
    }
}

/// The path that git reads for `address`, if it reads one of this machine: a path as it is,
/// or the path of a `file://` address. None: git reads another `scheme://…` and `host:path`
/// as another machine's.
pub(crate) fn path_of(address: &str) -> Option<&str> {
    let address = address.trim();
    if let Some(rest) = address.strip_prefix("file://") {
        // After the host, which git doesn't read.
        return rest.find('/').map(|path| &rest[path..]);
    }
    // `host:path` has its colon before any slash.
    let first = address.split('/').next().unwrap_or_default();
    (!address.contains("://") && !first.contains(':')).then_some(address)
}

/// The directory that git reads for `address`, if that's a path of this machine (see
/// `path_of`). A path is from the account's `home`, where m8r runs git. As git does, this
/// takes a path without the `.git` that the directory has, when no directory has the path
/// itself.
fn local(address: &str, home: &Path) -> Option<PathBuf> {
    let dir = record::place(path_of(address)?, home);
    let mut with_git = dir.clone().into_os_string();
    with_git.push(".git");
    let with_git = PathBuf::from(with_git);
    let read = if dir.exists() || !with_git.exists() {
        dir
    } else {
        with_git
    };
    Some(repos::real(&read))
}

/// An address as m8r gives it to git. m8r quotes it for the shell, which then reads no `~`,
/// so a `~/` at its start is the `home` here.
pub(crate) fn for_git(address: &str, home: &Path) -> String {
    if address.starts_with("~/") {
        return record::place(address, home).to_string_lossy().into_owned();
    }
    address.to_string()
}

/// The name of the repo that `git clone` takes as `source`: its last part, without `.git`.
/// None: that's no name for a directory in `repos_dir`.
fn name_of(source: &str) -> Option<&str> {
    let source = source.trim_end_matches('/');
    let source = source.strip_suffix(".git").unwrap_or(source);
    let name = source.rsplit(['/', ':']).next()?;
    let real = !name.is_empty() && name != "." && name != ".." && !name.starts_with(['~', '-']);
    real.then_some(name)
}

/// What the file of the record's dotfiles repo says, where the checkout is there and m8r
/// can use its file. None: the record names no dotfiles repo, or m8r can't read its file
/// now.
pub async fn file(record: &record::Model, account: &Account) -> Option<File> {
    let checkout = Checkout::of(record, &account.home)?.ok()?;
    let there = checkout.there(&account.settings.shell, &account.home);
    if there.await != Ok(true) {
        return None;
    }
    File::read(&checkout.dir).ok()
}

/// What each task of the file leaves to the pages: whether the file says its schedule, and
/// whether it says if the task is enabled. The pages show a field closed that the file
/// says. None: the file declares no task with the `name`, or m8r can't read it.
pub async fn task_says(
    record: &record::Model,
    account: &Account,
    name: &str,
) -> Option<(bool, bool)> {
    let file = file(record, account).await?;
    let task = file.tasks.iter().find(|task| task.name == name)?;
    Some((task.schedule.is_some(), task.enabled.is_some()))
}

/// The line that a terminal runs for one of the file's commands: the command as the file
/// gives it, and for `install`, in the checkout. Or why there's none to run.
pub async fn line(record: &record::Model, account: &Account, command: Command) -> Checked<String> {
    let Some(file) = file(record, account).await else {
        return Err(format!(
            "m8r can't read the {FILE} of the dotfiles repo now, so it has no command to run."
        ));
    };
    let Some(line) = file.command(command) else {
        return Err(format!(
            "The {FILE} of the dotfiles repo gives no {} command.",
            command.as_str()
        ));
    };
    if command != Command::Install {
        return Ok(line.to_string());
    }
    let checkout = Checkout::of(record, &account.home).and_then(Result::ok);
    let dir = checkout.map(|checkout| checkout.dir).unwrap_or_default();
    Ok(format!(
        "cd {} && {line}",
        tools::quote(&dir.to_string_lossy())
    ))
}

/// How the dotfiles repo is, for the Tools page.
#[derive(Debug)]
pub struct State {
    pub source: String,
    /// The directory of the checkout, or why there's none: the repo's address gives it no
    /// name, or something else is at its place.
    pub dir: Checked<PathBuf>,
    pub cloned: bool,
    /// The commit that the checkout is at: what `git log` says of it in one line.
    pub commit: String,
    /// What the checkout's file says, or why m8r can't use it. None: there's no checkout.
    pub file: Option<Checked<File>>,
}

impl State {
    /// None: the record names no dotfiles repo.
    pub async fn of(record: &record::Model, account: &Account) -> Option<Self> {
        let none = |source: String, dir| Self {
            source,
            dir,
            cloned: false,
            commit: String::new(),
            file: None,
        };
        let checkout = match Checkout::of(record, &account.home)? {
            Ok(checkout) => checkout,
            Err(why) => return Some(none(record.dotfiles_repo.trim().to_string(), Err(why))),
        };
        let shell = &account.settings.shell;
        match checkout.there(shell, &account.home).await {
            Ok(true) => {}
            Ok(false) => return Some(none(checkout.source, Ok(checkout.dir))),
            Err(why) => return Some(none(checkout.source, Err(why))),
        }
        let line = format!(
            "git -C {} log -1 --format='%h %s (%cr)'",
            tools::quote(&checkout.dir.to_string_lossy())
        );
        let said = tools::ask(shell, &line, &account.home, tools::ANSWER_LIMIT, None).await;
        let commit = said
            .ok()
            .filter(tools::Output::ok)
            .map(|said| first_line(&said.stdout, COMMIT_LENGTH))
            .unwrap_or_default();
        Some(Self {
            file: Some(File::read(&checkout.dir)),
            source: checkout.source,
            dir: Ok(checkout.dir),
            cloned: true,
            commit,
        })
    }
}

/// The last check of the sign-ins: what the file's `auth_check` said. m8r keeps it in a
/// file of the data directory, and in no table: it's what a command said a moment ago.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub at: SystemTime,
    /// The command's exit status. None: it gave no answer.
    pub code: Option<i32>,
    /// What it printed, or why it gave no answer.
    pub said: String,
}

impl Check {
    /// The last check. None: there was none.
    #[must_use]
    pub fn read(settings: &Settings) -> Option<Self> {
        let path = settings.auth_check_file();
        let text = fs::read_to_string(&path).ok()?;
        let at = fs::metadata(&path).and_then(|file| file.modified()).ok()?;
        let (code, said) = text.split_once('\n').unwrap_or((&text, ""));
        Some(Self {
            at,
            code: code.trim().parse().ok(),
            said: said.to_string(),
        })
    }

    /// Whether every tool is signed in, as the check says.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.code == Some(0)
    }

    /// Keep a check: the exit status on the first line, and then what the command said. A
    /// whole file takes the place of the one before, so nothing reads half a check.
    fn keep(settings: &Settings, code: Option<i32>, said: &str) -> io::Result<()> {
        let path = settings.auth_check_file();
        let new = path.with_extension("new");
        let code = code.map_or_else(|| "-".to_string(), |code| code.to_string());
        fs::write(&new, format!("{code}\n{said}"))?;
        fs::rename(new, path)
    }
}

/// What the install and the update that m8r last ran by itself printed: the end of each.
#[must_use]
pub fn printed(settings: &Settings) -> (String, String) {
    (
        read_end(&settings.install_file()),
        read_end(&settings.update_file()),
    )
}

/// The end of the file at `path`: `OUTPUT_BYTES` of it at most. Blank with no file.
fn read_end(path: &Path) -> String {
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let length = file.metadata().map(|file| file.len()).unwrap_or_default();
    let _ = file.seek(SeekFrom::Start(length.saturating_sub(OUTPUT_BYTES)));
    let mut bytes = Vec::new();
    let _ = file.take(OUTPUT_BYTES).read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The first line of `text` that says something: `length` characters of it at most.
fn first_line(text: &str, length: usize) -> String {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty());
    line.unwrap_or_default().chars().take(length).collect()
}

/// How the errors of the dotfiles repo start that say that there's no checkout: its
/// address gives it no name, m8r couldn't clone it, or something else is at its place (see
/// `SOMETHING_ELSE`).
const NO_NAME: &str = "The checkout of the dotfiles repo has the repo's name";
const CLONE_FAILED: &str = "m8r couldn't clone the dotfiles repo";

/// What the error says when m8r couldn't clone the dotfiles repo, before the reason.
fn clone_failed(checkout: &Checkout) -> String {
    format!("{CLONE_FAILED} {}:", checkout.source)
}

/// What the file's error says: why m8r can't use the file, and what puts that right.
fn unusable(why: &str, managed: bool) -> String {
    let why = why.trim_end_matches('.');
    if managed {
        format!(
            "{why}. Until m8r can use the file, the tasks are as they were, and m8r runs \
             none of the file's commands. Push the fix: m8r pulls the repo every {} minutes \
             until it can use the file.",
            AGAIN.as_secs() / 60
        )
    } else {
        format!("{why}. Put the file right in the checkout.")
    }
}

/// The tasks that the file declares are the builtin ones, and what m8r can't keep of them
/// is an error.
async fn declare(db: &DatabaseConnection, declared: &[tasks::Declared]) -> Result<()> {
    let problems = tasks::Model::declare(db, declared).await?;
    let problem = (!problems.is_empty()).then(|| {
        format!(
            "{} m8r keeps each of these as it was, until {FILE} is right.",
            problems.join(" ")
        )
    });
    Ok(errors::Model::set(db, errors::FILE_TASKS, problem.as_deref()).await?)
}

/// Look at the dotfiles repo, as a tick does: read the file, take its place for the repos,
/// keep its tasks, and check the sign-ins if nobody checked them lately. With `all`, check
/// them now. Each error that this raises, it clears too.
///
/// # Errors
/// When a query fails, or the data directory can't be written.
pub async fn look(db: &DatabaseConnection, account: &Account, all: bool) -> Result<()> {
    let settings = &account.settings;
    let record = record::Model::get(db).await?;
    fs::create_dir_all(&settings.data)?;
    let Some(checkout) = Checkout::of(&record, &account.home) else {
        // No dotfiles repo: nothing says anything of one.
        for subject in [
            errors::DOTFILES,
            errors::FILE,
            errors::INSTALL,
            errors::UPDATE,
            errors::AUTH,
        ] {
            errors::Model::clear(db, subject).await?;
        }
        let _ = fs::remove_file(settings.auth_check_file());
        return declare(db, &[]).await;
    };
    if !settings.managed {
        // Only what m8r runs by itself raises these, and it runs nothing here.
        errors::Model::clear(db, errors::INSTALL).await?;
        errors::Model::clear(db, errors::UPDATE).await?;
    }
    let checkout = match checkout {
        Ok(checkout) => checkout,
        Err(why) => {
            errors::Model::raise(db, errors::DOTFILES, &why, None).await?;
            return Ok(());
        }
    };
    match checkout.there(&settings.shell, &account.home).await {
        Ok(true) => errors::Model::clear(db, errors::DOTFILES).await?,
        Ok(false) => {
            // A repo that isn't cloned yet is nothing wrong: where m8r manages the account,
            // the tick clones it. What m8r said of a clone of this repo that failed stays.
            let open = errors::Model::open_of(db, errors::DOTFILES).await?;
            let failed =
                open.is_some_and(|open| open.message.starts_with(&clone_failed(&checkout)));
            if !settings.managed || !failed {
                errors::Model::clear(db, errors::DOTFILES).await?;
            }
            errors::Model::clear(db, errors::FILE).await?;
            errors::Model::clear(db, errors::AUTH).await?;
            let _ = fs::remove_file(settings.auth_check_file());
            return Ok(());
        }
        Err(why) => {
            errors::Model::raise(db, errors::DOTFILES, &why, None).await?;
            errors::Model::clear(db, errors::FILE).await?;
            return Ok(());
        }
    }
    let file = match File::read(&checkout.dir) {
        Ok(file) => file,
        Err(why) => {
            let problem = unusable(&why, settings.managed);
            errors::Model::raise(db, errors::FILE, &problem, None).await?;
            return Ok(());
        }
    };
    if file.repos_dir != record.repos_dir {
        if let Err(why) = record::Model::keep_repos_in(db, &file.repos_dir).await? {
            let problem = cant_place(&file.repos_dir, &why);
            errors::Model::raise(db, errors::FILE, &problem, None).await?;
            return Ok(());
        }
        // The checkout's place is in the repos dir, so it went with it. Then this file was
        // the last thing that m8r read at the old place: where it manages the account, the
        // next tick clones the repo at the new one.
        let now = Checkout::at(&checkout.source, &file.repos_dir, &account.home);
        if !now.is_ok_and(|now| repos::real(&now.dir) == repos::real(&checkout.dir)) {
            errors::Model::clear(db, errors::FILE).await?;
            return Ok(());
        }
    }
    errors::Model::clear(db, errors::FILE).await?;
    declare(db, &file.tasks).await?;
    // Before the install that m8r runs by itself, the check would only say that nothing
    // is there. The install ends with a check (see `set_up`).
    let installed = checkout.dir.join(".git").join(INSTALLED).exists();
    let tried = mark(settings, "install").exists();
    if settings.managed && file.install.is_some() && !installed && !tried {
        return Ok(());
    }
    check(db, account, &file, all).await
}

/// What the file's error says when the record can't take the file's place for the repos.
fn cant_place(repos_dir: &str, why: &str) -> String {
    format!("{FILE} says that the repos are in {repos_dir}, and m8r can't take that: {why}")
}

/// Check the sign-ins with the file's `auth_check`, if the last check is older than
/// `CHECK_EVERY`, or with `all`, now. A check that fails is an error until one passes.
async fn check(db: &DatabaseConnection, account: &Account, file: &File, all: bool) -> Result<()> {
    let settings = &account.settings;
    let Some(line) = &file.auth_check else {
        let _ = fs::remove_file(settings.auth_check_file());
        return Ok(errors::Model::clear(db, errors::AUTH).await?);
    };
    let last = Check::read(settings);
    let fresh = |last: &Check| last.at.elapsed().is_ok_and(|ago| ago < CHECK_EVERY);
    if !all && last.as_ref().is_some_and(fresh) {
        return Ok(());
    }
    let asked = tools::ask(&settings.shell, line, &account.home, CHECK_LIMIT, None).await;
    let (code, said) = match asked {
        Ok(said) => {
            let text = format!("{}\n{}", said.stdout.trim(), said.stderr.trim());
            (said.code, text.trim().chars().take(CHECK_LENGTH).collect())
        }
        Err(err) => (None, err.to_string()),
    };
    Check::keep(settings, code, &said)?;
    let problem = (code != Some(0)).then(|| {
        let said = match end_of(&said).as_str() {
            "" => "It said nothing".to_string(),
            said => format!("It said: {said}"),
        };
        format!(
            "The auth check of the dotfiles repo fails, so a tool isn't signed in, or isn't \
             there. {}. Open Tools, and choose Auth.",
            said.trim_end_matches('.')
        )
    });
    Ok(errors::Model::set(db, errors::AUTH, problem.as_deref()).await?)
}

/// Where m8r keeps that one of its own steps failed, or was tried: the file's time says
/// when, and its text says for which repo. Another repo is another try.
fn mark(settings: &Settings, step: &str) -> PathBuf {
    settings.data.join("dotfiles").join(step)
}

/// Whether the `step` was marked for the repo `source` less than `within` ago.
fn marked_lately(settings: &Settings, step: &str, source: &str, within: Duration) -> bool {
    let mark = mark(settings, step);
    let same = fs::read_to_string(&mark).is_ok_and(|text| text == source);
    let since = fs::metadata(&mark).and_then(|file| file.modified());
    same && since.is_ok_and(|at| at.elapsed().is_ok_and(|ago| ago < within))
}

fn set_mark(settings: &Settings, step: &str, source: &str) -> io::Result<()> {
    let mark = mark(settings, step);
    mark.parent().map_or(Ok(()), fs::create_dir_all)?;
    fs::write(mark, source)
}

fn drop_mark(settings: &Settings, step: &str) {
    let _ = fs::remove_file(mark(settings, step));
}

/// Whether m8r runs a step by itself now: a clone or a pull of the dotfiles repo, its
/// `install` or its `update`. A restart would end it, so `task runs` says so to the host.
/// The step's lock goes with its process, so a step that died leaves none.
#[must_use]
pub fn in_progress(settings: &Settings) -> bool {
    let held = |lock: fs::File| matches!(lock.try_lock_shared(), Err(TryLockError::WouldBlock));
    fs::File::open(settings.step_lock_file()).is_ok_and(held)
}

/// How a step that m8r ran by itself ended.
enum Step {
    Done,
    /// Why it failed, with no full stop.
    Failed(String),
    /// m8r was told to stop.
    Stopped,
}

/// Why a command failed, or nothing if it didn't.
fn problem(end: &End, limit: Duration) -> Option<String> {
    match end {
        End::Exited(Some(0)) => None,
        End::Exited(Some(127)) => Some("the command wasn't found (exit status 127)".to_string()),
        End::Exited(Some(code)) => Some(format!("it exited with status {code}")),
        End::Exited(None) => Some("a signal killed it".to_string()),
        End::TimedOut => Some(format!(
            "it passed the time limit of {} minutes",
            limit.as_secs().div_ceil(60)
        )),
        End::PrintedTooMuch => Some(format!(
            "it printed more than {} MiB",
            PRINTED_LIMIT / (1024 * 1024)
        )),
        End::Interrupted => Some("m8r stopped".to_string()),
    }
}

/// Run `line` in `dir` with nobody there, as a step that the `log` keeps: it gets `limit`,
/// git and ssh ask nothing (see `tools::unattended_git`), and a `stop` of m8r ends it.
async fn step(
    account: &Account,
    line: &str,
    dir: &Path,
    log: &mut Log,
    limit: Duration,
    stop: &mut Stop,
) -> Step {
    if stop.came() {
        return Step::Stopped;
    }
    // Held until the step ends (see `in_progress`). The command doesn't get it.
    let lock = fs::File::create(account.settings.step_lock_file());
    let _held = lock.and_then(|lock| lock.lock().map(|()| lock));
    log.say(&format!("$ {line}"));
    let from = log.length();
    let apart = Apart {
        output: &log.file,
        limit,
        most: Some(PRINTED_LIMIT),
        stop,
    };
    let env = tools::unattended_git();
    let end = tools::run_line(&account.settings.shell, line, dir, apart, &env).await;
    let why = match end {
        Ok(End::Interrupted) => return Step::Stopped,
        Ok(end) => problem(&end, limit),
        Err(err) => Some(format!("m8r couldn't start it ({err})")),
    };
    let Some(why) = why else {
        return Step::Done;
    };
    let said = log.said_since(from);
    log.say(&format!("Failed: {why}."));
    Step::Failed(match said.as_str() {
        "" => why,
        said => format!("{why}: {said}"),
    })
}

/// Clone the dotfiles repo to its checkout's place, as a repo's clone goes (see
/// `repos::clone_to`): a directory at that place is never half a clone, also after a clone
/// that the machine cut off.
async fn clone(
    account: &Account,
    checkout: &Checkout,
    log: &mut Log,
    limit: Duration,
    stop: &mut Stop,
) -> Step {
    let dir = &checkout.dir;
    let Some(part) = repos::cloning(dir) else {
        return Step::Failed(format!(
            "its checkout would be {}, and m8r keeps such a name for the clones that are in \
             progress. Give the repo another name",
            dir.display()
        ));
    };
    // Only the tick that holds the run lock clones it, so a clone that was cut off left
    // this.
    let left = match fs::symlink_metadata(&part) {
        Ok(left) if left.is_dir() => fs::remove_dir_all(&part),
        Ok(_) => fs::remove_file(&part),
        Err(_) => Ok(()),
    };
    if let Err(err) = left {
        return Step::Failed(format!(
            "a clone that was cut off left {}, and m8r couldn't remove it ({err})",
            part.display()
        ));
    }
    if let Err(err) = dir.parent().map_or(Ok(()), fs::create_dir_all) {
        return Step::Failed(format!("m8r couldn't make its directory ({err})"));
    }
    let source = for_git(&checkout.source, &account.home);
    let line = repos::clone_to(&source, &part, dir);
    step(account, &line, &account.home, log, limit, stop).await
}

/// Pull the checkout: only what git takes without force, and only from `origin`, which is
/// the repo that m8r looked at.
async fn pull(
    account: &Account,
    checkout: &Checkout,
    log: &mut Log,
    limit: Duration,
    stop: &mut Stop,
) -> Step {
    let dir = tools::quote(&checkout.dir.to_string_lossy());
    let line = format!("git -C {dir} pull --ff-only origin");
    step(account, &line, &account.home, log, limit, stop).await
}

/// See that the account has the environment of the dotfiles repo, where m8r manages the
/// account: clone the repo if its checkout isn't there, and run the file's `install` in a
/// checkout where it hasn't gone well yet. What fails is an error, and m8r tries again
/// after a time: a clone after `AGAIN`, and an `install` after `INSTALL_AGAIN`, with a pull
/// before it. While m8r can't use the checkout's file, it pulls the repo every `AGAIN`, so
/// a fix that's pushed gets here: the file's own `update` is what m8r can't read then.
///
/// Only the tick that holds the run lock calls this, before it starts a run: a run waits
/// for its environment, and a restart waits for an install as it waits for a run. A `stop`
/// of m8r ends the command in progress, and the next tick starts again.
///
/// # Errors
/// When a query fails, or a file of the data directory can't be written.
pub async fn set_up(
    db: &DatabaseConnection,
    account: &Account,
    limits: Limits,
    stop: &mut Stop,
) -> Result<()> {
    let settings = &account.settings;
    if !settings.managed {
        return Ok(());
    }
    let record = record::Model::get(db).await?;
    // What's wrong with the checkout's place, a look says.
    let Some(Ok(mut checkout)) = Checkout::of(&record, &account.home) else {
        return Ok(());
    };
    let Ok(there) = checkout.there(&settings.shell, &account.home).await else {
        return Ok(());
    };
    fs::create_dir_all(&settings.data)?;
    let source = checkout.source.clone();
    let mut log = None;
    if !there {
        if marked_lately(settings, "clone", &source, AGAIN) {
            return Ok(());
        }
        let log = Log::started(&mut log, &settings.install_file())?;
        match clone(account, &checkout, log, limits.command, stop).await {
            Step::Stopped => return Ok(()),
            Step::Failed(why) => {
                tracing::warn!(from = source, why, "m8r couldn't clone the dotfiles repo");
                set_mark(settings, "clone", &source)?;
                let problem = format!(
                    "{} {}. m8r tries again in {} minutes.",
                    clone_failed(&checkout),
                    why.trim_end_matches('.'),
                    AGAIN.as_secs() / 60
                );
                errors::Model::raise(db, errors::DOTFILES, &problem, None).await?;
                return Ok(());
            }
            Step::Done => {
                tracing::info!(from = source, "m8r cloned the dotfiles repo");
                drop_mark(settings, "clone");
                errors::Model::clear(db, errors::DOTFILES).await?;
            }
        }
    }
    let fresh = !there;

    // After an install that failed, m8r waits, and then pulls before it reads the file: a
    // fix that's pushed must be what the next try runs.
    let failed =
        !checkout.dir.join(".git").join(INSTALLED).exists() && mark(settings, "install").exists();
    if !fresh && failed {
        if marked_lately(settings, "install", &source, INSTALL_AGAIN) {
            return Ok(());
        }
        let log = Log::started(&mut log, &settings.install_file())?;
        if let Step::Stopped = pull(account, &checkout, log, limits.command, stop).await {
            return Ok(());
        }
    }

    let file = match File::read(&checkout.dir) {
        Ok(file) => file,
        Err(why) => {
            errors::Model::raise(db, errors::FILE, &unusable(&why, true), None).await?;
            if !fresh && !marked_lately(settings, "pull", &source, AGAIN) {
                set_mark(settings, "pull", &source)?;
                let log = Log::started(&mut log, &settings.install_file())?;
                // What comes of it, the next tick reads.
                pull(account, &checkout, log, limits.command, stop).await;
            }
            return Ok(());
        }
    };
    drop_mark(settings, "pull");

    if file.repos_dir != record.repos_dir {
        // A look takes the file's place for the repos, and the next tick clones the repo
        // there. Nothing leads to a clone that m8r made a moment ago, so that one moves.
        if !fresh {
            return Ok(());
        }
        if let Err(why) = record::Model::keep_repos_in(db, &file.repos_dir).await? {
            let problem = cant_place(&file.repos_dir, &why);
            errors::Model::raise(db, errors::FILE, &problem, None).await?;
            return Ok(());
        }
        match moved(&checkout, &file.repos_dir, &account.home) {
            Ok(now) => checkout = now,
            Err(why) => {
                errors::Model::raise(db, errors::DOTFILES, &why, None).await?;
                return Ok(());
            }
        }
    }

    let installed = checkout.dir.join(".git").join(INSTALLED);
    if installed.exists() {
        return Ok(());
    }
    let Some(line) = &file.install else {
        return Ok(errors::Model::clear(db, errors::INSTALL).await?);
    };
    let log = Log::started(&mut log, &settings.install_file())?;
    let why = match step(account, line, &checkout.dir, log, limits.command, stop).await {
        Step::Stopped => return Ok(()),
        Step::Failed(why) => Some(why),
        // m8r must know that it ran, or it would run again at each tick.
        Step::Done => fs::write(&installed, "").err().map(|err| {
            format!(
                "it went well, and m8r couldn't write {} to say so ({err})",
                installed.display()
            )
        }),
    };
    let Some(why) = why else {
        tracing::info!(from = source, "m8r ran the install of the dotfiles repo");
        drop_mark(settings, "install");
        errors::Model::clear(db, errors::INSTALL).await?;
        // The tools are there now, so this is the first check that can pass.
        return check(db, account, &file, true).await;
    };
    tracing::warn!(
        from = source,
        why,
        "The install of the dotfiles repo failed"
    );
    set_mark(settings, "install", &source)?;
    // What the install did get done may be enough for the tools.
    check(db, account, &file, true).await?;
    let problem = format!(
        "The install command of the dotfiles repo failed: {}. m8r pulls the repo and tries \
         again in {} minutes. To run it now, open Tools, and choose Install.",
        why.trim_end_matches('.'),
        INSTALL_AGAIN.as_secs() / 60
    );
    Ok(errors::Model::raise(db, errors::INSTALL, &problem, None).await?)
}

/// Move the checkout that m8r made a moment ago to the `repos_dir` that its file says. It
/// gives the checkout where it is now, or why it stays.
fn moved(checkout: &Checkout, repos_dir: &str, home: &Path) -> Checked<Checkout> {
    let now = Checkout::at(&checkout.source, repos_dir, home)?;
    // Two ways to write one directory are no move.
    if repos::real(&now.dir) == repos::real(&checkout.dir) {
        return Ok(now);
    }
    if now.dir.exists() {
        return Err(format!(
            "{FILE} says that the repos are in {repos_dir}, and {} is there already, so the \
             checkout can't move there from {}. Move one of them away.",
            now.dir.display(),
            checkout.dir.display()
        ));
    }
    let made = now.dir.parent().map_or(Ok(()), fs::create_dir_all);
    if let Err(err) = made.and_then(|()| fs::rename(&checkout.dir, &now.dir)) {
        return Err(format!(
            "{FILE} says that the repos are in {repos_dir}, and m8r couldn't move the \
             checkout to {}: {err}.",
            now.dir.display()
        ));
    }
    Ok(now)
}

/// Run the file's `update` with nobody there, where m8r manages the account. The tick
/// that holds the run lock calls this before it starts runs, so an update changes nothing
/// under a run. The command decides itself whether there's something to do: m8r keeps no
/// time for it. One that fails is an error until one goes well, and the runs start all the
/// same.
///
/// # Errors
/// When a query fails, or a file of the data directory can't be written.
pub async fn update(
    db: &DatabaseConnection,
    account: &Account,
    limits: Limits,
    stop: &mut Stop,
) -> Result<()> {
    let settings = &account.settings;
    if !settings.managed {
        return Ok(());
    }
    let record = record::Model::get(db).await?;
    // With no file, a look says what's wrong.
    let Some(file) = file(&record, account).await else {
        return Ok(());
    };
    let Some(line) = &file.update else {
        return Ok(errors::Model::clear(db, errors::UPDATE).await?);
    };
    fs::create_dir_all(&settings.data)?;
    let mut log = Log::start(&settings.update_file())?;
    let problem = match step(account, line, &account.home, &mut log, limits.command, stop).await {
        Step::Stopped => return Ok(()),
        Step::Done => None,
        Step::Failed(why) => Some(format!(
            "The update command of the dotfiles repo failed before the runs started: {}. \
             The runs started all the same. To run it in a terminal, open Tools, and choose \
             Update.",
            why.trim_end_matches('.')
        )),
    };
    Ok(errors::Model::set(db, errors::UPDATE, problem.as_deref()).await?)
}

/// A person ran `command` in a terminal, and it ended with `exit_status`. One that went
/// well ends its error, and an `install` that went well is the one that m8r waits for (see
/// `set_up`). Then m8r checks the sign-ins.
///
/// # Errors
/// When a query fails.
pub async fn ran(
    db: &DatabaseConnection,
    account: &Account,
    command: Command,
    exit_status: Option<i32>,
) -> Result<()> {
    let settings = &account.settings;
    if exit_status == Some(0) {
        match command {
            Command::Install => {
                let record = record::Model::get(db).await?;
                let checkout = Checkout::of(&record, &account.home).and_then(Result::ok);
                if let Some(checkout) = checkout {
                    let _ = fs::write(checkout.dir.join(".git").join(INSTALLED), "");
                }
                drop_mark(settings, "install");
                errors::Model::clear(db, errors::INSTALL).await?;
            }
            Command::Update => errors::Model::clear(db, errors::UPDATE).await?,
            Command::Auth => {}
        }
    }
    look(db, account, true).await
}

/// What a command that m8r runs by itself says: the file that keeps it.
struct Log {
    path: PathBuf,
    file: fs::File,
}

impl Log {
    /// A new log at `path`: it has the last time only.
    fn start(path: &Path) -> io::Result<Self> {
        fs::File::create(path)?;
        let mut log = Self {
            path: path.to_path_buf(),
            file: fs::File::options().append(true).open(path)?,
        };
        log.say(
            &chrono::Local::now()
                .format("%Y-%m-%d %H:%M:%S %:z")
                .to_string(),
        );
        Ok(log)
    }

    /// The log in `kept`, which starts at `path` if there's none yet. So what runs several
    /// steps keeps them in one log, and writes none when it runs nothing.
    fn started<'a>(kept: &'a mut Option<Self>, path: &Path) -> io::Result<&'a mut Self> {
        match kept {
            Some(log) => Ok(log),
            None => Ok(kept.insert(Self::start(path)?)),
        }
    }

    fn say(&mut self, line: &str) {
        let _ = writeln!(self.file, "{line}");
    }

    fn length(&self) -> u64 {
        self.file
            .metadata()
            .map(|file| file.len())
            .unwrap_or_default()
    }

    /// The end of what the log got after its first `from` bytes, on one line.
    fn said_since(&self, from: u64) -> String {
        let mut bytes = Vec::new();
        if let Ok(mut file) = fs::File::open(&self.path) {
            let length = self.length();
            let start = from.max(length.saturating_sub(OUTPUT_BYTES));
            let _ = file.seek(SeekFrom::Start(start));
            let _ = file.read_to_end(&mut bytes);
        }
        end_of(&String::from_utf8_lossy(&bytes))
    }
}
