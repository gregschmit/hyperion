use std::collections::HashSet;

pub use super::_entities::tasks::{ActiveModel, Column, Entity, Model};
use hron::Schedule;
use jiff::Zoned;
use loco_rs::prelude::*;
use serde::{Deserialize, Deserializer, Serialize};

use super::{
    errors, repos, runs, settings, task_repos,
    watchlist_items::{Action, Category},
    Checked,
};
use crate::prompts;

pub type Tasks = Entity;

/// The units of an interval, as hron spells them.
const INTERVAL_UNITS: [&str; 8] = [
    "min", "mins", "minute", "minutes", "hour", "hours", "hr", "hrs",
];

/// Which of its repo's watchlist items a task's runs get.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Items {
    None,
    All,
    Of(Category),
}

impl Items {
    pub const CHOICES: [Self; 4] = [
        Self::None,
        Self::All,
        Self::Of(Category::Issues),
        Self::Of(Category::Requests),
    ];

    pub(crate) fn action(self, name: &str) -> Checked<Option<Action>> {
        let name = name.trim();
        if name == "all" {
            return Ok(None);
        }
        let category = match self {
            Self::None => {
                return Err("Choose a watchlist category before filtering by action.".to_string())
            }
            Self::All => None,
            Self::Of(category) => Some(category),
        };
        Action::parse(name)
            .ok_or_else(|| {
                "A task's action must be all, triage, review, work or blank.".to_string()
            })?
            .for_category(category)
            .map(Some)
    }

    /// As a task keeps it: blank for none, `all`, or a category's name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::All => "all",
            Self::Of(category) => category.as_str(),
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::CHOICES
            .into_iter()
            .find(|items| items.as_str() == text.trim())
    }
}

/// A list as text, one to a line: a task's times, as its form sends them and as it keeps
/// them, and the paths of its repos. The API may send an array. Not commas: an hron or cron
/// expression has its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Lines(String);

impl Lines {
    /// What's on the list.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        lines(&self.0)
    }
}

impl From<&str> for Lines {
    fn from(text: &str) -> Self {
        Self(text.to_string())
    }
}

impl<'de> Deserialize<'de> for Lines {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Sent {
            Text(String),
            List(Vec<String>),
        }
        Ok(match Sent::deserialize(deserializer)? {
            Sent::Text(text) => Self(text),
            Sent::List(list) => Self(list.join("\n")),
        })
    }
}

/// The lines of `text` that say something, with no space around them.
pub(crate) fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|line| !line.is_empty())
}

/// What a task's form and the API send.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Params {
    /// What the task is called: what it's for, in your words.
    pub name: String,
    /// Which of its repo's watchlist items a run gets: `all`, or a category's name. Blank: no
    /// items.
    pub category: String,
    /// Match a single action (blank for done) or "all".
    pub action: String,
    /// How many items a run gets at most: items with an action come first.
    /// 0: all of them.
    pub max_items: u32,
    /// The repos that the runs start in, one run in each: the repos' paths, as m8r has them.
    pub repos: Lines,
    /// When it runs: hron expressions, or five-field cron expressions. It runs at each one's
    /// times. Blank: it runs only when asked.
    pub when: Lines,
    /// Whether it runs at its times. Off, it starts nothing by itself.
    pub enabled: bool,
    pub command: String,
    pub prompt: String,
}

impl Default for Params {
    /// Blank, and on: a task runs at its times unless someone turns it off.
    fn default() -> Self {
        Self {
            name: String::new(),
            category: String::new(),
            action: "all".to_string(),
            max_items: 0,
            repos: Lines::default(),
            when: Lines::default(),
            enabled: true,
            command: String::new(),
            prompt: String::new(),
        }
    }
}

/// What changes on a task: only what's there.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Changes {
    pub name: Option<String>,
    pub category: Option<String>,
    pub action: Option<String>,
    pub max_items: Option<u32>,
    pub repos: Option<Lines>,
    pub when: Option<Lines>,
    pub enabled: Option<bool>,
    pub command: Option<String>,
    pub prompt: Option<String>,
}

impl Changes {
    /// On or off, if that's all that these change.
    fn only_enabled(&self) -> Option<bool> {
        match self {
            Self {
                enabled: Some(enabled),
                name: None,
                category: None,
                action: None,
                max_items: None,
                repos: None,
                when: None,
                command: None,
                prompt: None,
            } => Some(*enabled),
            _ => None,
        }
    }
}

/// A task and its repos: what the pages and the API show.
pub type Listed = (Model, Vec<repos::Model>);

impl Params {
    /// A new task's form: the agent's command, every item, and the prompt that names
    /// m8r's parts.
    #[must_use]
    pub fn starter(agent: &str) -> Self {
        Self {
            category: Items::All.as_str().to_string(),
            command: agent.to_string(),
            prompt: prompts::STARTER.to_string(),
            ..Self::default()
        }
    }

    /// The task as it is, with `changes`.
    #[must_use]
    pub fn changed((task, repos): &Listed, changes: Changes) -> Self {
        let paths: Vec<&str> = repos.iter().map(|repo| repo.path.as_str()).collect();
        Self {
            name: changes.name.unwrap_or_else(|| task.name.clone()),
            category: changes.category.unwrap_or_else(|| task.category.clone()),
            action: changes.action.unwrap_or_else(|| task.action.clone()),
            max_items: changes.max_items.unwrap_or_else(|| task.max_items()),
            repos: changes
                .repos
                .unwrap_or_else(|| paths.join("\n").as_str().into()),
            when: changes.when.unwrap_or_else(|| task.when.as_str().into()),
            enabled: changes.enabled.unwrap_or(task.enabled),
            command: changes.command.unwrap_or_else(|| task.command.clone()),
            prompt: changes.prompt.unwrap_or_else(|| task.prompt.clone()),
        }
    }

    /// Why these can't be saved, if they can't.
    fn problem(&self) -> Option<String> {
        if self.name.trim().is_empty() {
            return Some("Give the task a name.".to_string());
        }
        if Items::parse(&self.category).is_none() {
            return Some(
                "A task's category is all, issues or pull/merge requests: the watchlist \
                 items of their repo that its runs get. Blank: no items."
                    .to_string(),
            );
        }
        if self.repos.iter().next().is_none() {
            return Some("Say which repos the task runs in.".to_string());
        }
        if self.command.trim().is_empty() {
            return Some("Say which command the task runs.".to_string());
        }
        // No time at all is fine: the task then runs only when asked.
        self.when.iter().find_map(|time| parse(time).err())
    }

    /// The repos that these name, or why they can't be saved for task `id` (none: a new
    /// one). A repo is one that m8r has, and the prompt must compile with what a run would get
    /// now.
    async fn checked(
        &self,
        db: &DatabaseConnection,
        id: Option<i64>,
    ) -> ModelResult<Checked<Vec<repos::Model>>> {
        if let Some(problem) = self.problem() {
            return Ok(Err(problem));
        }
        let name = self.name.trim();
        let named = Entity::find().filter(Column::Name.eq(name)).one(db).await?;
        if named.is_some_and(|other| Some(other.id) != id) {
            return Ok(Err(format!("There's already a task \"{name}\".")));
        }
        // Each repo once, however its path is written: two runs mustn't work in one clone.
        let mut repos: Vec<repos::Model> = Vec::new();
        for path in self.repos.iter() {
            let Some(repo) = repos::Model::at(db, path).await? else {
                return Ok(Err(format!(
                    "\"{path}\" isn't one of m8r's repos. Add it to the repos first."
                )));
            };
            if repos.iter().all(|known| known.id != repo.id) {
                repos.push(repo);
            }
        }
        // By path, as a list has them.
        repos.sort_by(|one, other| one.path.cmp(&other.path));
        // A run may have a prompt of its own or none, and a template can tell the two apart.
        for run_prompt in ["", prompts::RUN_PROMPT] {
            if let Err(problem) = self.compile(db, repos.first(), run_prompt).await? {
                return Ok(Err(problem));
            }
        }
        Ok(Ok(repos))
    }

    /// Compile the prompt for this repo, as a run with `run_prompt` for its own gets it, or
    /// explain why it cannot be saved.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn compile(
        &self,
        db: &DatabaseConnection,
        repo: Option<&repos::Model>,
        run_prompt: &str,
    ) -> ModelResult<Checked<String>> {
        let items = Items::parse(&self.category).unwrap_or(Items::None);
        prompts::compile(
            db,
            repo,
            items,
            &self.action,
            self.max_items,
            &self.prompt,
            run_prompt,
        )
        .await
    }
}

/// Read one of a task's times: an hron expression such as `every weekday at 06:00`, or a
/// five-field cron expression such as `0 6 * * 1-5`, which hron turns into one of its own.
///
/// # Errors
/// A message that says what's wrong with it.
pub fn parse(text: &str) -> std::result::Result<Schedule, String> {
    let text = text.trim();
    // Cron starts with a number or a star, and hron never does.
    if text.starts_with(|first: char| first.is_ascii_digit() || first == '*') {
        return Schedule::from_cron(text)
            .map_err(|err| format!("m8r can't use that cron expression: {err}."));
    }
    Schedule::parse(&whole_day(text)).map_err(|err| err.display_rich())
}

/// The next time after `at` of `times`, which has one time to a line as a task's `when`
/// has: the earliest of them, on the clock of `at`. None when m8r can read none of them, or
/// none has a time to come.
#[must_use]
pub fn next_of(times: &str, at: &Zoned) -> Option<Zoned> {
    lines(times)
        .filter_map(|time| on_clock_of(parse(time).ok()?, at).next_from(at))
        .min_by_key(Zoned::timestamp)
}

/// hron wants a window on an interval: `every 12 hours from 00:00 to 23:59`. An interval
/// without one, such as `every 12 hours` or `every hour`, means the whole day.
fn whole_day(text: &str) -> String {
    let is = |word: Option<&&str>, wanted: &[&str]| {
        word.is_some_and(|word| wanted.contains(&word.to_ascii_lowercase().as_str()))
    };
    let mut words: Vec<&str> = text.split_whitespace().collect();
    if !is(words.first(), &["every"]) {
        return text.to_string();
    }
    if is(words.get(1), &INTERVAL_UNITS) {
        words.insert(1, "1");
    }
    let counted = words.get(1).is_some_and(|word| word.parse::<u32>().is_ok());
    if counted && is(words.get(2), &INTERVAL_UNITS) && !is(words.get(3), &["from"]) {
        words.splice(3..3, ["from", "00:00", "to", "23:59"]);
    }
    words.join(" ")
}

/// A time that names no time zone is on the clock of `at`, the server's. hron alone would
/// take UTC.
fn on_clock_of(time: Schedule, at: &Zoned) -> Schedule {
    if time.timezone().is_some() {
        return time;
    }
    let Some(zone) = at.time_zone().iana_name() else {
        return time;
    };
    let mut parts = time.to_parts();
    parts.timezone = Some(zone.to_string());
    Schedule::from_parts(parts).unwrap_or(time)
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
    /// Every task with its repos, by name. The ones with no times come first: someone must
    /// ask for their runs, so they're the ones to find.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn list(db: &DatabaseConnection) -> ModelResult<Vec<Listed>> {
        let mut tasks = Entity::find()
            .find_with_related(repos::Entity)
            .all(db)
            .await?;
        tasks.sort_by(|(one, _), (other, _)| {
            let timed = |task: &Self| task.times().next().is_some();
            (timed(one), &one.name).cmp(&(timed(other), &other.name))
        });
        for (_, repos) in &mut tasks {
            repos.sort_by(|one, other| one.path.cmp(&other.path));
        }
        Ok(tasks)
    }

    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such task.
    pub async fn find(db: &DatabaseConnection, id: i64) -> ModelResult<Listed> {
        let task = Entity::find_by_id(id)
            .one(db)
            .await?
            .ok_or_else(|| ModelError::EntityNotFound)?;
        let repos = task.repos(db).await?;
        Ok((task, repos))
    }

    /// The repos that the task's runs start in: one run in each, side by side.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn repos(&self, db: &DatabaseConnection) -> ModelResult<Vec<repos::Model>> {
        Ok(self
            .find_related(repos::Entity)
            .order_by_asc(repos::Column::Path)
            .all(db)
            .await?)
    }

    /// # Errors
    /// When a query fails.
    pub async fn create(db: &DatabaseConnection, params: &Params) -> ModelResult<Checked<Listed>> {
        let repos = match params.checked(db, None).await? {
            Ok(repos) => repos,
            Err(problem) => return Ok(Err(problem)),
        };
        let txn = db.begin().await?;
        let mut task = ActiveModel::new();
        task.set(params);
        let task = task.insert(&txn).await?;
        task.run_in(&txn, &repos).await?;
        txn.commit().await?;
        Ok(Ok((task, repos)))
    }

    /// Change the task: `params` are all that it has from you.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn revised(
        self,
        db: &DatabaseConnection,
        params: &Params,
    ) -> ModelResult<Checked<Listed>> {
        let repos = match params.checked(db, Some(self.id)).await? {
            Ok(repos) => repos,
            Err(problem) => return Ok(Err(problem)),
        };
        let was_enabled = self.enabled;
        let txn = db.begin().await?;
        let mut task = self.into_active_model();
        task.set(params);
        let task = task.update(&txn).await?;
        task.run_in(&txn, &repos).await?;
        txn.commit().await?;
        // A repo that left the task leaves nothing behind: no run that waits to start
        // there, and no error that only a run there could clear. A task that was turned
        // off leaves no run that waits at all.
        let waits_in: &[repos::Model] = if was_enabled && !task.enabled {
            &[]
        } else {
            &repos
        };
        runs::Model::unqueue(db, task.id, waits_in).await?;
        let paths = repos.iter().map(|repo| repo.path.as_str());
        errors::Model::clear_task(db, task.id, paths).await?;
        Ok(Ok((task, repos)))
    }

    /// Change task `id`: only what `changes` has.
    ///
    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such task, or when a query fails.
    pub async fn change(
        db: &DatabaseConnection,
        id: i64,
        changes: Changes,
    ) -> ModelResult<Checked<Listed>> {
        if let Some(enabled) = changes.only_enabled() {
            return Ok(Ok(Self::switch(db, id, enabled).await?));
        }
        let listed = Self::find(db, id).await?;
        let params = Params::changed(&listed, changes);
        listed.0.revised(db, &params).await
    }

    /// Turn task `id` on or off, and check nothing else of it: off must work for a
    /// task that can't be saved as it is, too. Off, it starts nothing at its times, and
    /// its runs that wait are dropped.
    ///
    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such task, or when a query fails.
    pub async fn switch(db: &DatabaseConnection, id: i64, enabled: bool) -> ModelResult<Listed> {
        let (task, repos) = Self::find(db, id).await?;
        let stopped = task.enabled && !enabled;
        let mut task = task.into_active_model();
        task.enabled = Set(enabled);
        let task = task.update(db).await?;
        if stopped {
            runs::Model::unqueue(db, task.id, &[]).await?;
        }
        Ok((task, repos))
    }

    /// Remove task `id`, and its runs that wait with it: a queued run needs its task to
    /// start. Its other runs stay in the history.
    ///
    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such task, or when a query fails.
    pub async fn remove(db: &DatabaseConnection, id: i64) -> ModelResult<()> {
        let (task, _) = Self::find(db, id).await?;
        // Both or neither, so no queued run is left without its task.
        let txn = db.begin().await?;
        runs::Model::unqueue(&txn, id, &[]).await?;
        task.delete(&txn).await?;
        txn.commit().await?;
        // No run of it can go well any more, so its errors are over.
        errors::Model::clear_task(db, id, []).await
    }

    /// Queue runs of task `id` now, because someone asked: one in each of the repos that
    /// `params` choose, with the prompt that they hold. The next tick starts them, whether
    /// the task is on or off, which is about its times alone.
    ///
    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such task, or when a query fails.
    pub async fn run(
        db: &DatabaseConnection,
        id: i64,
        params: &runs::Params,
    ) -> ModelResult<Checked<Vec<runs::Model>>> {
        let (task, repos) = Self::find(db, id).await?;
        let record = settings::Model::get(db).await?;
        let repos = match params.chosen(&record, &repos) {
            Ok(repos) => repos,
            Err(problem) => return Ok(Err(problem)),
        };
        let queued = runs::Model::queue(db, &task, &repos, &params.prompt).await?;
        if queued.is_empty() {
            // Someone changed the task at this moment, and it left the chosen repos.
            return Ok(Err("The task no longer runs in those repos.".to_string()));
        }
        Ok(Ok(queued))
    }

    /// Make `repos` the ones that the task runs in.
    async fn run_in<C: ConnectionTrait>(&self, db: &C, repos: &[repos::Model]) -> ModelResult<()> {
        task_repos::Entity::delete_many()
            .filter(task_repos::Column::TaskId.eq(self.id))
            .exec(db)
            .await?;
        for repo in repos {
            let row = task_repos::ActiveModel {
                task_id: Set(self.id),
                repo_id: Set(repo.id),
            };
            row.insert(db).await?;
        }
        Ok(())
    }

    /// Which of its repo's watchlist items a run of the task gets.
    #[must_use]
    pub fn items(&self) -> Items {
        Items::parse(&self.category).unwrap_or(Items::None)
    }

    /// How many items a run gets at most, as a count. 0: all of them.
    #[must_use]
    pub fn max_items(&self) -> u32 {
        u32::try_from(self.max_items).unwrap_or_default()
    }

    /// When the task runs: each of these is an hron or a cron expression. None: it runs only
    /// when asked.
    pub fn times(&self) -> impl Iterator<Item = &str> {
        lines(&self.when)
    }

    /// Whether the task is on, and one of its times comes in the minute of `at`.
    #[must_use]
    pub fn is_due(&self, at: &Zoned) -> bool {
        self.enabled
            && self
                .times()
                .filter_map(|time| parse(time).ok())
                .any(|time| on_clock_of(time, at).matches(at))
    }

    /// The task's next time after `at`, on the clock of `at`. None while it's off, and for a
    /// task with no times.
    #[must_use]
    pub fn next(&self, at: &Zoned) -> Option<Zoned> {
        if !self.enabled {
            return None;
        }
        let next = self
            .times()
            .filter_map(|time| on_clock_of(parse(time).ok()?, at).next_from(at))
            .min_by_key(Zoned::timestamp)?;
        Some(next.with_time_zone(at.time_zone().clone()))
    }
}

impl ActiveModel {
    fn set(&mut self, params: &Params) {
        self.name = Set(params.name.trim().to_string());
        self.category = Set(params.category.trim().to_string());
        self.action = Set(params.action.trim().to_string());
        self.max_items = Set(i64::from(params.max_items));
        // As hron writes them, so the pages show how m8r read them.
        let mut seen = HashSet::new();
        let times: Vec<String> = params
            .when
            .iter()
            .map(|time| parse(time).map_or_else(|_| time.to_string(), |read| read.to_string()))
            .filter(|time| seen.insert(time.clone()))
            .collect();
        self.when = Set(times.join("\n"));
        self.enabled = Set(params.enabled);
        self.command = Set(params.command.trim().to_string());
        self.prompt = Set(params.prompt.clone());
    }
}
