//! The repos that m8r works in. A repo is a clone, and the project on its forge. Its path is
//! from the settings record's `repos_dir`, unless it says its whole place. A task runs in
//! repos, and a watchlist item is in the repo whose project its URL names.
//!
//! Where m8r manages its account, the clone needn't be there: m8r knows where the repos are
//! and where a project is cloned from, so it clones a repo that it has itself (see
//! `Model::clone_missing`).

use std::{
    fs,
    io::{self, Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
    time::Duration,
};

pub use super::_entities::repos::{ActiveModel, Column, Entity, Model};
use loco_rs::prelude::*;
use serde::{Deserialize, Serialize};

use super::{errors, settings, task_repos, watchlist_items, Checked};
use crate::{
    dotfiles,
    settings::Settings,
    tools::{self, Apart, End, Stop},
};

pub type Repos = Entity;

/// How m8r uses git for the repos: the shell that starts it, and whether m8r clones a repo
/// whose clone isn't there. A shell alone clones nothing. The settings say what m8r does by
/// itself: it clones where it manages its account. What it does for a caller, the
/// controllers say (see `controllers::repos::git`).
#[derive(Debug, Clone, Copy)]
pub struct Git<'a> {
    pub shell: &'a str,
    pub clones: bool,
}

impl<'a> From<&'a str> for Git<'a> {
    fn from(shell: &'a str) -> Self {
        Self {
            shell,
            clones: false,
        }
    }
}

impl<'a> From<&'a String> for Git<'a> {
    fn from(shell: &'a String) -> Self {
        shell.as_str().into()
    }
}

impl<'a> From<&'a Settings> for Git<'a> {
    fn from(settings: &'a Settings) -> Self {
        Self {
            shell: &settings.shell,
            clones: settings.managed,
        }
    }
}

/// How long one clone gets with nobody there. A run waits for it.
const CLONE_LIMIT: Duration = Duration::from_secs(30 * 60);

/// The most that git prints at such a clone. It prints some lines.
const CLONE_PRINTED: u64 = 1024 * 1024;

/// How long m8r waits after a clone that failed, before it tries that clone again.
const CLONE_AGAIN: Duration = Duration::from_secs(10 * 60);

/// How much of what git printed a clone's error says, in characters.
const SAID_LENGTH: usize = 300;

/// How the error of a repo starts whose clone m8r couldn't make. Only the next clone of that
/// repo takes it back (see `Model::check`).
const CLONE_FAILED: &str = "m8r couldn't clone it";

/// What the repos' forms and the API send.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Params {
    /// The clone: a path from the settings record's `repos_dir`, such as `group/project`, or
    /// one that says its whole place, which starts with `/` or `~`.
    pub path: String,
    /// The project on its forge, such as `https://git.example.com/group/project`. Blank: m8r
    /// reads it from the clone's `origin`.
    pub url: String,
}

/// What changes on a repo: only what's there.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Changes {
    pub path: Option<String>,
    pub url: Option<String>,
}

/// `dir` as the system knows it, so that two ways to write one directory are the same. Of a
/// directory that isn't there yet, the part that is there counts: a clone can go to one
/// place by two names.
pub(crate) fn real(dir: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut there = dir;
    loop {
        if let Ok(real) = there.canonicalize() {
            return missing.iter().rev().fold(real, |dir, name| dir.join(name));
        }
        let (Some(parent), Some(name)) = (there.parent(), there.file_name()) else {
            return dir.to_path_buf();
        };
        missing.push(name);
        there = parent;
    }
}

/// What a repo gets whose clone would be the checkout of the dotfiles repo.
const DOTFILES: &str = "That's the checkout of the dotfiles repo, which m8r keeps itself. It's \
                        no repo for a task.";

/// Whether `dir` is where the checkout of the record's dotfiles repo goes. m8r keeps that
/// one itself (see `crate::dotfiles`): it pulls it and runs what it says, and a run that
/// worked there would change it under that.
fn is_dotfiles(record: &settings::Model, dir: &Path) -> bool {
    let checkout = dotfiles::Checkout::of(record, &settings::home()).and_then(Result::ok);
    checkout.is_some_and(|checkout| real(&checkout.dir) == real(dir))
}

/// A project's URL as m8r keeps it, `https://<host>/<group>/<project>`. `text` is that URL
/// as a browser shows it, or one of the clone's remote: `https://host/group/project.git`,
/// `git@host:group/project.git` or `ssh://git@host:2222/group/project.git`.
#[must_use]
pub fn project_url(text: &str) -> Option<String> {
    let text = text.trim().trim_end_matches('/');
    let text = text.strip_suffix(".git").unwrap_or(text);
    let (host, path) = match text.split_once("://") {
        // A browser's port is part of the host. The port of another protocol isn't.
        Some(("http" | "https", rest)) => rest.split_once('/')?,
        Some((_, rest)) => {
            let (host, path) = rest.split_once('/')?;
            (host.split(':').next()?, path)
        }
        // `git@host:group/project`, or with no colon, `host/group/project`.
        None => text.split_once(':').or_else(|| text.split_once('/'))?,
    };
    let host = host.rsplit('@').next()?.to_ascii_lowercase();
    let plain = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    let parts: Vec<&str> = path.split('/').collect();
    if !host.split(':').all(plain) || parts.len() < 2 || !parts.iter().all(|part| plain(part)) {
        return None;
    }
    Some(format!("https://{host}/{}", parts.join("/")))
}

/// The host and the path of a project, from its URL as `project_url` gives it.
fn host_and_path(url: &str) -> Option<(&str, &str)> {
    let (host, path) = url.strip_prefix("https://")?.split_once('/')?;
    (!host.is_empty() && !path.is_empty()).then_some((host, path))
}

/// The address that m8r clones a project from by itself: the one that GitHub and GitLab give
/// a project for SSH, `git@<host>:<group>/<project>.git`. `url` is the project's, as
/// `project_url` gives it. A port there is the browser's, and SSH has its own.
#[must_use]
pub fn clone_address(url: &str) -> Option<String> {
    let (host, path) = host_and_path(url)?;
    let host = host.split(':').next().filter(|host| !host.is_empty())?;
    Some(format!("git@{host}:{path}.git"))
}

/// Whether something is at `dir`, whatever it is: a link that leads nowhere is something too.
fn there(dir: &Path) -> bool {
    fs::symlink_metadata(dir).is_ok()
}

/// How the name of a directory ends while git clones into it (see `clone_to`). No repo has a
/// directory with such a name, so no run starts in half a clone.
const CLONING: &str = ".cloning";

/// Where git clones to before the clone moves to `dir`: beside it, so that the move is one
/// step. None: `dir` has no name, or a name that's for such a place itself.
pub(crate) fn cloning(dir: &Path) -> Option<PathBuf> {
    let mut name = dir.file_name()?.to_os_string();
    if name.to_string_lossy().ends_with(CLONING) {
        return None;
    }
    name.push(CLONING);
    Some(dir.with_file_name(name))
}

/// What a path gets whose directory has no name that a clone can have.
fn no_name(dir: &Path) -> String {
    format!(
        "{} is no place for a repo's clone: m8r keeps the names that end with {CLONING} for \
         the clones that are in progress, and a directory must have a name. Give the repo \
         another path.",
        dir.display()
    )
}

/// What a clone to `dir` gets while `part` is there: git is cloning to it, or a clone that
/// was cut off left it.
pub(crate) fn in_progress(part: &Path, dir: &Path) -> String {
    format!(
        "{} is there: git clones to it, and the clone moves to {} when it's whole. So a clone \
         to this place is in progress, or one was cut off. If no terminal has one (see \
         Terminals), remove what it left, and clone again: rm -rf -- {}",
        part.display(),
        dir.display(),
        tools::quote(&part.to_string_lossy())
    )
}

/// The line that clones `source` to `dir`, for the shell. git makes its directory at the
/// start and fills it for as long as the clone takes. So git clones to `part`, beside
/// `dir` (see `cloning`), and the clone moves to `dir` when it's whole: a directory at `dir`
/// is never half a clone.
pub(crate) fn clone_to(source: &str, part: &Path, dir: &Path) -> String {
    let source = tools::quote(source);
    let part = tools::quote(&part.to_string_lossy());
    let dir = tools::quote(&dir.to_string_lossy());
    // `mv` would put the clone inside a directory that came to `dir` meanwhile.
    format!("git clone -- {source} {part} && test ! -e {dir} && mv -- {part} {dir}")
}

/// The project of an address that `git clone` takes, as `project_url` gives it. Blank: the
/// address names no project on a forge. A path of this machine never does, and one such as
/// `mirrors/group/project` would else read as a host with a project.
fn cloned_project(address: &str) -> String {
    if dotfiles::path_of(address).is_some() {
        return String::new();
    }
    project_url(address).unwrap_or_default()
}

impl Params {
    /// The repo as it is, with `changes`.
    #[must_use]
    pub fn changed(repo: &Model, changes: Changes) -> Self {
        Self {
            path: changes.path.unwrap_or_else(|| repo.path.clone()),
            url: changes.url.unwrap_or_else(|| repo.url.clone()),
        }
    }

    /// The line that clones this repo, for a terminal, and the directory that it clones to:
    /// `git clone` with the URL as it's typed here, which can be any address that git
    /// takes, and the directory of the path (see `clone_to`). Or why there's nothing to
    /// clone. The clone must not be there yet, nor one in progress, and the repo must be
    /// one that m8r can save when it is: `id` is the repo that gets the clone (none: a new
    /// one).
    ///
    /// # Errors
    /// When the query fails.
    pub async fn clone_line(
        &self,
        db: &DatabaseConnection,
        id: Option<i64>,
    ) -> ModelResult<Checked<(String, PathBuf)>> {
        let record = settings::Model::get(db).await?;
        let (path, url) = (self.path.trim(), self.url.trim());
        if path.is_empty() {
            return Ok(Err(format!(
                "Give the repo a path: where its clone goes in {}, such as group/project. A \
                 path that starts with / or ~ says its whole place.",
                record.repos_dir
            )));
        }
        // One word, which git can't take for an option.
        let one_word = !url
            .chars()
            .any(|letter| letter.is_whitespace() || letter.is_control());
        if url.is_empty() || url.starts_with('-') || !one_word {
            return Ok(Err(
                "Give the URL to clone from, as `git clone` takes it, such as \
                 git@git.example.com:group/project.git: one word, which doesn't start with -."
                    .to_string(),
            ));
        }
        let dir = record.dir_of(path);
        if is_dotfiles(&record, &dir) {
            return Ok(Err(DOTFILES.to_string()));
        }
        let Some(part) = cloning(&dir) else {
            return Ok(Err(no_name(&dir)));
        };
        if dir.exists() {
            return Ok(Err(format!(
                "{} is there already, so there's nothing to clone. Add the repo by its path.",
                dir.display()
            )));
        }
        if is_dotfiles(&record, &part) {
            // m8r keeps that one, and it's nothing to remove.
            return Ok(Err(format!(
                "git clones to {} first, and that's the checkout of the dotfiles repo. Give \
                 the repo another path.",
                part.display()
            )));
        }
        if part.exists() {
            return Ok(Err(in_progress(&part, &dir)));
        }
        // What a save refuses after the clone, this refuses before it.
        let others: Vec<Model> = Model::list(db)
            .await?
            .into_iter()
            .filter(|other| Some(other.id) != id)
            .collect();
        if let Some(other) = others.iter().find(|other| other.is_at(&record, path)) {
            return Ok(Err(format!(
                "m8r already has a repo at that path: {}. Use its own Clone.",
                other.path
            )));
        }
        let project = cloned_project(url);
        if let Some(other) = others.iter().find(|other| other.is(&project)) {
            return Ok(Err(format!(
                "{project} is the project of the repo {}, and a project has one repo.",
                other.path
            )));
        }
        let line = clone_to(&dotfiles::for_git(url, &settings::home()), &part, &dir);
        Ok(Ok((line, dir)))
    }

    /// The path and the project's URL to save for repo `id` (none: a new one), and the
    /// directory of the clone that this looked at. Or why these can't be saved. With no URL
    /// here, the clone's `origin` says it, if it can. With no path here, the URL says it:
    /// the project's own, `group/project`.
    ///
    /// Where `git` clones, the clone needn't be there: m8r makes it (see
    /// `Model::clone_missing`), from the project that the URL names.
    async fn checked(
        &self,
        db: &DatabaseConnection,
        git: Git<'_>,
        id: Option<i64>,
    ) -> ModelResult<Checked<(String, String, PathBuf)>> {
        let shell = git.shell;
        let record = settings::Model::get(db).await?;
        let named = project_url(&self.url);
        let of_project = named.as_deref().and_then(host_and_path);
        let path = match self.path.trim() {
            "" => of_project.map_or("", |(_, path)| path),
            path => path,
        };
        let path = path.to_string();
        if path.is_empty() {
            return Ok(Err(format!(
                "Give the repo a path: where its clone is in {}, such as group/project. A path \
                 that starts with / or ~ says its whole place. With the URL of its project and \
                 no path, the path is the project's.",
                record.repos_dir
            )));
        }
        let dir = record.dir_of(&path);
        if is_dotfiles(&record, &dir) {
            return Ok(Err(DOTFILES.to_string()));
        }
        if !dir.is_dir() {
            // Where m8r clones, a place with nothing at it is one that it clones to.
            if !git.clones || there(&dir) {
                return Ok(Err(format!(
                    "A repo is a clone that's there, and {} isn't a directory. A path such as \
                     group/project is from the repos dir, {}. One that starts with / or ~ says \
                     its whole place.",
                    dir.display(),
                    record.repos_dir
                )));
            }
            if self.url.trim().is_empty() {
                return Ok(Err(format!(
                    "{} isn't there, and m8r clones a repo from its project: give the \
                     project's URL, such as https://git.example.com/group/project. A path \
                     such as group/project is from the repos dir, {}.",
                    dir.display(),
                    record.repos_dir
                )));
            }
            // git clones beside the path first (see `clone_to`), and m8r keeps that place.
            if cloning(&dir).is_some_and(|part| is_dotfiles(&record, &part)) {
                return Ok(Err(format!(
                    "git clones to a directory beside {} first, and that one is the checkout \
                     of the dotfiles repo. Give the repo another path.",
                    dir.display()
                )));
            }
        }
        // By its real name: a link to half a clone is half a clone.
        if cloning(&real(&dir)).is_none() {
            return Ok(Err(no_name(&dir)));
        }
        let others: Vec<Model> = Model::list(db)
            .await?
            .into_iter()
            .filter(|other| Some(other.id) != id)
            .collect();
        let same = |other: &&Model| real(&other.dir(&record)) == real(&dir);
        if let Some(other) = others.iter().find(same) {
            return Ok(Err(format!("m8r already has that clone: {}.", other.path)));
        }
        let url = if self.url.trim().is_empty() {
            origin(shell, &dir).await.unwrap_or_default()
        } else {
            let Some(url) = named else {
                return Ok(Err(
                    "That isn't the URL of a project on GitHub or GitLab, such as \
                     https://git.example.com/group/project."
                        .to_string(),
                ));
            };
            url
        };
        if let Some(other) = others.iter().find(|other| other.is(&url)) {
            return Ok(Err(format!(
                "{url} is the project of the repo {}, and a project has one repo.",
                other.path
            )));
        }
        Ok(Ok((path, url, dir)))
    }
}

/// The project that the clone in `dir` came from: its `origin`, if it has one that m8r can
/// read and that names a project (see `cloned_project`).
async fn origin(shell: &str, dir: &Path) -> Option<String> {
    // git would look in the directories above too, and answer for a clone that holds this one.
    if !dir.join(".git").exists() {
        return None;
    }
    let dir = dir.to_string_lossy();
    let argv = ["git", "-C", dir.as_ref(), "remote", "get-url", "origin"];
    let output = tools::run(shell, &argv.map(str::to_string), tools::ANSWER_LIMIT)
        .await
        .ok()?;
    if !output.ok() {
        return None;
    }
    // A login shell may print something of its own first.
    let address = output
        .stdout
        .lines()
        .rfind(|line| !line.trim().is_empty())?;
    let project = cloned_project(address);
    (!project.is_empty()).then_some(project)
}

/// The lock of the clones, in the data directory. A clone in a terminal has it shared for
/// as long as it takes, and several can at one time. m8r takes it alone for the clones that
/// it makes by itself. While m8r has it, no terminal has a clone in progress: so what's at
/// the place that git clones to first is what a clone that was cut off left, and m8r may
/// remove it. None: the lock is held the other way.
fn clone_lock(settings: &Settings, shared: bool) -> io::Result<Option<fs::File>> {
    fs::create_dir_all(&settings.data)?;
    let path = settings.data.join("clone.lock");
    let file = fs::File::options().create(true).append(true).open(path)?;
    let taken = if shared {
        file.try_lock_shared()
    } else {
        file.try_lock()
    };
    match taken {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(err)) => Err(err),
    }
}

/// What a clone in a terminal holds for as long as it takes (see `clone_lock`). None: m8r
/// clones a repo by itself now, and a second git at one place would break both clones.
///
/// # Errors
/// When the data directory or the lock file can't be made.
pub fn clone_by_hand(settings: &Settings) -> io::Result<Option<fs::File>> {
    clone_lock(settings, true)
}

/// What a clone in a terminal gets while m8r clones by itself.
pub const CLONES_ITSELF: &str = "m8r clones a repo by itself now, and one clone at a time \
                                 writes to a place. Choose Clone again when that's done: the \
                                 Repos page says which repos have no clone yet.";

/// Where m8r keeps when the clone of repo `id` last failed: the file's time says when, and
/// its text says of which path and project. A repo that changed since is another clone.
fn mark(settings: &Settings, id: i64) -> PathBuf {
    settings.data.join("clones").join(id.to_string())
}

/// What the mark of `repo` says while its last clone is the one that failed.
fn marked(repo: &Model) -> String {
    format!("{}\n{}", repo.path, repo.url)
}

/// Whether the clone of `repo` failed a short time ago, as the repo is now: m8r then waits
/// before it tries again.
fn failed_lately(settings: &Settings, repo: &Model) -> bool {
    let mark = mark(settings, repo.id);
    let same = fs::read_to_string(&mark).is_ok_and(|text| text == marked(repo));
    let since = fs::metadata(&mark).and_then(|file| file.modified());
    let lately = since.is_ok_and(|at| at.elapsed().is_ok_and(|ago| ago < CLONE_AGAIN));
    same && lately
}

/// Drop the marks of the repos that aren't among `kept`: a repo that's gone, or that has
/// its clone, waits for nothing.
fn forget_marks(settings: &Settings, kept: &[i64]) {
    let Ok(marks) = fs::read_dir(settings.data.join("clones")) else {
        return;
    };
    for mark in marks.flatten() {
        let id = mark.file_name().to_string_lossy().parse::<i64>().ok();
        if !id.is_some_and(|id| kept.contains(&id)) {
            let _ = fs::remove_file(mark.path());
        }
    }
}

/// Remove what's at `path`, whatever it is.
fn remove(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(file) if file.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// The end of what the file at `path` has, on one line: what git said last.
fn said(path: &Path) -> String {
    let mut bytes = Vec::new();
    if let Ok(mut file) = fs::File::open(path) {
        let length = file.metadata().map(|file| file.len()).unwrap_or_default();
        let _ = file.seek(SeekFrom::Start(length.saturating_sub(4096)));
        let _ = file.read_to_end(&mut bytes);
    }
    let text = String::from_utf8_lossy(&bytes);
    let words: Vec<&str> = text.split_whitespace().collect();
    let said: Vec<char> = words.join(" ").chars().collect();
    let end: String = said[said.len().saturating_sub(SAID_LENGTH)..]
        .iter()
        .collect();
    end.trim().to_string()
}

/// How a clone that m8r made by itself ended.
enum Cloned {
    Done,
    /// Why it failed, with no full stop.
    Failed(String),
    /// m8r was told to stop.
    Stopped,
}

/// Clone the project at `address` to `dir`, with nobody there: git asks nothing, it gets
/// `CLONE_LIMIT`, and a `stop` of m8r ends it. Whoever calls has the clones' lock alone.
async fn clone_alone(
    settings: &Settings,
    record: &settings::Model,
    dir: &Path,
    address: &str,
    stop: &mut Stop,
) -> Cloned {
    let Some(part) = cloning(dir) else {
        return Cloned::Failed(format!(
            "{} is no place for a clone: m8r keeps the names that end with {CLONING} for the \
             clones that are in progress. Give the repo another path",
            dir.display()
        ));
    };
    // m8r keeps that one, and it's nothing to remove.
    if is_dotfiles(record, &part) {
        return Cloned::Failed(format!(
            "git clones to {} first, and that's the checkout of the dotfiles repo. Give the \
             repo another path",
            part.display()
        ));
    }
    // No terminal clones now, so a clone that was cut off left this.
    if let Err(err) = remove(&part) {
        return Cloned::Failed(format!(
            "a clone that was cut off left {}, and m8r couldn't remove it ({err})",
            part.display()
        ));
    }
    let Some(parent) = dir.parent() else {
        return Cloned::Failed(format!("{} has no directory to be in", dir.display()));
    };
    if let Err(err) = fs::create_dir_all(parent) {
        return Cloned::Failed(format!("m8r couldn't make {} ({err})", parent.display()));
    }
    // What git says of the last clone. Its end goes into the error of a clone that failed.
    let printed = settings.data.join("clone.out");
    let output = match fs::File::create(&printed) {
        Ok(output) => output,
        Err(err) => {
            return Cloned::Failed(format!("m8r couldn't write {} ({err})", printed.display()))
        }
    };
    let line = clone_to(address, &part, dir);
    let apart = Apart {
        output: &output,
        limit: CLONE_LIMIT,
        most: Some(CLONE_PRINTED),
        stop,
    };
    let env = tools::unattended_git();
    let end = tools::run_line(&settings.shell, &line, parent, Some(apart), &env).await;
    let why = match end {
        Ok(End::Exited(Some(0))) => return Cloned::Done,
        // What's left of the clone goes at the next one.
        Ok(End::Interrupted) => return Cloned::Stopped,
        Ok(End::Exited(Some(127))) => "git wasn't found (exit status 127)".to_string(),
        Ok(End::Exited(Some(code))) => format!("git exited with status {code}"),
        Ok(End::Exited(None)) => "a signal killed git".to_string(),
        Ok(End::TimedOut) => format!(
            "the clone passed its time limit of {} minutes",
            CLONE_LIMIT.as_secs() / 60
        ),
        Ok(End::PrintedTooMuch) => "git printed more than m8r keeps".to_string(),
        Err(err) => format!("m8r couldn't start git ({err})"),
    };
    // Half a clone is of no use, and nothing else writes there now.
    let _ = remove(&part);
    Cloned::Failed(match said(&printed).as_str() {
        "" => why,
        said => format!("{why}: {said}"),
    })
}

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {
    async fn before_save<C>(self, _db: &C, insert: bool) -> std::result::Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
        if !insert && self.updated_at.is_unchanged() {
            let mut this = self;
            this.updated_at = sea_orm::ActiveValue::Set(chrono::Utc::now().into());
            Ok(this)
        } else {
            Ok(self)
        }
    }
}

impl Model {
    /// # Errors
    /// When the query fails.
    pub async fn list(db: &impl ConnectionTrait) -> ModelResult<Vec<Self>> {
        Ok(Entity::find().order_by_asc(Column::Path).all(db).await?)
    }

    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such repo.
    pub async fn find(db: &DatabaseConnection, id: i64) -> ModelResult<Self> {
        Entity::find_by_id(id)
            .one(db)
            .await?
            .ok_or_else(|| ModelError::EntityNotFound)
    }

    /// The repo whose clone is at `path`, however the path is written.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn at(db: &DatabaseConnection, path: &str) -> ModelResult<Option<Self>> {
        let record = settings::Model::get(db).await?;
        let repos = Self::list(db).await?;
        Ok(repos.into_iter().find(|repo| repo.is_at(&record, path)))
    }

    /// Two repos whose clones are one directory with the settings `record`, if there are
    /// such. A form never saves two of them, and a change of `repos_dir` could make them.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn in_one_clone(
        db: &impl ConnectionTrait,
        record: &settings::Model,
    ) -> ModelResult<Option<(Self, Self)>> {
        let mut seen: Vec<(PathBuf, Self)> = Vec::new();
        for repo in Self::list(db).await? {
            let dir = real(&repo.dir(record));
            if let Some((_, other)) = seen.iter().find(|(held, _)| *held == dir) {
                return Ok(Some((other.clone(), repo)));
            }
            seen.push((dir, repo));
        }
        Ok(None)
    }

    /// The repo of the project at `url`, a URL as `project_url` gives it.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn of_project(db: &DatabaseConnection, url: &str) -> ModelResult<Option<Self>> {
        let repos = Self::list(db).await?;
        Ok(repos.into_iter().find(|repo| repo.is(url)))
    }

    /// Add a repo. `git` says which shell starts `git`, which reads the project from the
    /// clone when `params` name none, and whether m8r clones a repo whose clone isn't there.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn create(
        db: &DatabaseConnection,
        git: impl Into<Git<'_>>,
        params: &Params,
    ) -> ModelResult<Checked<Self>> {
        let (path, url, dir) = match params.checked(db, git.into(), None).await? {
            Ok(checked) => checked,
            Err(problem) => return Ok(Err(problem)),
        };
        let mut repo = ActiveModel::new();
        repo.path = Set(path);
        repo.url = Set(url);
        let txn = db.begin().await?;
        let repo = repo.insert(&txn).await?;
        if let Some(problem) = repo.held(&txn, &dir).await? {
            return Ok(Err(problem));
        }
        txn.commit().await?;
        Ok(Ok(repo))
    }

    /// The repo whose clone is the checkout of the record's dotfiles repo, if there's one.
    /// No form saves such a repo, and a change of the settings could make one.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn at_dotfiles(
        db: &impl ConnectionTrait,
        record: &settings::Model,
    ) -> ModelResult<Option<Self>> {
        let repos = Self::list(db).await?;
        Ok(repos
            .into_iter()
            .find(|repo| is_dotfiles(record, &repo.dir(record))))
    }

    /// A terminal ran the line that clones the repo of `params` to `dir` (see
    /// `Params::clone_line`), and git said that it went well. If the clone is there, this
    /// saves its repo: the one that got the clone with what `params` say, or a new one.
    /// `was` is the repo that got the clone, as it was when the clone started (none: a new
    /// one). Its URL is the project's address on its forge, as for every repo: what
    /// `params` have, if that names a project, and else what the clone's `origin` says.
    /// None: there's no clone.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn cloned(
        db: &DatabaseConnection,
        git: impl Into<Git<'_>>,
        params: &Params,
        was: Option<&Self>,
        dir: &Path,
    ) -> ModelResult<Checked<Option<Self>>> {
        let git = git.into();
        if !dir.join(".git").exists() {
            return Ok(Ok(None));
        }
        // git can wait for a person, and the repos dir can change under it. Then the path
        // names another directory by now, and the clone isn't the one to save there.
        let record = settings::Model::get(db).await?;
        if record.dir_of(params.path.trim()) != dir {
            return Ok(Err(format!(
                "The repos dir changed while git cloned to {}. The clone is there: add the \
                 repo by its path.",
                dir.display()
            )));
        }
        let params = Params {
            path: params.path.clone(),
            url: cloned_project(&params.url),
        };
        let Some(was) = was else {
            return Ok(Self::create(db, git, &params).await?.map(Some));
        };
        // So can the repo: someone changed it or removed it, and what they said stays. A
        // URL that someone gave a repo which had none is such a change too. No tick gives
        // it one meanwhile: the clone's directory isn't there until the clone is whole.
        let now = Entity::find_by_id(was.id).one(db).await?;
        let same = |now: &Self| now.path == was.path && now.url == was.url;
        let Some(repo) = now.filter(same) else {
            return Ok(Err(format!(
                "The repo {} was changed or removed while git cloned to {}. The clone is \
                 there: add the repo by its path.",
                was.path,
                dir.display()
            )));
        };
        Ok(repo.revised(db, git, &params).await?.map(Some))
    }

    /// Why this repo, which was just written, can't stay. `checked` looked at the clone in
    /// `dir` before git read the origin, and a save of `repos_dir` or of another repo could
    /// come after that. Then the path is another directory by now, which nothing looked at,
    /// or the clone is another repo's. The database takes one writer at a time, so no save
    /// comes between this repo's write and this look.
    async fn held(&self, db: &impl ConnectionTrait, dir: &Path) -> ModelResult<Option<String>> {
        let record = settings::Model::get(db).await?;
        if self.dir(&record) != dir {
            return Ok(Some(format!(
                "The repos dir changed while m8r looked at {}. Save the repo again.",
                dir.display()
            )));
        }
        if is_dotfiles(&record, dir) {
            return Ok(Some(DOTFILES.to_string()));
        }
        let dir = real(dir);
        let repos = Self::list(db).await?;
        let other = repos
            .iter()
            .find(|other| other.id != self.id && real(&other.dir(&record)) == dir);
        Ok(other.map(|other| format!("m8r already has that clone: {}.", other.path)))
    }

    /// Change the repo: `params` are all that it has from you.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn revised(
        self,
        db: &DatabaseConnection,
        git: impl Into<Git<'_>>,
        params: &Params,
    ) -> ModelResult<Checked<Self>> {
        let (path, url, dir) = match params.checked(db, git.into(), Some(self.id)).await? {
            Ok(checked) => checked,
            Err(problem) => return Ok(Err(problem)),
        };
        let from = self.path.clone();
        let mut repo = self.into_active_model();
        repo.path = Set(path);
        repo.url = Set(url);
        let txn = db.begin().await?;
        let repo = repo.update(&txn).await?;
        if let Some(problem) = repo.held(&txn, &dir).await? {
            return Ok(Err(problem));
        }
        txn.commit().await?;
        // An error names the clone's path, so one about the path from before has nothing
        // left to clear it.
        if repo.path != from {
            errors::Model::clear_repo(db, &from).await?;
        }
        Ok(Ok(repo))
    }

    /// Change repo `id`: only what `changes` has.
    ///
    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such repo, or when a query fails.
    pub async fn change(
        db: &DatabaseConnection,
        git: impl Into<Git<'_>>,
        id: i64,
        changes: Changes,
    ) -> ModelResult<Checked<Self>> {
        let repo = Self::find(db, id).await?;
        let params = Params::changed(&repo, changes);
        repo.revised(db, git, &params).await
    }

    /// How many watchlist items are in the repo, and how many tasks run in it.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn uses(&self, db: &DatabaseConnection) -> ModelResult<(u64, u64)> {
        let items = watchlist_items::Entity::find()
            .filter(watchlist_items::Column::RepoId.eq(self.id))
            .count(db)
            .await?;
        let tasks = task_repos::Entity::find()
            .filter(task_repos::Column::RepoId.eq(self.id))
            .count(db)
            .await?;
        Ok((items, tasks))
    }

    /// Remove the repo, unless a watchlist item is in it or a task runs in it. Its runs
    /// stay in the history.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn removed(self, db: &DatabaseConnection) -> ModelResult<Checked<()>> {
        let (items, tasks) = self.uses(db).await?;
        if items + tasks > 0 {
            return Ok(Err(format!(
                "\"{}\" is in use: by {items} watchlist items and {tasks} tasks. Take \
                 them off it first.",
                self.path
            )));
        }
        let path = self.path.clone();
        self.delete(db).await?;
        errors::Model::clear_repo(db, &path).await?;
        Ok(Ok(()))
    }

    /// Where the clone is: the directory of its path, which the settings record says.
    #[must_use]
    pub fn dir(&self, record: &settings::Model) -> PathBuf {
        record.dir_of(&self.path)
    }

    /// Whether the repo's clone is at `path`, however the path is written.
    #[must_use]
    pub fn is_at(&self, record: &settings::Model, path: &str) -> bool {
        real(&self.dir(record)) == real(&record.dir_of(path))
    }

    /// Whether the repo's project is the one at `url`. A forge reads its paths without case.
    #[must_use]
    pub fn is(&self, url: &str) -> bool {
        !url.is_empty() && self.url.eq_ignore_ascii_case(url)
    }

    /// The directory that m8r clones this repo to by itself, and the address that it clones
    /// from. None: the clone is there, or m8r can't make it. Something else is at its place,
    /// that place is the dotfiles repo's, or the repo has no project to clone from.
    #[must_use]
    pub fn clone_from(&self, record: &settings::Model) -> Option<(PathBuf, String)> {
        let dir = self.dir(record);
        if there(&dir) || is_dotfiles(record, &dir) {
            return None;
        }
        Some((dir, clone_address(&self.url)?))
    }

    /// Clone each repo whose clone isn't there and whose URL names a project, where m8r
    /// manages its account: m8r knows where the clone goes and where it comes from. git
    /// clones over SSH, with the account's key, and with nobody there (see
    /// `tools::unattended_git`).
    ///
    /// Only the tick that holds the run lock calls this, before it starts a run. So no run
    /// starts in half a clone, and a restart waits for a clone as it waits for a run. A
    /// `stop` of m8r ends the clone in progress, and no other starts.
    ///
    /// A clone that fails is the repo's error, which the next clone of that repo takes
    /// back. m8r tries again after `CLONE_AGAIN`, and at once for a repo that changed.
    ///
    /// # Errors
    /// When a query fails, or the data directory can't be written.
    pub async fn clone_missing(
        db: &DatabaseConnection,
        settings: &Settings,
        stop: &mut Stop,
    ) -> Result<()> {
        if !settings.managed {
            return Ok(());
        }
        let record = settings::Model::get(db).await?;
        let mut missing = Vec::new();
        for repo in Self::list(db).await? {
            if let Some((dir, address)) = repo.clone_from(&record) {
                missing.push((repo, dir, address));
            }
        }
        let ids: Vec<i64> = missing.iter().map(|(repo, ..)| repo.id).collect();
        forget_marks(settings, &ids);
        if missing.is_empty() {
            return Ok(());
        }
        // A terminal has a clone in progress, and this can't tell where: the next tick looks
        // again.
        let Some(_alone) = clone_lock(settings, false)? else {
            return Ok(());
        };
        for (repo, dir, address) in missing {
            if stop.came() {
                return Ok(());
            }
            if failed_lately(settings, &repo) {
                continue;
            }
            let subject = errors::repo(&repo.path);
            match clone_alone(settings, &record, &dir, &address, stop).await {
                Cloned::Stopped => return Ok(()),
                Cloned::Done => {
                    tracing::info!(repo = repo.path, from = address, "m8r cloned a repo");
                    let _ = fs::remove_file(mark(settings, repo.id));
                    errors::Model::clear(db, &subject).await?;
                }
                Cloned::Failed(why) => {
                    tracing::warn!(
                        repo = repo.path,
                        from = address,
                        why,
                        "m8r couldn't clone a repo"
                    );
                    let mark = mark(settings, repo.id);
                    let kept = mark.parent().map_or(Ok(()), fs::create_dir_all);
                    kept.and_then(|()| fs::write(&mark, marked(&repo)))?;
                    let message = format!(
                        "{CLONE_FAILED} from {address}: {}. m8r tries again in {} minutes. To \
                         clone it yourself, from any address, choose the repo's Clone on the \
                         Repos page.",
                        why.trim_end_matches('.'),
                        CLONE_AGAIN.as_secs() / 60
                    );
                    errors::Model::raise(db, &subject, &message, None).await?;
                }
            }
        }
        Ok(())
    }

    /// Look at every repo, as a tick does. A clone that isn't there is an error until it is,
    /// unless m8r makes it: where `git` clones, a repo with a project gets its clone from
    /// `clone_missing`, and only a clone that failed is an error.
    /// A repo with no project gets the one that its clone's `origin` names, unless another
    /// repo has it: that's an error until one of the two goes.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn check(db: &DatabaseConnection, git: impl Into<Git<'_>>) -> ModelResult<()> {
        let git = git.into();
        let shell = git.shell;
        let record = settings::Model::get(db).await?;
        for repo in Self::list(db).await? {
            let (subject, dir) = (errors::repo(&repo.path), repo.dir(&record));
            if is_dotfiles(&record, &dir) {
                // No form saves such a repo, and the data can have one.
                let message = "Its clone is the checkout of the dotfiles repo, which m8r keeps \
                               itself: it pulls it and runs what it says, and a run there \
                               changes it under that. Remove this repo, or change its path to \
                               another clone.";
                errors::Model::raise(db, &subject, message, None).await?;
                continue;
            }
            if !dir.is_dir() {
                if git.clones && repo.clone_from(&record).is_some() {
                    // m8r makes this clone. What it said of one that failed stays until
                    // the next one: nothing else here is wrong.
                    let open = errors::Model::open_of(db, &subject).await?;
                    if !open.is_some_and(|open| open.message.starts_with(CLONE_FAILED)) {
                        errors::Model::clear(db, &subject).await?;
                    }
                    continue;
                }
                let message = if git.clones && repo.url.is_empty() && !there(&dir) {
                    format!(
                        "The clone isn't there: {} isn't a directory, and the repo has no \
                         URL to clone it from. A run there fails, until you give the repo its \
                         project's URL, clone it there yourself, or change its path.",
                        dir.display()
                    )
                } else {
                    format!(
                        "The clone isn't there: {} isn't a directory. A run there fails, until \
                         you clone the repo there or change its path.",
                        dir.display()
                    )
                };
                errors::Model::raise(db, &subject, &message, None).await?;
                continue;
            }
            let found = if repo.url.is_empty() {
                origin(shell, &dir).await
            } else {
                None
            };
            let Some(url) = found else {
                errors::Model::clear(db, &subject).await?;
                continue;
            };
            if let Some(other) = Self::of_project(db, &url).await? {
                let message = format!(
                    "Its origin is {url}, which is the project of the repo {}. A project has \
                     one repo, so remove one of the two.",
                    other.path
                );
                errors::Model::raise(db, &subject, &message, None).await?;
                continue;
            }
            let mut known = repo.into_active_model();
            known.url = Set(url);
            known.update(db).await?;
            errors::Model::clear(db, &subject).await?;
        }
        Ok(())
    }
}
