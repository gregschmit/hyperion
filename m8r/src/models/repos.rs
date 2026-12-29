//! The repos that m8r works in. A repo is a clone, and the project on its forge. Its path is
//! from the settings record's `repos_dir`, unless it says its whole place. A task runs in
//! repos, and a watchlist item is in the repo whose project its URL names.

use std::path::{Path, PathBuf};

pub use super::_entities::repos::{ActiveModel, Column, Entity, Model};
use loco_rs::prelude::*;
use serde::{Deserialize, Serialize};

use super::{errors, settings, task_repos, watchlist_items, Checked};
use crate::tools;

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

/// `dir` as the system knows it, so that two ways to write one directory are the same. A
/// directory that isn't there stays as it's written.
fn real(dir: &Path) -> PathBuf {
    dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())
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

impl Params {
    /// The repo as it is, with `changes`.
    #[must_use]
    pub fn changed(repo: &Model, changes: Changes) -> Self {
        Self {
            path: changes.path.unwrap_or_else(|| repo.path.clone()),
            url: changes.url.unwrap_or_else(|| repo.url.clone()),
        }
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
        if !dir.is_dir() {
            return Ok(Err(format!(
                "A repo is a clone that's there, and {} isn't a directory. A path such as \
                 group/project is from the repos dir, {}. One that starts with / or ~ says its \
                 whole place.",
                dir.display(),
                record.repos_dir
            )));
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
/// read.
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
    project_url(
        output
            .stdout
            .lines()
            .rfind(|line| !line.trim().is_empty())?,
    )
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
