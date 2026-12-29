//! The settings record: one row that says who m8r is on its host. It has the name of the
//! account that m8r runs as, the developer's dotfiles repo, the directory that a repo's path
//! is from, and the account's SSH key pair.
//!
//! It isn't `crate::settings::Settings`. That one is the `settings:` block of the config
//! file, which an install is given. The record is what the developer says in the pages.
//!
//! Where the config says `managed`, which is in the container, m8r also sees to the account:
//! see `Managed`. Everywhere else it only keeps the record.
//!
//! The row holds the private key. So nothing prints a row or sends one: a page and the API
//! take the fields that they show (see `views::api::settings`).

use std::{
    ffi::OsStr,
    fs,
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};

pub use super::_entities::settings::{ActiveModel, Column, Entity, Model};
use loco_rs::prelude::*;
use serde::Deserialize;
use tokio::process::Command;

use super::{errors, repos, Checked};
use crate::settings::Settings;

/// The id of the one row. The table's check takes no other.
const ID: i64 = 1;

/// How long `id` or `ssh-keygen` gets to answer.
const TOOL_LIMIT: Duration = Duration::from_secs(15);

/// The longest name that Linux gives an account.
const USERNAME_LENGTH: usize = 32;

/// What changes on the record: only what's there. Nobody sets the key pair. m8r refuses a
/// field that it doesn't know: a misspelled `repos_dir` would else change nothing.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Changes {
    pub username: Option<String>,
    pub dotfiles_repo: Option<String>,
    pub repos_dir: Option<String>,
}

impl Changes {
    /// These changes with each field as it's kept, or why one of them can't be saved.
    fn checked(&self) -> Checked<Self> {
        let username = match self.username.as_deref().map(str::trim) {
            // Blank: m8r was told no name.
            Some("") => Some(String::new()),
            Some(name) => Some(account_name(name)?),
            None => None,
        };
        let dotfiles_repo = self.dotfiles_repo.as_deref().map(clone_source);
        let repos_dir = self.repos_dir.as_deref().map(whole_place);
        Ok(Self {
            username,
            dotfiles_repo: dotfiles_repo.transpose()?,
            repos_dir: repos_dir.transpose()?,
        })
    }
}

/// The name of a Unix account, or why `name` isn't one.
fn account_name(name: &str) -> Checked<String> {
    let mut letters = name.chars();
    let starts = letters
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == '_');
    let goes_on = letters.all(|letter| {
        letter.is_ascii_lowercase() || letter.is_ascii_digit() || "_-".contains(letter)
    });
    if !starts || !goes_on || name.len() > USERNAME_LENGTH {
        return Err(format!(
            "A username is the name of a Unix account: a lowercase letter or _ first, then \
             lowercase letters, digits, _ and -, and {USERNAME_LENGTH} characters at most."
        ));
    }
    Ok(name.to_string())
}

/// A dotfiles repo as `git clone` takes it, or why `text` isn't one. Blank: there's none.
fn clone_source(text: &str) -> Checked<String> {
    let source = text.trim();
    // One word, which git can't take for an option.
    let one_word = !source
        .chars()
        .any(|letter| letter.is_whitespace() || letter.is_control());
    if source.starts_with('-') || !one_word {
        return Err("A dotfiles repo is what `git clone` takes, such as \
             git@git.example.com:you/dotfiles.git: one word, which doesn't start with -."
            .to_string());
    }
    Ok(source.to_string())
}

/// A directory that the repos' paths can be from, or why `text` isn't one. It says its whole
/// place, so that it's the same directory whatever m8r was started in.
fn whole_place(text: &str) -> Checked<String> {
    let dir = text.trim();
    let whole = dir == "~" || dir.starts_with("~/") || dir.starts_with('/');
    if !whole || dir.chars().any(char::is_control) {
        return Err(
            "A repos dir says its whole place: it starts with ~/ or with /, such as ~/git."
                .to_string(),
        );
    }
    Ok(dir.to_string())
}

/// The home of the account that m8r runs as.
fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// A place that's written whole: `~` and what follows `~/` are in `home`, and a full path
/// stays. A `~` that isn't the home's stays a name.
fn place(written: &str, home: &Path) -> PathBuf {
    let inside = match written.strip_prefix("~/") {
        // One more slash would make a full path of it, which is nowhere in the home.
        Some(inside) => inside.trim_start_matches('/'),
        None if written == "~" => "",
        None => written,
    };
    // Joining a full path gives that path.
    home.join(inside)
}

/// The directory of a repo's `path`, with the home at `home`. The path is from `repos_dir`,
/// unless it says its whole place: `/srv/project`, or `~/elsewhere/project`.
#[must_use]
pub fn dir_of(repos_dir: &str, path: &str, home: &Path) -> PathBuf {
    let path = path.trim();
    if path.starts_with('/') || path.starts_with('~') {
        return place(path, home);
    }
    place(repos_dir.trim(), home).join(path)
}

/// What m8r needs to see to its account. It does that only where the config says `managed`,
/// which is in the container: there the account is m8r's own. Anywhere else the home is the
/// developer's, and m8r reads and writes nothing in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Managed {
    /// The name that the account has now.
    pub username: String,
    /// The account's home, where `.ssh` is.
    pub home: PathBuf,
    /// m8r's data directory, where the `username` file is.
    pub data: PathBuf,
    /// The host of `settings.url`, which the comment of a new key names.
    pub host: String,
}

impl Managed {
    /// The account that this process runs as, or none where m8r doesn't manage it.
    ///
    /// # Errors
    /// When the `settings:` block is missing a key, or the system can't say who the account
    /// is.
    pub async fn of(ctx: &AppContext) -> Result<Option<Self>> {
        let settings = Settings::from_context(ctx)?;
        if !settings.managed {
            return Ok(None);
        }
        let account = Self::account(&settings).await;
        account.map(Some).map_err(|problem| Error::string(&problem))
    }

    /// The account that this process runs as, or why the system can't say.
    async fn account(settings: &Settings) -> Checked<Self> {
        let home = std::env::home_dir().ok_or("m8r's account has no home.")?;
        let id = system("id", ["-un"]).await?;
        let username = String::from_utf8_lossy(&id.stdout).trim().to_string();
        if !id.status.success() || username.is_empty() {
            return Err(format!(
                "id can't say which account m8r runs as. {}",
                said(&id)
            ));
        }
        let url = url::Url::parse(&settings.url).ok();
        let host = url.as_ref().and_then(url::Url::host_str);
        Ok(Self {
            username,
            home,
            data: settings.data.clone(),
            host: host.unwrap_or_default().to_string(),
        })
    }

    /// The file that says which name the account must have. The container's entrypoint
    /// reads it at its start, renames the account and moves its home.
    #[must_use]
    pub fn username_file(&self) -> PathBuf {
        self.data.join("username")
    }

    /// Put `username` in the `username` file, unless that's what it says.
    fn write_username(&self, username: &str) -> io::Result<()> {
        let file = self.username_file();
        if fs::read_to_string(&file).is_ok_and(|held| held.trim() == username) {
            return Ok(());
        }
        fs::create_dir_all(&self.data)?;
        // A whole file takes the place of the one that's there: the entrypoint never reads
        // half a name.
        let new = self.data.join("username.new");
        fs::write(&new, format!("{username}\n"))?;
        fs::rename(new, file)
    }

    /// Whether the system has an account called `name`, or why `id` can't say.
    async fn has_account(name: &str) -> Checked<bool> {
        Ok(system("id", ["-u", name]).await?.status.success())
    }

    /// Whether the account can't take `name`, because another account has it. The entrypoint
    /// can't rename the account to such a name, and then the container doesn't start.
    async fn is_taken(&self, name: &str) -> Checked<bool> {
        Ok(name != self.username && Self::has_account(name).await?)
    }
}

/// Run a tool of the system itself: `id`, or `ssh-keygen`. Not through the login shell, so
/// it works before the account has its dotfiles. Of m8r's environment it gets the `PATH`
/// and nothing else.
async fn system<S: AsRef<OsStr>>(tool: &str, args: impl IntoIterator<Item = S>) -> Checked<Output> {
    let mut command = Command::new(tool);
    command
        .args(args)
        .env_clear()
        .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(TOOL_LIMIT, command.output()).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(err)) if err.kind() == io::ErrorKind::NotFound => {
            Err(format!("{tool} isn't installed."))
        }
        Ok(Err(err)) => Err(format!("{tool} didn't start: {err}.")),
        Err(_) => Err(format!("{tool} gave no answer in time.")),
    }
}

/// What a tool said went wrong, in one line. Only its stderr: nothing that it made is in a
/// message.
fn said(output: &Output) -> String {
    let said = String::from_utf8_lossy(&output.stderr);
    let said: Vec<&str> = said.split_whitespace().collect();
    if said.is_empty() {
        return "It said nothing.".to_string();
    }
    format!("It said: {}", said.join(" "))
}

/// A key pair. It has no `Debug`: nothing prints a private key.
struct Keys {
    public: String,
    private: String,
}

/// Where the account's key pair is in its home.
struct KeyFiles {
    dir: PathBuf,
    private: PathBuf,
    public: PathBuf,
}

impl KeyFiles {
    fn of(home: &Path) -> Self {
        let dir = home.join(".ssh");
        Self {
            private: dir.join("id_ed25519"),
            public: dir.join("id_ed25519.pub"),
            dir,
        }
    }

    /// The pair that the home has, or a new one that names m8r and `host`.
    async fn found_or_made(&self, host: &str) -> Checked<Keys> {
        if let Some(found) = self.read().await? {
            return Ok(found);
        }
        let comment = match host {
            "" => "m8r".to_string(),
            host => format!("m8r@{host}"),
        };
        self.make(&comment).await?;
        let made = self.read().await?;
        made.ok_or_else(|| format!("ssh-keygen left no SSH key in {}.", self.dir.display()))
    }

    /// The pair that the home has, or none. The forges may know it already, so it's the one
    /// to keep.
    ///
    /// The public key is what the private key says, and never what the `.pub` beside it
    /// holds. The pages show the public key, and that file can hold anything: another key,
    /// or a copy of the private one.
    async fn read(&self) -> Checked<Option<Keys>> {
        if !self.private.is_file() {
            return Ok(None);
        }
        let private = fs::read_to_string(&self.private).map_err(|err| self.cant("read", &err))?;
        if private.trim().is_empty() {
            return Err(format!(
                "The SSH key in {} is blank. Remove its files, and m8r makes a new key at its \
                 next start.",
                self.dir.display()
            ));
        }
        let public = self.derive().await?;
        Ok(Some(Keys { public, private }))
    }

    /// The public key of the private one in the home, as `ssh-keygen` reads it.
    async fn derive(&self) -> Checked<String> {
        // `ssh-keygen` reads no private key that another account can read.
        fs::set_permissions(&self.private, fs::Permissions::from_mode(0o600))
            .map_err(|err| self.cant("read", &err))?;
        let args = [
            OsStr::new("-y"),
            OsStr::new("-P"),
            OsStr::new(""),
            OsStr::new("-f"),
            self.private.as_os_str(),
        ];
        let derived = system("ssh-keygen", args).await?;
        let public = String::from_utf8_lossy(&derived.stdout);
        let public = public.lines().next().unwrap_or_default().trim();
        if !derived.status.success() || public.is_empty() {
            return Err(format!(
                "ssh-keygen can't read {} to say its public key. {} m8r can't use a key that \
                 has a passphrase. Remove the key's files, and m8r makes a new key at its next \
                 start.",
                self.private.display(),
                said(&derived)
            ));
        }
        Ok(public.to_string())
    }

    /// Make a new Ed25519 pair in the home, with no passphrase: nobody is there to type one.
    async fn make(&self, comment: &str) -> Checked<()> {
        self.make_dir().map_err(|err| self.cant("write", &err))?;
        let args = [
            OsStr::new("-q"),
            OsStr::new("-t"),
            OsStr::new("ed25519"),
            OsStr::new("-N"),
            OsStr::new(""),
            OsStr::new("-C"),
            OsStr::new(comment),
            OsStr::new("-f"),
            self.private.as_os_str(),
        ];
        let made = system("ssh-keygen", args).await?;
        if !made.status.success() {
            return Err(format!(
                "ssh-keygen made no SSH key in {}. {}",
                self.dir.display(),
                said(&made)
            ));
        }
        Ok(())
    }

    /// The directory, which is the account's alone.
    fn make_dir(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))
    }

    /// Put the pair in the home, unless that's what is there, with the modes that `ssh`
    /// wants.
    fn write(&self, keys: &Keys) -> io::Result<()> {
        self.make_dir()?;
        put(&self.private, &keys.private, 0o600)?;
        put(&self.public, &format!("{}\n", keys.public), 0o644)
    }

    /// Why m8r can't read or write the key. The reason is the system's, and has no key in
    /// it.
    fn cant(&self, what: &str, err: &io::Error) -> String {
        format!(
            "m8r can't {what} its SSH key in {}: {err}.",
            self.dir.display()
        )
    }
}

/// Put `text` in the file at `path`, unless that's what it holds, and give the file `mode`.
fn put(path: &Path, text: &str, mode: u32) -> io::Result<()> {
    if fs::read_to_string(path).ok().as_deref() != Some(text) {
        // A new file, which has its mode before it has the text.
        match fs::remove_file(path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(path)?;
        file.write_all(text.as_bytes())?;
    }
    // Whatever the file had, and whatever the umask made of it.
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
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
    /// The record. The migration that made the table put the row there.
    ///
    /// # Errors
    /// When the query fails, or the row is gone.
    pub async fn get(db: &impl ConnectionTrait) -> ModelResult<Self> {
        Entity::find_by_id(ID)
            .one(db)
            .await?
            .ok_or_else(|| ModelError::EntityNotFound)
    }

    /// The record as a new database has it. For `db truncate`.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn reset(db: &DatabaseConnection) -> ModelResult<Self> {
        Entity::delete_many().exec(db).await?;
        let mut record = ActiveModel::new();
        record.id = Set(ID);
        Ok(record.insert(db).await?)
    }

    /// The directory of a repo's `path`. The path is from `repos_dir`, unless it says its
    /// whole place: one that starts with `/` or `~`.
    #[must_use]
    pub fn dir_of(&self, path: &str) -> PathBuf {
        dir_of(&self.repos_dir, path, &home())
    }

    /// Change the record: only what `changes` has. A change of `repos_dir` moves no clone,
    /// and it can't make two repos one clone.
    ///
    /// Where m8r manages its account (`managed`), a blank username is the name that the
    /// account has, another name must be free for the account to take, and the `username`
    /// file gets the name that's saved. The account gets it at the next start.
    ///
    /// # Errors
    /// When a query fails, `id` can't run, or the `username` file can't be written. The record
    /// and the file then say what they said.
    pub async fn change(
        db: &DatabaseConnection,
        managed: Option<&Managed>,
        changes: Changes,
    ) -> ModelResult<Checked<Self>> {
        let record = Self::get(db).await?;
        let mut changes = match changes.checked() {
            Ok(checked) => checked,
            Err(problem) => return Ok(Err(problem)),
        };
        if let (Some(managed), Some(username)) = (managed, changes.username.as_mut()) {
            if username.is_empty() {
                username.clone_from(&managed.username);
            }
            let taken = managed.is_taken(username).await;
            if taken.map_err(ModelError::Message)? {
                return Ok(Err(format!(
                    "This system already has an account \"{username}\", so m8r's account \
                     can't take that name."
                )));
            }
        }

        // Only what's there is written, so a change of one field keeps another request's
        // change of another. The record and the `username` file change together: the file
        // is written before the commit, which a file that can't be written stops.
        let (named, placed) = (changes.username.is_some(), changes.repos_dir.is_some());
        let mut changed = record.clone().into_active_model();
        for (column, value) in [
            (&mut changed.username, changes.username),
            (&mut changed.dotfiles_repo, changes.dotfiles_repo),
            (&mut changed.repos_dir, changes.repos_dir),
        ] {
            if let Some(value) = value {
                *column = Set(value);
            }
        }
        let txn = db.begin().await?;
        let saved = changed.update(&txn).await?;
        // A task starts a run in each of its repos at once, and a clone takes one. The look
        // is after the write: the database takes one writer at a time, so no save of a repo
        // comes between the two. It's for each repos dir that comes, and not only for a new
        // one: another request could have changed what this one read.
        if placed {
            if let Some((one, other)) = repos::Model::in_one_clone(&txn, &saved).await? {
                return Ok(Err(format!(
                    "With the repos dir {}, the repos {} and {} are one clone, and a clone is \
                     one repo. Change or remove one of them first.",
                    saved.repos_dir, one.path, other.path
                )));
            }
        }
        let Some(managed) = managed.filter(|_| named) else {
            txn.commit().await?;
            return Ok(Ok(saved));
        };
        managed
            .write_username(&saved.username)
            .map_err(ModelError::wrap)?;
        if let Err(err) = txn.commit().await {
            // The record keeps its name, so the file says that name again.
            let _ = managed.write_username(&record.username);
            return Err(err.into());
        }
        Ok(Ok(saved))
    }

    /// See to the account, where m8r manages it. The pages' process does this at its start.
    ///
    /// - A blank `username` takes the name that the account has, and so does one that
    ///   another account has, which the account can never take. Another name stays: it's
    ///   the one that the developer saved, and the account gets it at the next start.
    /// - The `username` file says the record's name, for the entrypoint to read.
    /// - A record with no key pair takes the one in the home, which the forges may know. A
    ///   home with none gets a new one.
    /// - The home gets the record's pair. The record is the identity that outlives a home.
    ///
    /// It gives back the record, or what m8r couldn't do: that's an error to show, and no
    /// reason for the pages to stay down.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn manage(db: &DatabaseConnection, managed: &Managed) -> ModelResult<Checked<Self>> {
        let mut record = Self::get(db).await?;
        let taken = match record.username.as_str() {
            "" => false,
            name => match managed.is_taken(name).await {
                Ok(taken) => taken,
                Err(problem) => return Ok(Err(problem)),
            },
        };
        if record.username.is_empty() || taken {
            let mut named = record.into_active_model();
            named.username = Set(managed.username.clone());
            record = named.update(db).await?;
        }
        if let Err(err) = managed.write_username(&record.username) {
            return Ok(Err(format!(
                "m8r can't write {}: {err}.",
                managed.username_file().display()
            )));
        }

        let files = KeyFiles::of(&managed.home);
        if record.ssh_private_key.is_empty() || record.ssh_public_key.is_empty() {
            let keys = match files.found_or_made(&managed.host).await {
                Ok(keys) => keys,
                Err(problem) => return Ok(Err(problem)),
            };
            let mut keyed = record.into_active_model();
            keyed.ssh_public_key = Set(keys.public);
            keyed.ssh_private_key = Set(keys.private);
            record = keyed.update(db).await?;
        }
        let keys = Keys {
            public: record.ssh_public_key.clone(),
            private: record.ssh_private_key.clone(),
        };
        if let Err(err) = files.write(&keys) {
            return Ok(Err(files.cant("write", &err)));
        }
        Ok(Ok(record))
    }
}

/// At the start of the pages' process: see to the account where m8r manages it. What it
/// couldn't do is an error until a start that goes well.
///
/// # Errors
/// When the `settings:` block is missing a key, or a query fails.
pub async fn start(ctx: &AppContext) -> Result<()> {
    let settings = Settings::from_context(ctx)?;
    let problem = if settings.managed {
        match Managed::account(&settings).await {
            Ok(managed) => Model::manage(&ctx.db, &managed).await?.err(),
            Err(problem) => Some(problem),
        }
    } else {
        None
    };
    if let Some(problem) = &problem {
        tracing::error!(problem, "m8r couldn't see to its account");
    }
    Ok(errors::Model::set(&ctx.db, errors::ACCOUNT, problem.as_deref()).await?)
}
