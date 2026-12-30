//! The dotfiles repo, and the tools: m8r's own, and the ones that the repo declares.
//!
//! The settings record names a dotfiles repo. A file at its root, `m8r.toml`, says what m8r
//! does with it: where the repos are, which command installs the dotfiles, which tools
//! there are, and which tasks. A tool is a name, and the commands that install it, update
//! it, ask its version, sign it in, and ask whether it's signed in. Each command runs in a
//! login shell of its own, as the account (see `tools`).
//!
//! m8r knows some tools by itself (see `builtin`). The file changes one of them by its
//! name, and adds its own.
//!
//! The checkout is `<repos_dir>/<the repo's name>`. It's no row of `repos`, and m8r reads
//! and runs what's there only while it's a clone of the settings' repo.
//!
//! m8r clones, installs and updates only where it manages its account (see
//! `settings::Managed`). Anywhere else it reads the file, if the checkout is there, and asks
//! each tool how it is.
//!
//! The update of them all is the run of m8r's own task (see `tasks::UPDATE_TOOLS`), which
//! says when it comes.
//!
//! With no dotfiles repo, m8r has only its own tools.

use std::{
    fs,
    io::{self, Read as _, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use chrono::{Local, Utc};
use jiff::Zoned;
use loco_rs::prelude::*;
use serde::Deserialize;
use tokio::task::JoinSet;

use crate::{
    models::{errors, repos, settings as record, tasks, tools as rows, Checked},
    settings::Settings,
    tasks::tick,
    tools::{self, Apart, End, Stop},
};

/// The file's name, at the root of the dotfiles repo.
pub const FILE: &str = "m8r.toml";

/// The longest name of a tool.
const NAME_LENGTH: usize = 64;

/// How much m8r keeps of what a tool's `version` and `status` commands print, in
/// characters.
const VERSION_LENGTH: usize = 200;
const STATUS_LENGTH: usize = 2000;

/// How much of what a failed command printed its error says, in characters.
const SAID_LENGTH: usize = 300;

/// How often a tick asks a tool how it is.
const CHECK_EVERY: chrono::Duration = chrono::Duration::minutes(10);

/// How long one command of an update gets with nobody there, and how long they all get.
/// A run waits for the update, so a command that hangs mustn't hold the runs for long.
const COMMAND_LIMIT: Duration = Duration::from_secs(20 * 60);
const UPDATE_LIMIT: Duration = Duration::from_secs(60 * 60);

/// An update in a terminal, and a tool's command from its button, have no time limit: a
/// person is there. One that holds on for longer than this is an error until it ends,
/// because it holds the runs or the next updates back, and the person may have left.
const HELD_LONG: Duration = Duration::from_secs(90 * 60);

/// The most that one command of an update prints with nobody there. An update's output is
/// some kilobytes, and what a command prints goes to a file of the data directory: one
/// that prints without end would fill the disk before its time limit.
const PRINTED_LIMIT: u64 = 16 * 1024 * 1024;

/// The time that an update gets with nobody there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// For one command.
    pub command: Duration,
    /// For all of the update. After it, no command starts.
    pub update: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            command: COMMAND_LIMIT,
            update: UPDATE_LIMIT,
        }
    }
}

/// How much of the last update's output a page shows: its end.
const OUTPUT_BYTES: u64 = 64 * 1024;

/// What `m8r.toml` says. Every key is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    /// Where the repos are. It wins over the settings record's.
    pub repos_dir: Option<String>,
    /// What installs the dotfiles. It runs in the checkout after each pull.
    pub install: Option<String>,
    #[serde(default)]
    pub tools: Vec<Tool>,
    /// The tasks that m8r keeps by their names, with what the file says of each.
    #[serde(default)]
    pub tasks: Vec<tasks::Declared>,
}

/// m8r's own file: the tools that it knows by itself, in the file's format.
const BUILTIN: &str = include_str!("builtin.toml");

/// The tools that m8r knows by itself. The file of a dotfiles repo changes one of them by
/// its name (see `File::with`). Only the tests' settings leave them out.
///
/// # Panics
/// When m8r's own file is wrong, which a test would find.
#[must_use]
pub fn builtin(settings: &Settings) -> Vec<Tool> {
    if !settings.builtin_tools {
        return Vec::new();
    }
    let file = File::parse(BUILTIN).expect("m8r's own tools are a file that m8r can use");
    file.tools
}

/// A tool that the file declares: its name and its commands. Only the name is required.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    #[serde(default)]
    pub name: String,
    /// What installs it. It runs when `version` fails.
    pub install: Option<String>,
    /// What updates it. Without it, `install` runs again.
    pub update: Option<String>,
    /// What prints its version. A failure means that the tool isn't installed. No answer
    /// in time means that m8r can't tell.
    pub version: Option<String>,
    /// What signs it in. It needs a person, so it runs in a terminal.
    pub login: Option<String>,
    /// What signs it in with a token, which it reads on stdin. `M8R_HOST` in its
    /// environment is the host that the token is for.
    pub token: Option<String>,
    /// What succeeds when it's signed in.
    pub status: Option<String>,
}

/// One of a tool's commands that m8r runs for its effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Install,
    Update,
    Login,
}

impl Command {
    /// The key that the file has for it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update => "update",
            Self::Login => "login",
        }
    }

    /// What its button says on the Tools page.
    #[must_use]
    pub const fn button(self) -> &'static str {
        match self {
            Self::Install => "Install",
            Self::Update => "Update",
            Self::Login => "Sign in",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Install, Self::Update, Self::Login]
            .into_iter()
            .find(|command| command.as_str() == text)
    }
}

impl Tool {
    /// The line of one of its commands, if the file gives it.
    #[must_use]
    pub fn command(&self, command: Command) -> Option<&str> {
        match command {
            Command::Install => self.install.as_deref(),
            Command::Update => self.update.as_deref(),
            Command::Login => self.login.as_deref(),
        }
    }

    /// What an update runs for the tool. `installed` is what its `version` command said:
    /// none if it has no such command or gave no answer, and then m8r takes it that the
    /// tool is installed.
    /// A tool that isn't installed gets its `install`. One that is gets its `update`, or
    /// without one, its `install` again. None: the file gives no command for that.
    #[must_use]
    pub fn at_update(&self, installed: Option<bool>) -> Option<(Command, &str)> {
        let install = self.install.as_deref().map(|line| (Command::Install, line));
        if installed == Some(false) {
            return install;
        }
        let update = self.update.as_deref().map(|line| (Command::Update, line));
        update.or(install)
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
        for value in [&mut file.repos_dir, &mut file.install] {
            given(value);
        }
        if let Some(dir) = &file.repos_dir {
            record::whole_place(dir).map_err(|why| format!("repos_dir: {why}"))?;
        }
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
        for (index, tool) in file.tools.iter_mut().enumerate() {
            tool.name = tool.name.trim().to_string();
            for value in [
                &mut tool.install,
                &mut tool.update,
                &mut tool.version,
                &mut tool.login,
                &mut tool.token,
                &mut tool.status,
            ] {
                given(value);
            }
            let name = &tool.name;
            if name.is_empty() {
                return Err(format!(
                    "Tool {} has no name, and each tool needs one.",
                    index + 1
                ));
            }
            let plain = name
                .chars()
                .all(|letter| letter.is_ascii_alphanumeric() || "-_.".contains(letter));
            // A name is a part of a page's address, where `.` and `..` are no names.
            let dots = name.chars().all(|letter| letter == '.');
            if !plain || dots || name.len() > NAME_LENGTH {
                return Err(format!(
                    "A tool's name is letters, digits, -, _ and ., and {NAME_LENGTH} \
                     characters at most. \"{name}\" isn't one."
                ));
            }
            if names.contains(name) {
                return Err(format!(
                    "Two tools have the name {name}, and a name is one tool."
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
    /// these: a file that went away by mistake must not read as one that declares nothing,
    /// which would take every tool off the page and the update's time with them.
    pub fn read(dir: &Path) -> Checked<Self> {
        let path = dir.join(FILE);
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Err(format!(
                "The dotfiles repo has no {FILE}: {} isn't there. That file says what m8r \
                 installs and updates.",
                path.display()
            )),
            Err(err) => Err(format!("m8r can't read {}: {err}", path.display())),
        }
    }

    /// This file with m8r's own tools, `builtin`. A tool of the file that has the name of
    /// one of them takes from it each command that the file leaves out, and keeps its
    /// place. The others of m8r's own come after the file's.
    #[must_use]
    pub fn with(mut self, builtin: Vec<Tool>) -> Self {
        for own in builtin {
            let Some(tool) = self.tools.iter_mut().find(|tool| tool.name == own.name) else {
                self.tools.push(own);
                continue;
            };
            tool.install = tool.install.take().or(own.install);
            tool.update = tool.update.take().or(own.update);
            tool.version = tool.version.take().or(own.version);
            tool.login = tool.login.take().or(own.login);
            tool.token = tool.token.take().or(own.token);
            tool.status = tool.status.take().or(own.status);
        }
        self
    }

    /// The tool that the file declares with `name`.
    #[must_use]
    pub fn tool(&self, name: &str) -> Option<&Tool> {
        self.tools.iter().find(|tool| tool.name == name)
    }

    fn names(&self) -> Vec<&str> {
        self.tools.iter().map(|tool| tool.name.as_str()).collect()
    }
}

/// Whether the update of the tools is due at `now`: m8r's own `task` is on, and one of its
/// times has come since the last update ended. So an update that m8r missed while it was
/// down comes at the next tick, and so does one that a stop of m8r ended early. Tools that
/// were never updated are due at once.
#[must_use]
pub fn due(task: &tasks::Model, record: &record::Model, now: &Zoned) -> bool {
    if !task.enabled || task.times().next().is_none() {
        return false;
    }
    let last = record
        .tools_updated_at
        .and_then(|last| jiff::Timestamp::from_second(last.timestamp()).ok());
    let Some(last) = last else {
        return true;
    };
    let last = last.to_zoned(now.time_zone().clone());
    tasks::next_of(&task.schedule, &last).is_some_and(|next| next.timestamp() <= now.timestamp())
}

/// Whether an update has something to do for this account: m8r manages it, and there's a
/// dotfiles repo, or m8r has tools of its own.
#[must_use]
pub fn updates(record: &record::Model, account: &Account) -> bool {
    let has_repo = !record.dotfiles_repo.trim().is_empty();
    account.settings.managed && (has_repo || account.settings.builtin_tools)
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
/// can use its file. `shell` and `home` are the account's.
async fn written(record: &record::Model, shell: &str, home: &Path) -> Option<File> {
    let checkout = Checkout::of(record, home)?.ok()?;
    if checkout.there(shell, home).await != Ok(true) {
        return None;
    }
    File::read(&checkout.dir).ok()
}

/// What m8r has to go by for `account`: the file of the record's dotfiles repo, with m8r's
/// own tools. With no dotfiles repo, that's m8r's own tools alone. None: there's a
/// dotfiles repo, and m8r can't read its file now.
pub async fn file(record: &record::Model, account: &Account) -> Option<File> {
    let own = builtin(&account.settings);
    if record.dotfiles_repo.trim().is_empty() {
        return Some(File::default().with(own));
    }
    let file = written(record, &account.settings.shell, &account.home).await?;
    Some(file.with(own))
}

/// What the file of the dotfiles repo says for `repos_dir`. While it says one, that one is
/// the record's.
pub async fn repos_dir(record: &record::Model, shell: &str, home: &Path) -> Option<String> {
    written(record, shell, home).await?.repos_dir
}

/// What each task of the file leaves to the pages: whether the file says its schedule, and
/// whether it says if the task is enabled. The pages show a field closed that the file
/// says. None: the file declares no task with the `name`, or m8r can't read it.
pub async fn task_says(
    record: &record::Model,
    account: &Account,
    name: &str,
) -> Option<(bool, bool)> {
    let file = written(record, &account.settings.shell, &account.home).await?;
    let task = file.tasks.iter().find(|task| task.name == name)?;
    Some((task.schedule.is_some(), task.enabled.is_some()))
}

/// What an update or a command of a tool gets while another is in progress: one at a time.
pub const IN_PROGRESS: &str =
    "An update of the tools, or a command of one tool, is in progress. Wait for it to end.";

/// Whether an update of the tools is in progress now, or the `install` or the `update` of
/// one tool that a person started: each holds this lock from its start to its end.
#[must_use]
pub fn updating(settings: &Settings) -> bool {
    // With no file, nothing ever took the lock.
    let Ok(lock) = fs::File::open(settings.update_lock_file()) else {
        return false;
    };
    // The look shares the lock for a moment, so two looks at one time don't take each
    // other for an update. What asks for the lock itself in that moment gets "in progress"
    // one time, and the next tick or the next click puts that right.
    matches!(lock.try_lock_shared(), Err(fs::TryLockError::WouldBlock))
}

/// Take the lock that `updating` looks at, for an update, or for a tool's command that a
/// person runs in a terminal. None: an update, or another such command, has it.
///
/// # Errors
/// When the data directory or the lock file can't be made.
pub fn lock(settings: &Settings) -> Result<Option<fs::File>> {
    fs::create_dir_all(&settings.data)?;
    let lock = tick::lock(&settings.update_lock_file())?;
    if let Some(lock) = &lock {
        // The file's time says since when the lock is held (see `held_long`).
        lock.set_modified(SystemTime::now())?;
    }
    Ok(lock)
}

/// Since when that lock is held. None: nothing holds it.
#[must_use]
pub fn updating_since(settings: &Settings) -> Option<SystemTime> {
    if !updating(settings) {
        return None;
    }
    let since = fs::metadata(settings.update_lock_file()).and_then(|file| file.modified());
    // That something is in progress counts for more than since when.
    Some(since.unwrap_or_else(|_| SystemTime::now()))
}

/// What the error says while the lock is held for longer than `HELD_LONG`. None: it isn't.
fn held_long(settings: &Settings) -> Option<String> {
    let since = fs::metadata(settings.update_lock_file()).and_then(|file| file.modified());
    let held = since.ok()?.elapsed().ok()?;
    (held > HELD_LONG).then(|| {
        format!(
            "An update of the tools, or a command of one tool, has been in progress for \
             more than {} minutes. No run starts while an update is in progress, and the \
             tools don't update by themselves while a command is. If it waits in a \
             terminal, answer it there or close that terminal: see Terminals.",
            HELD_LONG.as_secs() / 60
        )
    })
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
    /// What the checkout's file says, or why m8r can't use it.
    pub file: Checked<File>,
    /// The end of what the last update printed.
    pub output: String,
    /// The last update ran in a terminal, where its commands printed: `output` has its
    /// steps, and what failed.
    pub in_terminal: bool,
    /// An update is in progress now, or a tool's command that a person started.
    pub updating: bool,
}

impl State {
    /// None: the record names no dotfiles repo.
    pub async fn of(record: &record::Model, account: &Account) -> Option<Self> {
        let own = || File::default().with(builtin(&account.settings));
        let checkout = Checkout::of(record, &account.home)?;
        let output = read_end(&account.settings.update_file());
        let in_terminal = in_terminal(&account.settings.update_file());
        let updating = updating(&account.settings);
        let checkout = match checkout {
            Ok(checkout) => checkout,
            Err(why) => {
                return Some(Self {
                    source: record.dotfiles_repo.trim().to_string(),
                    dir: Err(why),
                    cloned: false,
                    commit: String::new(),
                    file: Ok(own()),
                    output,
                    in_terminal,
                    updating,
                })
            }
        };
        let there = checkout.there(&account.settings.shell, &account.home);
        let cloned = match there.await {
            Ok(cloned) => cloned,
            Err(why) => {
                return Some(Self {
                    source: checkout.source,
                    dir: Err(why),
                    cloned: false,
                    commit: String::new(),
                    file: Ok(own()),
                    output,
                    in_terminal,
                    updating,
                })
            }
        };
        let commit = if cloned {
            let line = format!(
                "git -C {} log -1 --format='%h %s (%cr)'",
                tools::quote(&checkout.dir.to_string_lossy())
            );
            let said = ask(account, &line, tools::ANSWER_LIMIT, None).await;
            said.filter(tools::Output::ok)
                .map(|said| first_line(&said.stdout, VERSION_LENGTH))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let file = if cloned {
            File::read(&checkout.dir).map(|file| file.with(builtin(&account.settings)))
        } else {
            Ok(own())
        };
        Some(Self {
            source: checkout.source,
            dir: Ok(checkout.dir),
            cloned,
            commit,
            file,
            output,
            in_terminal,
            updating,
        })
    }
}

/// The last update of the tools, for the Tools page.
#[derive(Debug)]
pub struct Last {
    /// The end of what it printed.
    pub output: String,
    /// It ran in a terminal, where its commands printed: `output` has its steps, and what
    /// failed.
    pub in_terminal: bool,
    /// An update is in progress now, or a tool's command that a person started.
    pub updating: bool,
}

impl Last {
    #[must_use]
    pub fn of(settings: &Settings) -> Self {
        Self {
            output: read_end(&settings.update_file()),
            in_terminal: in_terminal(&settings.update_file()),
            updating: updating(settings),
        }
    }
}

/// How the log of an update starts, before the time. An update in a terminal says so
/// there, and the Tools page tells from it where the commands printed.
const STARTS: &str = "Update of the tools, ";
const STARTS_IN_TERMINAL: &str = "Update of the tools in a terminal, ";

/// Whether the update whose log is at `path` ran in a terminal: the log's first line says.
fn in_terminal(path: &Path) -> bool {
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let mut start = Vec::new();
    let _ = file
        .take(STARTS_IN_TERMINAL.len() as u64)
        .read_to_end(&mut start);
    start == STARTS_IN_TERMINAL.as_bytes()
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

/// Ask something of the account with `line`, in its home. None: there's no answer in
/// `limit`, or m8r was told to `stop`.
async fn ask(
    account: &Account,
    line: &str,
    limit: Duration,
    stop: Option<&mut Stop>,
) -> Option<tools::Output> {
    let shell = &account.settings.shell;
    tools::ask(shell, line, &account.home, limit, stop)
        .await
        .ok()
}

/// How long a command gets that asks something: `tools::ANSWER_LIMIT`, and no more than
/// what's left until `until`. Zero: the time is over.
fn answer_limit(until: Option<Instant>) -> Duration {
    let left = until.map(|until| until.saturating_duration_since(Instant::now()));
    left.map_or(tools::ANSWER_LIMIT, |left| left.min(tools::ANSWER_LIMIT))
}

/// The time `until` was over, or m8r was told to stop, before a tool could say something.
struct Over;

/// What a tool says to `line`. None: it gave no answer in the time that every tool gets.
async fn reply(
    account: &Account,
    line: &str,
    until: Option<Instant>,
    mut stop: Option<&mut Stop>,
) -> Result<Option<tools::Output>, Over> {
    let limit = answer_limit(until);
    if limit.is_zero() {
        return Err(Over);
    }
    let said = ask(account, line, limit, stop.as_deref_mut()).await;
    let cut = said.is_none() && limit < tools::ANSWER_LIMIT;
    if cut || stop.is_some_and(|stop| stop.came()) {
        return Err(Over);
    }
    Ok(said)
}

/// Ask a tool how it is: its version, and then whether it's signed in. A tool that isn't
/// installed has no login to ask about. One that gives no answer in time isn't one that
/// isn't installed, or that's signed out: m8r can't tell.
///
/// No command starts after `until`, or after m8r is told to `stop`. None: one of the two
/// came before m8r asked all of this, and half an answer says nothing of the tool.
async fn answer(
    account: Account,
    tool: Tool,
    until: Option<Instant>,
    mut stop: Option<Stop>,
) -> (String, Option<rows::Answer>) {
    let mut answer = rows::Answer::default();
    if let Some(line) = &tool.version {
        let Ok(said) = reply(&account, line, until, stop.as_mut()).await else {
            return (tool.name, None);
        };
        answer.installed = said.as_ref().map(tools::Output::ok);
        if let Some(said) = said.filter(tools::Output::ok) {
            let printed = [&said.stdout, &said.stderr];
            let line = printed.map(|text| first_line(text, VERSION_LENGTH));
            answer.version = line
                .into_iter()
                .find(|line| !line.is_empty())
                .unwrap_or_default();
        }
    }
    if let Some(line) = tool
        .status
        .as_ref()
        .filter(|_| answer.installed != Some(false))
    {
        let Ok(said) = reply(&account, line, until, stop.as_mut()).await else {
            return (tool.name, None);
        };
        answer.signed_in = said.as_ref().map(tools::Output::ok);
        let text = said.map_or_else(
            || "gave no answer in time".to_string(),
            |said| format!("{}\n{}", said.stdout.trim(), said.stderr.trim()),
        );
        answer.status = text.trim().chars().take(STATUS_LENGTH).collect();
    }
    (tool.name, Some(answer))
}

/// Ask each of `tools` how it is, all at the same time, and keep the answers. Then each
/// tool's error says what its row says. No command starts after `until`, and a tool that
/// m8r couldn't ask in that time keeps what its row has. After a `stop` of m8r, this keeps
/// nothing: what a tool said while m8r ended it says nothing of the tool.
async fn ask_tools(
    db: &DatabaseConnection,
    account: &Account,
    tools: &[Tool],
    until: Option<Instant>,
    stop: Option<&Stop>,
) -> Result<()> {
    let asked_at = Utc::now();
    let mut asking = JoinSet::new();
    for tool in tools {
        asking.spawn(answer(account.clone(), tool.clone(), until, stop.cloned()));
    }
    while let Some(asked) = asking.join_next().await {
        let (name, answer) = asked.map_err(Error::wrap)?;
        let Some(answer) = answer else {
            continue;
        };
        if !stop.is_some_and(Stop::came) {
            rows::Model::answered(db, &name, &answer, asked_at).await?;
        }
    }
    if stop.is_some_and(Stop::came) {
        return Ok(());
    }
    for row in rows::Model::list(db).await? {
        let problem = row.problem();
        errors::Model::set(db, &errors::tool(&row.name), problem.as_deref()).await?;
    }
    Ok(())
}

/// The tools that `file` declares are the ones with a row, and with an error. Its tasks
/// are the builtin ones, beside m8r's own, and what m8r can't keep of them is an error.
async fn declare(db: &DatabaseConnection, file: &File) -> Result<()> {
    let names = file.names();
    rows::Model::keep(db, &names).await?;
    errors::Model::clear_tools(db, &names).await?;
    let problems = tasks::Model::declare(db, &file.tasks).await?;
    let problem = (!problems.is_empty()).then(|| {
        format!(
            "{} m8r keeps each of these as it was, until {FILE} is right.",
            problems.join(" ")
        )
    });
    Ok(errors::Model::set(db, errors::FILE_TASKS, problem.as_deref()).await?)
}

/// How the errors of the dotfiles repo start and end that say that there's no checkout:
/// its address gives it no name, it isn't cloned, an update couldn't clone it, or something
/// else is at its place (see `SOMETHING_ELSE`).
const NO_NAME: &str = "The checkout of the dotfiles repo has the repo's name";
const CLONE_FAILED: &str = "m8r couldn't clone the dotfiles repo";

/// What the error says when an update couldn't clone the dotfiles repo, before the reason.
fn clone_failed(checkout: &Checkout) -> String {
    format!("{CLONE_FAILED} {}:", checkout.source)
}

/// Whether an error of the dotfiles repo says that there's no checkout. A look sees for
/// itself when that's over. What an update said of a pull, only an update takes back.
fn no_checkout(message: &str) -> bool {
    message.starts_with(NO_NAME)
        || message.starts_with(CLONE_FAILED)
        || message.starts_with(SOMETHING_ELSE)
}

/// What the file's error says: why m8r can't use the file, and what puts that right. An
/// update pulls the fix.
fn unusable(why: &str, managed: bool) -> String {
    let why = why.trim_end_matches('.');
    if managed {
        format!(
            "{why}. Until m8r can use the file, the tools and the tasks are as they were: \
             push the fix, and the next update of the tools pulls it. Update now, on the \
             Tools page, pulls it at once."
        )
    } else {
        format!("{why}. Put the file right in the checkout.")
    }
}

/// Look at the dotfiles repo and at the tools, as a tick does: read the file, keep a row
/// for each tool that it declares, and ask each tool how it is, if nobody asked it lately.
/// With `all`, ask each of them now. Each error that this raises, it clears too.
///
/// # Errors
/// When a query fails, or the data directory can't be made.
pub async fn look(db: &DatabaseConnection, account: &Account, all: bool) -> Result<()> {
    let record = record::Model::get(db).await?;
    fs::create_dir_all(&account.settings.data)?;
    // An update keeps all of this itself, and its commands change the answers.
    if updating(&account.settings) {
        let problem = held_long(&account.settings);
        return Ok(errors::Model::set(db, errors::UPDATE, problem.as_deref()).await?);
    }
    errors::Model::clear(db, errors::UPDATE).await?;
    let own = || File::default().with(builtin(&account.settings));
    let Some(checkout) = Checkout::of(&record, &account.home) else {
        // No dotfiles repo: nothing says anything of one, and m8r has its own tools.
        for subject in [errors::DOTFILES, errors::FILE, errors::INSTALL] {
            errors::Model::clear(db, subject).await?;
        }
        return look_at(db, account, &own(), all).await;
    };
    let managed = account.settings.managed;
    if !managed {
        // Only an update raises this, and m8r updates nothing here.
        errors::Model::clear(db, errors::INSTALL).await?;
    }
    let checkout = match checkout {
        Ok(checkout) => checkout,
        Err(why) => {
            errors::Model::raise(db, errors::DOTFILES, &why, None).await?;
            return Ok(());
        }
    };
    let open = errors::Model::open_of(db, errors::DOTFILES).await?;
    let open = open.map(|open| open.message).unwrap_or_default();
    let there = checkout.there(&account.settings.shell, &account.home);
    match there.await {
        Ok(true) => {}
        Ok(false) => {
            // A repo that isn't cloned yet is nothing wrong: the next update clones it.
            // What an update said of its clone of this repo stays: it says why.
            if !managed || !open.starts_with(&clone_failed(&checkout)) {
                errors::Model::clear(db, errors::DOTFILES).await?;
            }
            errors::Model::clear(db, errors::FILE).await?;
            return look_at(db, account, &own(), all).await;
        }
        Err(why) => {
            // The rows stay: the tools are as they were, and m8r has no file to ask with.
            errors::Model::raise(db, errors::DOTFILES, &why, None).await?;
            errors::Model::clear(db, errors::FILE).await?;
            return Ok(());
        }
    }
    // What an update said of a pull, only an update takes back, and m8r updates only where
    // it manages the account.
    if !managed || no_checkout(&open) {
        errors::Model::clear(db, errors::DOTFILES).await?;
    }
    // git took its time to say where the checkout came from, and an update may have started.
    if updating(&account.settings) {
        return Ok(());
    }
    let file = match File::read(&checkout.dir) {
        Ok(file) => file,
        Err(why) => {
            // The rows stay: the tools are as they were.
            let problem = unusable(&why, managed);
            errors::Model::raise(db, errors::FILE, &problem, None).await?;
            return Ok(());
        }
    };
    errors::Model::clear(db, errors::FILE).await?;
    look_at(db, account, &file.with(builtin(&account.settings)), all).await
}

/// The rest of a look, with the `file` that m8r goes by: keep its tools and its tasks, and
/// ask each tool that nobody asked lately, or with `all`, each of them.
async fn look_at(db: &DatabaseConnection, account: &Account, file: &File, all: bool) -> Result<()> {
    declare(db, file).await?;
    let rows = rows::Model::list(db).await?;
    let old = Utc::now() - CHECK_EVERY;
    let stale = |tool: &&Tool| {
        let row = rows.iter().find(|row| row.name == tool.name);
        all || row.is_none_or(|row| row.checked_at.is_none_or(|at| at < old))
    };
    let stale: Vec<Tool> = file.tools.iter().filter(stale).cloned().collect();
    // An update that starts now asks the tools again after this, and its answers stay (see
    // `rows::Model::answered`).
    ask_tools(db, account, &stale, None, None).await
}

/// A person ran `command` of the tool `name` in a terminal, and it ended with
/// `exit_status`. An `install` or an `update` that failed is the tool's error, and one that
/// went well ends that error. Then m8r asks the tool how it is.
///
/// # Errors
/// When a query fails.
pub async fn ran(
    db: &DatabaseConnection,
    account: &Account,
    name: &str,
    command: Command,
    exit_status: Option<i32>,
) -> Result<()> {
    if command != Command::Login {
        let problem = problem(&End::Exited(exit_status), Duration::ZERO);
        let error = problem.map(|why| failed(command, "when someone ran it", &why));
        rows::Model::ran(db, name, &error.unwrap_or_default()).await?;
    }
    let record = record::Model::get(db).await?;
    let file = file(&record, account).await;
    let tool = file.as_ref().and_then(|file| file.tool(name));
    let tool = tool.map(std::slice::from_ref).unwrap_or_default();
    ask_tools(db, account, tool, None, None).await
}

/// Sign the tool `name` in with a `token` for `host`: the tool's `token` command reads it
/// on its stdin, with the host in `M8R_HOST`. m8r keeps the token nowhere, and shows it
/// nowhere. Then m8r asks the tool how it is. It gives why the tool isn't signed in, where
/// the command failed.
///
/// # Errors
/// When a query fails.
pub async fn sign_in(
    db: &DatabaseConnection,
    account: &Account,
    name: &str,
    host: &str,
    token: &str,
) -> Result<Checked<()>> {
    let record = record::Model::get(db).await?;
    let file = file(&record, account).await;
    let Some(tool) = file.as_ref().and_then(|file| file.tool(name)) else {
        return Ok(Err(format!("m8r has no tool {name}.")));
    };
    let Some(line) = tool.token.as_deref() else {
        return Ok(Err(format!("The tool {name} takes no token.")));
    };
    let (host, token) = (host.trim(), token.trim());
    // The host goes to the tool as it is, so it's a host's name, and nothing else.
    let named = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':');
    if host.is_empty() || host.starts_with('-') || !host.chars().all(named) {
        return Ok(Err(
            "Give the host's name, such as gitlab.com, with no https:// and no path.".to_string(),
        ));
    }
    if token.is_empty() {
        return Ok(Err("Paste the token.".to_string()));
    }
    let shell = &account.settings.shell;
    let env = [("M8R_HOST", host)];
    let limit = tools::ANSWER_LIMIT * 2;
    let said = tools::give(shell, line, &account.home, &env, token, limit).await;
    let problem = match said {
        Ok(said) if said.ok() => None,
        // A tool can print what it got, and nobody is to see the token again.
        Ok(said) => Some(said.complaint().replace(token, "(the token)")),
        Err(err) => Some(err.to_string()),
    };
    ask_tools(db, account, std::slice::from_ref(tool), None, None).await?;
    Ok(problem.map_or(Ok(()), |why| {
        Err(format!("{name} didn't take the token for {host}: {why}"))
    }))
}

/// What a tool's error says of its command that failed.
fn failed(command: Command, when: &str, why: &str) -> String {
    format!("Its {} command failed {when}: {why}.", command.as_str())
}

/// Why a command of an update failed, or nothing if it didn't.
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

/// The two ways of an update.
#[derive(Debug, Clone)]
pub enum Way {
    /// A person started it in a terminal, where its commands print and can ask. A stop of
    /// m8r ends it as it ends any command of a terminal.
    Attended,
    /// A tick started it, as the run of m8r's own task. Its commands have no terminal, and
    /// what they print is kept for the run's page and the Tools page.
    Unattended(Alone),
}

/// What an update has with nobody there: the time that it gets, and what tells it of a stop
/// of m8r. The tick listens from before the update to after it, so no stop is lost.
#[derive(Debug, Clone)]
pub struct Alone {
    pub limits: Limits,
    pub stop: Stop,
}

/// How an update went.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// What failed: a line for each step.
    pub problems: Vec<String>,
    /// m8r was told to stop while the update was in progress, so the update didn't end.
    pub stopped: bool,
}

/// Update the dotfiles and the tools: clone the dotfiles repo or pull it, read its file,
/// run the file's `install`, and install or update each tool, m8r's own and the file's.
/// Then ask each tool how it is. A step that fails is an error to show, and the steps
/// after it still run where they can: one tool that can't be installed doesn't stop the
/// others. With no dotfiles repo, the update is of m8r's own tools.
///
/// It gives how the update went, or why there was none: m8r updates only where it manages
/// its account, there must be something to update, and one update runs at a time.
///
/// # Errors
/// When a query fails, or a file of the data directory can't be written.
pub async fn update(
    db: &DatabaseConnection,
    account: &Account,
    way: Way,
) -> Result<Checked<Outcome>> {
    if !account.settings.managed {
        return Ok(Err(
            "m8r updates the tools only where it manages its account (M8R_MANAGED). Here, \
             the account is yours to keep."
                .to_string(),
        ));
    }
    let record = record::Model::get(db).await?;
    let checkout = Checkout::of(&record, &account.home);
    if checkout.is_none() && builtin(&account.settings).is_empty() {
        return Ok(Err(
            "The settings name no dotfiles repo, so there's nothing to update.".to_string(),
        ));
    }
    let Some(_updating) = lock(&account.settings)? else {
        return Ok(Err(IN_PROGRESS.to_string()));
    };
    let checkout = match checkout.transpose() {
        Ok(checkout) => checkout,
        Err(why) => {
            errors::Model::raise(db, errors::DOTFILES, &why, None).await?;
            return Ok(Err(why));
        }
    };
    let alone = match way {
        Way::Attended => None,
        Way::Unattended(alone) => Some(alone),
    };
    let attended = alone.is_none();
    let mut update = Update {
        db,
        account,
        log: Log::start(&account.settings.update_file(), attended)?,
        deadline: alone
            .as_ref()
            .map(|alone| Instant::now() + alone.limits.update),
        alone,
        outcome: Outcome::default(),
    };
    let starts = if attended {
        STARTS_IN_TERMINAL
    } else {
        // Nobody sees this update as it goes, and the next one writes over what it printed.
        tracing::info!("An update of the tools started");
        STARTS
    };
    update.log.say(&format!(
        "{starts}{}",
        Local::now().format("%Y-%m-%d %H:%M:%S %:z")
    ));
    update.run(&record, checkout).await?;
    // The listener gets its turn, so a stop that came after the last command counts too.
    tokio::task::yield_now().await;
    // An update that a stop of m8r ended comes again. Any other one counts, whatever failed
    // in it: the errors say what did, and the next one comes at its time. That time is of
    // the repo that the update started with: the settings can name another one by now.
    if !update.stopped() {
        let now = Utc::now();
        record::Entity::update_many()
            .col_expr(record::Column::ToolsUpdatedAt, Expr::value(now))
            .col_expr(record::Column::UpdatedAt, Expr::value(now))
            .filter(record::Column::DotfilesRepo.eq(record.dotfiles_repo.as_str()))
            .exec(db)
            .await?;
    }
    let failed = update.outcome.problems.len();
    let end = if update.outcome.stopped {
        "m8r stopped, and the update with it.".to_string()
    } else if failed > 0 {
        format!("The update ended. What failed: {failed}.")
    } else {
        "The update ended.".to_string()
    };
    update.log.say(&end);
    if !attended && update.outcome.stopped {
        tracing::info!(failed, "An update of the tools ended: m8r stopped");
    } else if !attended {
        tracing::info!(failed, "An update of the tools ended");
    }
    Ok(Ok(update.outcome))
}

/// How a step of an update ended.
enum Step {
    Done,
    /// Why it failed.
    Failed(String),
    /// m8r was told to stop.
    Stopped,
}

/// An update in progress.
struct Update<'a> {
    db: &'a DatabaseConnection,
    account: &'a Account,
    log: Log,
    /// What the update has with nobody there. None: a person is there.
    alone: Option<Alone>,
    /// When an update with nobody there starts no more commands.
    deadline: Option<Instant>,
    outcome: Outcome,
}

impl Update<'_> {
    /// Run the update's steps, as far as they go. With a dotfiles repo, that's the repo's
    /// part first: with a checkout whose file m8r can't use, the update doesn't get to the
    /// tools. It ends early when m8r is told to stop (see `stopped`).
    async fn run(&mut self, record: &record::Model, checkout: Option<Checkout>) -> Result<()> {
        let own = builtin(&self.account.settings);
        let file = match checkout {
            // No dotfiles repo: m8r's own tools are all that there is.
            None => File::default().with(own),
            Some(checkout) => match self.dotfiles(record, checkout).await? {
                Some(file) => file.with(own),
                // The repo has no clone, as when its clone failed: m8r still has its own
                // tools, as a look says too (see `look`).
                None if !self.stopped() && self.not_cloned(record).await => {
                    File::default().with(own)
                }
                None => return Ok(()),
            },
        };
        if self.stopped() {
            return Ok(());
        }
        self.tools(&file).await
    }

    /// Whether the record's dotfiles repo has no checkout at its place now.
    async fn not_cloned(&self, record: &record::Model) -> bool {
        let Some(Ok(checkout)) = Checkout::of(record, &self.account.home) else {
            return false;
        };
        let there = checkout.there(&self.account.settings.shell, &self.account.home);
        there.await == Ok(false)
    }

    /// The part of the dotfiles repo: clone it or pull it, read its file, move the
    /// checkout where the file says the repos are, and run the file's `install`. It gives
    /// the file as it's written. None: the update ends here.
    async fn dotfiles(
        &mut self,
        record: &record::Model,
        mut checkout: Checkout,
    ) -> Result<Option<File>> {
        let (db, home) = (self.db, self.account.home.clone());
        let dir = tools::quote(&checkout.dir.to_string_lossy());
        let there = checkout.there(&self.account.settings.shell, &home);
        let there = match there.await {
            Ok(there) => there,
            Err(why) => {
                self.fail(errors::DOTFILES, why).await?;
                return Ok(None);
            }
        };
        if there {
            // Only what git takes without force. A checkout with changes of its own, or
            // one that went another way, is for a person to put right. And only from
            // `origin`, which is the repo that m8r looked at: git refuses a branch that
            // follows another remote.
            let line = format!("git -C {dir} pull --ff-only origin");
            let problem = match self.step(&line, &home).await {
                Step::Stopped => return Ok(None),
                Step::Failed(why) => {
                    Some((format!("m8r couldn't pull the dotfiles repo: {why}"), ""))
                }
                Step::Done => self.own_changes(&dir).await,
            };
            if self.stopped() {
                return Ok(None);
            }
            match problem {
                Some((problem, cure)) => {
                    let problem = format!(
                        "{problem}. The checkout is {}. The update went on with what's \
                         there.{cure}",
                        checkout.dir.display()
                    );
                    self.fail(errors::DOTFILES, problem).await?;
                }
                None => errors::Model::clear(db, errors::DOTFILES).await?,
            }
        } else {
            match self.clone_repo(&checkout, &home).await {
                Step::Stopped => return Ok(None),
                Step::Failed(why) => {
                    let problem = format!("{} {why}.", clone_failed(&checkout));
                    self.fail(errors::DOTFILES, problem).await?;
                    return Ok(None);
                }
                Step::Done => errors::Model::clear(db, errors::DOTFILES).await?,
            }
        }

        // git can wait, for a person or for the network, and the settings can change under
        // it. What the file says is for the repo and the place that the update started
        // with.
        let now = record::Model::get(db).await?;
        if now.dotfiles_repo != record.dotfiles_repo || now.repos_dir != record.repos_dir {
            let problem = "The dotfiles repo or the repos dir of the settings changed while \
                           an update of the tools was in progress, so the update ended \
                           there. Update again.";
            self.fail(errors::DOTFILES, problem.to_string()).await?;
            return Ok(None);
        }

        let file = match File::read(&checkout.dir) {
            Ok(file) => file,
            Err(why) => {
                self.fail(errors::FILE, unusable(&why, true)).await?;
                return Ok(None);
            }
        };
        errors::Model::clear(db, errors::FILE).await?;

        if let Some(repos_dir) = file
            .repos_dir
            .as_ref()
            .filter(|dir| **dir != record.repos_dir)
        {
            match self.move_to(repos_dir, &checkout).await? {
                Ok(moved) => checkout = moved,
                Err(why) => {
                    self.fail(errors::DOTFILES, why).await?;
                    return Ok(None);
                }
            }
        }

        match &file.install {
            Some(line) => match self.step(line, &checkout.dir).await {
                Step::Stopped => return Ok(None),
                Step::Failed(why) => {
                    let problem = format!(
                        "The install command of the dotfiles repo failed at the last \
                         update of the tools: {why}."
                    );
                    self.fail(errors::INSTALL, problem).await?;
                }
                Step::Done => errors::Model::clear(db, errors::INSTALL).await?,
            },
            None => errors::Model::clear(db, errors::INSTALL).await?,
        }

        Ok(Some(file))
    }

    /// The part of the tools: keep the ones that `file` declares, install or update each,
    /// and ask each how it is.
    async fn tools(&mut self, file: &File) -> Result<()> {
        let (db, home) = (self.db, self.account.home.clone());
        declare(db, file).await?;
        for (index, tool) in file.tools.iter().enumerate() {
            if self.out_of_time() {
                self.not_reached(&file.tools[index..]).await?;
                break;
            }
            let installed = match &tool.version {
                Some(line) => self.ask(line).await.map(|said| said.ok()),
                None => None,
            };
            if self.stopped() {
                return Ok(());
            }
            let Some((command, line)) = tool.at_update(installed) else {
                rows::Model::ran(db, &tool.name, "").await?;
                continue;
            };
            self.log
                .say(&format!("{}: {}", tool.name, command.as_str()));
            let error = match self.step(line, &home).await {
                Step::Stopped => return Ok(()),
                Step::Failed(why) => {
                    let error = failed(command, "at the last update of the tools", &why);
                    self.outcome
                        .problems
                        .push(format!("{}: {error}", tool.name));
                    error
                }
                Step::Done => String::new(),
            };
            rows::Model::ran(db, &tool.name, &error).await?;
        }
        if self.stopped() {
            return Ok(());
        }
        // After the update's time it asks no tool: each error then says what the rows say
        // already.
        let stop = self.alone.as_ref().map(|alone| &alone.stop);
        ask_tools(db, self.account, &file.tools, self.deadline, stop).await
    }

    /// Whether m8r was told to stop. Then the update is over, and it comes again (see
    /// `Outcome::stopped`).
    fn stopped(&mut self) -> bool {
        if self.alone.as_ref().is_some_and(|alone| alone.stop.came()) {
            self.outcome.stopped = true;
        }
        self.outcome.stopped
    }

    /// Whether the update passed its time limit: it starts no more commands.
    fn out_of_time(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| deadline <= Instant::now())
    }

    /// Ask something with `line` in the account's home. None: there's no answer.
    async fn ask(&mut self, line: &str) -> Option<tools::Output> {
        let limit = answer_limit(self.deadline);
        if limit.is_zero() {
            return None;
        }
        let stop = self.alone.as_mut().map(|alone| &mut alone.stop);
        ask(self.account, line, limit, stop).await
    }

    /// What the checkout in `dir`, which is quoted for the shell, has that its origin
    /// doesn't: the start of an error, and its end, which says what puts the checkout
    /// right where m8r knows that. git pulls beside a change that isn't committed,
    /// and says nothing of a commit that isn't pushed, and m8r is to show both. A file that
    /// git doesn't know is no change: no pull loses it.
    ///
    /// git answers with its exit status, 0 for no and 1 for yes, because a login shell may
    /// print something of its own. Any other end is no answer, and that's an error too:
    /// m8r can't say that the checkout is as its origin.
    async fn own_changes(&mut self, dir: &str) -> Option<(String, &'static str)> {
        let no_answer = |what: &str| {
            let problem = format!(
                "m8r couldn't see whether the checkout of the dotfiles repo has {what}: git \
                 gave no answer"
            );
            (problem, "")
        };
        let edits = "changes that aren't committed";
        let line = format!(
            "git -C {dir} diff --quiet HEAD -- && git -C {dir} diff --quiet --cached HEAD --"
        );
        match self.ask(&line).await.and_then(|said| said.code) {
            Some(0) => {}
            Some(1) => {
                let problem = format!(
                    "The checkout of the dotfiles repo has {edits}, and m8r pulls over nothing"
                );
                let cure = " Commit and push the changes, or take them back. Then choose \
                            Update now on the Tools page.";
                return Some((problem, cure));
            }
            _ => return Some(no_answer(edits)),
        }
        let commits = "commits that its origin doesn't have";
        let line = format!("git -C {dir} merge-base --is-ancestor HEAD '@{{u}}'");
        match self.ask(&line).await.and_then(|said| said.code) {
            Some(0) => None,
            Some(1) => Some((
                format!("The checkout of the dotfiles repo has {commits}"),
                " Push the commits, or take them back. Then choose Update now on the Tools \
                 page.",
            )),
            _ => Some(no_answer(commits)),
        }
    }

    /// The update passed its time limit before it got to `tools`: each one's error says so.
    async fn not_reached(&mut self, tools: &[Tool]) -> Result<()> {
        let limit = self.alone.as_ref().map(|alone| alone.limits.update);
        let error = format!(
            "m8r didn't get to it at the last update of the tools, which passed its time \
             limit of {} minutes.",
            limit.unwrap_or_default().as_secs().div_ceil(60)
        );
        for tool in tools {
            rows::Model::ran(self.db, &tool.name, &error).await?;
            let problem = format!("{}: {error}", tool.name);
            self.log.say(&problem);
            self.outcome.problems.push(problem);
        }
        Ok(())
    }

    /// Clone the dotfiles repo to its checkout's place, as a repo's clone goes (see
    /// `repos::clone_to`): a directory at that place is never half a clone, also after a
    /// clone that the machine cut off.
    async fn clone_repo(&mut self, checkout: &Checkout, home: &Path) -> Step {
        let dir = &checkout.dir;
        let Some(part) = repos::cloning(dir) else {
            return Step::Failed(format!(
                "its checkout would be {}, and m8r keeps such a name for the clones that are \
                 in progress. Give the repo another name",
                dir.display()
            ));
        };
        // No other update clones to it now: this one has the lock.
        if part.exists() {
            return Step::Failed(format!(
                "{} is there, and a clone that was cut off left it. Remove it, and update \
                 again (rm -rf -- {})",
                part.display(),
                tools::quote(&part.to_string_lossy())
            ));
        }
        if let Err(err) = dir.parent().map_or(Ok(()), fs::create_dir_all) {
            return Step::Failed(format!("m8r couldn't make its directory ({err})"));
        }
        let line = repos::clone_to(&for_git(&checkout.source, home), &part, dir);
        self.step(&line, home).await
    }

    /// A step failed: its subject has the error, and the outcome has it too.
    async fn fail(&mut self, subject: &str, problem: String) -> Result<()> {
        errors::Model::raise(self.db, subject, &problem, None).await?;
        self.log.say(&problem);
        self.outcome.problems.push(problem);
        Ok(())
    }

    /// Run `line` in `dir` as a step of the update.
    async fn step(&mut self, line: &str, dir: &Path) -> Step {
        if self.stopped() {
            return Step::Stopped;
        }
        self.log.say(&format!("$ {line}"));
        let shell = &self.account.settings.shell;
        let from = self.log.length();
        let (end, limit) = match (self.alone.as_mut(), self.deadline) {
            (Some(alone), Some(deadline)) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Step::Failed(format!(
                        "the update passed its time limit of {} minutes before this command",
                        alone.limits.update.as_secs().div_ceil(60)
                    ));
                }
                let limit = alone.limits.command.min(left);
                let apart = Apart {
                    output: &self.log.file,
                    limit,
                    most: Some(PRINTED_LIMIT),
                    stop: &mut alone.stop,
                };
                // With nobody there, git asks nobody for a name or a password, and ssh
                // asks nobody whether a new host is the right one.
                let env = tools::unattended_git();
                let end = tools::run_line(shell, line, dir, Some(apart), &env).await;
                (end, limit)
            }
            _ => {
                let end = tools::run_line(shell, line, dir, None, &[]).await;
                (end, Duration::ZERO)
            }
        };
        let why = match end {
            Ok(End::Interrupted) => {
                self.outcome.stopped = true;
                return Step::Stopped;
            }
            Ok(end) => problem(&end, limit),
            Err(err) => Some(format!("m8r couldn't start it ({err})")),
        };
        let Some(why) = why else {
            return Step::Done;
        };
        let said = self.log.said_since(from);
        self.log.say(&format!("Failed: {why}."));
        Step::Failed(match said.as_str() {
            "" => why,
            said => format!("{why}: {said}"),
        })
    }

    /// The file says that the repos are in `repos_dir`, and the record says another place.
    /// The file wins: the checkout moves there, and the record takes the file's value. This
    /// gives the checkout where it is now, or why it stays.
    async fn move_to(&mut self, repos_dir: &str, checkout: &Checkout) -> Result<Checked<Checkout>> {
        let moved = match Checkout::at(&checkout.source, repos_dir, &self.account.home) {
            Ok(moved) => moved,
            Err(why) => return Ok(Err(why)),
        };
        // Two ways to write one directory are no move: the checkout is there already.
        let moves = repos::real(&moved.dir) != repos::real(&checkout.dir);
        if moves {
            if moved.dir.exists() {
                return Ok(Err(format!(
                    "{FILE} says that the repos are in {repos_dir}, and {} is there already, \
                     so the checkout can't move there from {}. Move one of them away, and \
                     update again.",
                    moved.dir.display(),
                    checkout.dir.display()
                )));
            }
            let made = moved.dir.parent().map_or(Ok(()), fs::create_dir_all);
            if let Err(err) = made.and_then(|()| fs::rename(&checkout.dir, &moved.dir)) {
                return Ok(Err(format!(
                    "{FILE} says that the repos are in {repos_dir}, and m8r couldn't move \
                     the checkout to {}: {err}.",
                    moved.dir.display()
                )));
            }
        }
        let changes = record::Changes {
            repos_dir: Some(repos_dir.to_string()),
            ..record::Changes::default()
        };
        let refused = match record::Model::change(self.db, None, changes).await {
            Ok(Ok(_)) => None,
            Ok(Err(why)) => Some(why),
            Err(err) => Some(format!("m8r couldn't save it ({err}).")),
        };
        if let Some(why) = refused {
            // The record keeps its place, so the checkout goes back there.
            let back = if moves {
                fs::rename(&moved.dir, &checkout.dir)
            } else {
                Ok(())
            };
            let stays = back.err().map_or_else(String::new, |err| {
                format!(
                    " The checkout is {} now, and m8r couldn't move it back to {}: {err}. \
                     Move it back.",
                    moved.dir.display(),
                    checkout.dir.display()
                )
            });
            return Ok(Err(format!(
                "{FILE} says that the repos are in {repos_dir}, and the settings can't take \
                 that: {why}{stays}"
            )));
        }
        self.log.say(&format!(
            "The repos are in {repos_dir} now, as {FILE} says. The checkout is {}.",
            moved.dir.display()
        ));
        Ok(Ok(moved))
    }
}

/// What an update says: the file that keeps it, and the terminal if a person is there.
struct Log {
    path: PathBuf,
    file: fs::File,
    attended: bool,
}

impl Log {
    /// A new log at `path`: it has the last update only.
    fn start(path: &Path, attended: bool) -> io::Result<Self> {
        fs::File::create(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            file: fs::File::options().append(true).open(path)?,
            attended,
        })
    }

    fn say(&mut self, line: &str) {
        let _ = writeln!(self.file, "{line}");
        if self.attended {
            println!("{line}");
        }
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
        let said: Vec<char> = one_line(&String::from_utf8_lossy(&bytes)).chars().collect();
        let end = &said[said.len().saturating_sub(SAID_LENGTH)..];
        end.iter().collect()
    }
}
