//! The repos that m8r works in. A repo is a clone, and the project on its forge. Its path is
//! from the settings record's `repos_dir`, unless it says its whole place. A task runs in
//! repos, and a watchlist item is in the repo whose project its URL names.

use std::path::{Path, PathBuf};

pub use super::_entities::repos::{ActiveModel, Column, Entity, Model};
use loco_rs::prelude::*;
use serde::{Deserialize, Serialize};

use super::{errors, settings, task_repos, watchlist_items, Checked};
use crate::{dotfiles, tools};

pub type Repos = Entity;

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
    /// here, the clone's `origin` says it, if it can.
    async fn checked(
        &self,
        db: &DatabaseConnection,
        shell: &str,
        id: Option<i64>,
    ) -> ModelResult<Checked<(String, String, PathBuf)>> {
        let record = settings::Model::get(db).await?;
        let path = self.path.trim();
        if path.is_empty() {
            return Ok(Err(format!(
                "Give the repo a path: where its clone is in {}, such as group/project. A path \
                 that starts with / or ~ says its whole place.",
                record.repos_dir
            )));
        }
        let dir = record.dir_of(path);
        if is_dotfiles(&record, &dir) {
            return Ok(Err(DOTFILES.to_string()));
        }
        if !dir.is_dir() {
            return Ok(Err(format!(
                "A repo is a clone that's there, and {} isn't a directory. A path such as \
                 group/project is from the repos dir, {}. One that starts with / or ~ says its \
                 whole place.",
                dir.display(),
                record.repos_dir
            )));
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
            let Some(url) = project_url(&self.url) else {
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
        Ok(Ok((path.to_string(), url, dir)))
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

    /// Add a repo. `shell` starts `git`, which reads the project from the clone when `params`
    /// name none.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn create(
        db: &DatabaseConnection,
        shell: &str,
        params: &Params,
    ) -> ModelResult<Checked<Self>> {
        let (path, url, dir) = match params.checked(db, shell, None).await? {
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
        shell: &str,
        params: &Params,
        was: Option<&Self>,
        dir: &Path,
    ) -> ModelResult<Checked<Option<Self>>> {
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
            return Ok(Self::create(db, shell, &params).await?.map(Some));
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
        Ok(repo.revised(db, shell, &params).await?.map(Some))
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
        shell: &str,
        params: &Params,
    ) -> ModelResult<Checked<Self>> {
        let (path, url, dir) = match params.checked(db, shell, Some(self.id)).await? {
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
        shell: &str,
        id: i64,
        changes: Changes,
    ) -> ModelResult<Checked<Self>> {
        let repo = Self::find(db, id).await?;
        let params = Params::changed(&repo, changes);
        repo.revised(db, shell, &params).await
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

    /// Look at every repo, as a tick does. A clone that isn't there is an error until it is.
    /// A repo with no project gets the one that its clone's `origin` names, unless another
    /// repo has it: that's an error until one of the two goes.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn check(db: &DatabaseConnection, shell: &str) -> ModelResult<()> {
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
                let message = format!(
                    "The clone isn't there: {} isn't a directory. A run there fails, until you \
                     clone the repo there or change its path.",
                    dir.display()
                );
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
