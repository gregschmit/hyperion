//! The settings record: one row that says who m8r is on its host. It has the name of the
//! account that m8r runs as, the developer's dotfiles repo, the directory that a repo's path
//! is from, the account's SSH key pair, the name that people reach m8r at, a limit on m8r's
//! memory, and when the tools were last updated.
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
use serde::{Deserialize, Deserializer};
use tokio::process::Command;

use super::{errors, repos, tools, Checked};
use crate::{dotfiles, settings::Settings};

/// The id of the one row. The table's check takes no other.
const ID: i64 = 1;

/// How long `id` or `ssh-keygen` gets to answer.
const TOOL_LIMIT: Duration = Duration::from_secs(15);

/// The longest name that Linux gives an account.
const USERNAME_LENGTH: usize = 32;

/// The longest host name, and the longest of its parts.
const FQDN_LENGTH: usize = 253;
const LABEL_LENGTH: usize = 63;

/// The highest memory limit: five digits, which is all that the host reads of its file.
const MEMORY_LIMIT_GB: i64 = 99_999;

/// Where a container reads the most memory that it gets: the limit of its own cgroup.
const MEMORY_MAX: &str = "/sys/fs/cgroup/memory.max";

/// One save of the record at a time, in the pages' process. A save writes files too, and
/// puts them back when it fails. The database's one writer at a time doesn't cover that: a
/// rollback lets the next writer in before the files are back.
static SAVING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What changes on the record: only what's there. Nobody sets the key pair. m8r refuses a
/// field that it doesn't know: a misspelled `repos_dir` would else change nothing.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Changes {
    pub username: Option<String>,
    pub dotfiles_repo: Option<String>,
    pub repos_dir: Option<String>,
    pub fqdn: Option<String>,
    /// With no field, the limit stays. `null` takes it away, and so does the blank text
    /// that the page sends.
    #[serde(default, deserialize_with = "given")]
    pub memory_limit_gb: Option<Option<Limit>>,
}

/// A field that's there, whatever it holds: `null` is something to save, and no field isn't.
fn given<'de, D: Deserializer<'de>>(field: D) -> Result<Option<Option<Limit>>, D::Error> {
    Option::deserialize(field).map(Some)
}

/// A memory limit as it comes: the API's number, or the text of the page's field. A number
/// that isn't whole comes too, so that it gets the answer of the check.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Limit {
    Number(i64),
    Fraction(f64),
    Text(String),
}

impl Limit {
    /// What the page's field shows for it.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Number(gb) => gb.to_string(),
            Self::Fraction(gb) => gb.to_string(),
            Self::Text(text) => text.clone(),
        }
    }

    /// The limit in GB, none for blank text, or why this isn't a limit.
    fn checked(&self) -> Checked<Option<i64>> {
        let gb = match self {
            Self::Number(gb) => Some(*gb),
            Self::Fraction(_) => None,
            Self::Text(text) => match text.trim() {
                "" => return Ok(None),
                // Digits and nothing else: no sign, and no fraction.
                digits if digits.bytes().all(|digit| digit.is_ascii_digit()) => digits.parse().ok(),
                _ => None,
            },
        };
        match gb {
            Some(gb) if (1..=MEMORY_LIMIT_GB).contains(&gb) => Ok(Some(gb)),
            _ => Err(format!(
                "A memory limit GB is a whole number of GB, from 1 to {MEMORY_LIMIT_GB}. With no \
                 value, the limit is 62.5% of the system's memory."
            )),
        }
    }
}

/// Changes that passed their checks: each field as it's kept.
struct Kept {
    username: Option<String>,
    dotfiles_repo: Option<String>,
    repos_dir: Option<String>,
    fqdn: Option<String>,
    memory_limit_gb: Option<Option<i64>>,
}

impl Changes {
    /// These changes with each field as it's kept, or why one of them can't be saved: the
    /// first that's wrong, in the order of the page's fields.
    fn checked(&self) -> Checked<Kept> {
        let username = match self.username.as_deref().map(str::trim) {
            // Blank: m8r was told no name.
            Some("") => Some(String::new()),
            Some(name) => Some(account_name(name)?),
            None => None,
        };
        let dotfiles_repo = self.dotfiles_repo.as_deref().map(clone_source);
        let dotfiles_repo = dotfiles_repo.transpose()?;
        let repos_dir = self.repos_dir.as_deref().map(whole_place).transpose()?;
        let fqdn = self.fqdn.as_deref().map(host_name).transpose()?;
        let memory_limit_gb = match &self.memory_limit_gb {
            Some(Some(limit)) => Some(limit.checked()?),
            Some(None) => Some(None),
            None => None,
        };
        Ok(Kept {
            username,
            dotfiles_repo,
            repos_dir,
            fqdn,
            memory_limit_gb,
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
pub(crate) fn whole_place(text: &str) -> Checked<String> {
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

/// A host name as m8r keeps it, which is lowercase, or why `text` isn't one. Blank: there's
/// none.
fn host_name(text: &str) -> Checked<String> {
    let name = text.trim().to_ascii_lowercase();
    if name.is_empty() {
        return Ok(name);
    }
    let is_label = |label: &str| {
        let letters = label
            .bytes()
            .all(|letter| letter.is_ascii_lowercase() || letter.is_ascii_digit() || letter == b'-');
        let whole = !label.is_empty() && !label.starts_with('-') && !label.ends_with('-');
        letters && whole && label.len() <= LABEL_LENGTH
    };
    let dotted = name.contains('.') && name.split('.').all(is_label);
    // An address is no name, and a browser reads more as an address than numbers with dots:
    // `127.0.0.0x1` is 127.0.0.1 there. So the name is one that a URL has as it's written.
    let named = dotted
        && url::Url::parse(&format!("https://{name}"))
            .is_ok_and(|url| matches!(url.host(), Some(url::Host::Domain(host)) if host == name));
    if !named || name.len() > FQDN_LENGTH {
        return Err(format!(
            "An FQDN is a host name and nothing more, such as m8r.example.com: parts of \
             letters, digits and hyphens with dots between them, and {FQDN_LENGTH} characters \
             at most. It has no scheme, no port and no path, and it's no address."
        ));
    }
    Ok(name)
}

/// The limit that a cgroup's `memory.max` says, in bytes. None with no such file, and when
/// the file says `max`: that cgroup has no limit of its own.
#[must_use]
pub fn memory_max(file: &Path) -> Option<u64> {
    fs::read_to_string(file).ok()?.trim().parse().ok()
}

/// Whether a limit in force is a set one, and not the automatic one. The host gives a
/// `memory_limit_gb` as whole GB of 1024³. Its automatic limit is 62.5% of the memory that
/// the kernel counts, which is less than the installed memory and so no whole number of GB.
#[must_use]
pub fn memory_is_set(bytes: u64) -> bool {
    bytes.is_multiple_of(1024 * 1024 * 1024)
}

/// A save of the record.
#[derive(Clone)]
pub struct Saved {
    /// The record as it is now.
    pub record: Model,
    /// Whether the save changed `username`, `fqdn` or `memory_limit_gb`. A start of m8r
    /// applies those, so where m8r manages its account, the change needs a restart.
    pub needs_restart: bool,
    /// The names of the columns that the save changed, for the log: it gets no value.
    pub changed: Vec<&'static str>,
}

/// The record has the private key, so this prints none of it.
impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Saved")
            .field("needs_restart", &self.needs_restart)
            .finish_non_exhaustive()
    }
}

/// The home of the account that m8r runs as.
pub(crate) fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// A place that's written whole: `~` and what follows `~/` are in `home`, and a full path
/// stays. A `~` that isn't the home's stays a name.
pub(crate) fn place(written: &str, home: &Path) -> PathBuf {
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

/// A file of the data directory, and what it says: its name, and its one line. With no
/// value, there's no file.
type File = (&'static str, String);

/// What m8r needs to see to its account. It does that only where the config says `managed`,
/// which is in the container: there the account is m8r's own. Anywhere else the home is the
/// developer's, and m8r reads and writes nothing in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Managed {
    /// The name that the account has now.
    pub username: String,
    /// The account's home, where `.ssh` is.
    pub home: PathBuf,
    /// The account's login shell, which starts what m8r runs as the account.
    pub shell: String,
    /// m8r's data directory, where the files for what starts m8r are.
    pub data: PathBuf,
    /// `settings.url`: where people reach m8r now.
    pub url: String,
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
        Ok(Self {
            username,
            home,
            shell: settings.shell.clone(),
            data: settings.data.clone(),
            url: settings.url.clone(),
        })
    }

    /// The host of `settings.url`, which the comment of a new key names.
    fn host(&self) -> String {
        let url = url::Url::parse(&self.url).ok();
        let host = url.as_ref().and_then(url::Url::host_str);
        host.unwrap_or_default().to_string()
    }

    /// The name that people reach m8r at now, if `settings.url` is `https://` and a host
    /// name, and nothing more. A record with no `fqdn` takes it. An address with a port, a
    /// path or a user stays in the environment: `https://<fqdn>` would be another address.
    fn fqdn(&self) -> Option<String> {
        let url = url::Url::parse(self.url.trim()).ok()?;
        let Some(url::Host::Domain(host)) = url.host() else {
            return None;
        };
        // `port` is none for the port that `https` has anyway.
        let only_a_name = url.scheme() == "https"
            && url.port().is_none()
            && url.path() == "/"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none();
        let name = host_name(host).ok().filter(|name| !name.is_empty());
        name.filter(|_| only_a_name)
    }

    /// The memory limit in force, in bytes, if the container's cgroup says one.
    #[must_use]
    pub fn memory_max(&self) -> Option<u64> {
        memory_max(Path::new(MEMORY_MAX))
    }

    /// The file that says which name the account must have. The container's entrypoint
    /// reads it at its start, renames the account and moves its home.
    #[must_use]
    pub fn username_file(&self) -> PathBuf {
        self.data.join("username")
    }

    /// Make `files` of the data directory say their values (see `Model::files`). It tries
    /// each of them, and gives the name of the first that it couldn't write, with why.
    fn write_files(&self, files: &[File]) -> std::result::Result<(), (&'static str, io::Error)> {
        let mut failed = None;
        for (name, value) in files {
            if let Err(err) = self.put_file(name, value) {
                failed.get_or_insert((*name, err));
            }
        }
        failed.map_or(Ok(()), Err)
    }

    /// Make the file `name` of the data directory say `value`: one line. With no value, the
    /// file goes.
    fn put_file(&self, name: &str, value: &str) -> io::Result<()> {
        let file = self.data.join(name);
        if value.is_empty() {
            return gone(&file);
        }
        let line = format!("{value}\n");
        // What reads the file takes no link, so a link that leads to this line isn't it.
        let is_file = fs::symlink_metadata(&file).is_ok_and(|about| about.is_file());
        if is_file && fs::read_to_string(&file).is_ok_and(|held| held == line) {
            return Ok(());
        }
        fs::create_dir_all(&self.data)?;
        // A whole file takes the place of the one that's there: nothing ever reads half a
        // line. It's a new file each time: one that was left there could be a link, which
        // would take the line elsewhere and then be the file.
        let new = self.data.join(format!("{name}.new"));
        gone(&new)?;
        let mut whole = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&new)?;
        whole.write_all(line.as_bytes())?;
        fs::rename(new, file)
    }

    /// Why m8r can't write the file `name` of the data directory.
    fn cant_write(&self, name: &str, err: &io::Error) -> String {
        format!("m8r can't write {}: {err}.", self.data.join(name).display())
    }

    /// Whether the system has an account called `name`, or why `id` can't say.
    async fn has_account(name: &str) -> Checked<bool> {
        Ok(system("id", ["-u", name]).await?.status.success())
    }

    /// Whether the account can't take `name`, because another account has it. The entrypoint
    /// gives the account no such name: the account then keeps the name that it has.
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

/// Remove the file at `path`. One that isn't there is gone already.
fn gone(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// Put `text` in the file at `path`, unless that's what it holds, and give the file `mode`.
fn put(path: &Path, text: &str, mode: u32) -> io::Result<()> {
    if fs::read_to_string(path).ok().as_deref() != Some(text) {
        // A new file, which has its mode before it has the text.
        gone(path)?;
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

    /// What a start of m8r applies of the record: the account's name, the name that people
    /// reach m8r at, and the memory limit. What starts m8r reads them from `files`.
    fn applied(&self) -> (&str, &str, Option<i64>) {
        (&self.username, &self.fqdn, self.memory_limit_gb)
    }

    /// The files that say the record to what starts m8r: `username` and `fqdn` for the
    /// container's entrypoint, and `memory_limit_gb` for the host. Each has the name of its
    /// column.
    fn files(&self) -> [File; 3] {
        let limit = self.memory_limit_gb.map(|gb| gb.to_string());
        [
            ("username", self.username.clone()),
            ("fqdn", self.fqdn.clone()),
            ("memory_limit_gb", limit.unwrap_or_default()),
        ]
    }

    /// Change the record: only what `changes` has. A change of `repos_dir` moves no clone,
    /// and it can't make two repos one clone.
    ///
    /// Where m8r manages its account, the `m8r.toml` of the dotfiles repo can say where the
    /// repos are. While it does, `repos_dir` takes no other value (see `dotfiles`).
    ///
    /// Where m8r manages its account (`managed`), a blank username is the name that the
    /// account has, another name must be free for the account to take, and the files of the
    /// data directory get what's saved of `username`, `fqdn` and `memory_limit_gb`. The next
    /// start applies it.
    ///
    /// # Errors
    /// When a query fails, `id` can't run, or one of those files can't be written. The record
    /// and the files then say what they said. If a file can't be put back, the error says
    /// which one.
    pub async fn change(
        db: &DatabaseConnection,
        managed: Option<&Managed>,
        changes: Changes,
    ) -> ModelResult<Checked<Saved>> {
        let _one = SAVING.lock().await;
        let before = Self::get(db).await?;
        let mut changes = match changes.checked() {
            Ok(checked) => checked,
            Err(problem) => return Ok(Err(problem)),
        };
        // The file of the dotfiles repo wins over the record, where m8r applies it.
        let from_file = match (managed, &changes.repos_dir) {
            (Some(managed), Some(_)) => {
                dotfiles::repos_dir(&before, &managed.shell, &managed.home).await
            }
            _ => None,
        };
        if let (Some(from_file), Some(repos_dir)) = (from_file, &changes.repos_dir) {
            if from_file != *repos_dir {
                return Ok(Err(format!(
                    "The dotfiles repo's {} says that the repos are in {from_file}, and the \
                     file wins. Change the repos dir there.",
                    dotfiles::FILE
                )));
            }
        }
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

        // Only what's there is written, so a change of one field keeps what the record has
        // in another. That's so for the files too: each has the name of its field.
        let placed = changes.repos_dir.is_some();
        let has_file: Vec<&str> = [
            ("username", changes.username.is_some()),
            ("fqdn", changes.fqdn.is_some()),
            ("memory_limit_gb", changes.memory_limit_gb.is_some()),
        ]
        .into_iter()
        .filter_map(|(name, has)| has.then_some(name))
        .collect();
        let files = |record: &Self, but: Option<&str>| -> Vec<File> {
            let files = record.files().into_iter();
            files
                .filter(|(name, _)| has_file.contains(name) && Some(*name) != but)
                .collect()
        };
        let mut changed = before.clone().into_active_model();
        // The time of the last update of the tools is of one dotfiles repo. Another repo has
        // had no update, and its first one is due.
        let another = |repo: &String| *repo != before.dotfiles_repo;
        if changes.dotfiles_repo.as_ref().is_some_and(another) {
            changed.tools_updated_at = Set(None);
        }
        for (column, value) in [
            (&mut changed.username, changes.username),
            (&mut changed.dotfiles_repo, changes.dotfiles_repo),
            (&mut changed.repos_dir, changes.repos_dir),
            (&mut changed.fqdn, changes.fqdn),
        ] {
            if let Some(value) = value {
                *column = Set(value);
            }
        }
        if let Some(limit) = changes.memory_limit_gb {
            changed.memory_limit_gb = Set(limit);
        }
        let txn = db.begin().await?;
        let record = changed.update(&txn).await?;
        // What an update or a look said of one dotfiles repo says nothing of another: its
        // errors end with the save, and a look raises again what's true of the new one.
        // Each tool keeps what m8r asked it, and its error says that much.
        if record.dotfiles_repo != before.dotfiles_repo {
            for subject in [errors::DOTFILES, errors::FILE, errors::INSTALL] {
                errors::Model::clear(&txn, subject).await?;
            }
            for tool in tools::Model::forget_errors(&txn).await? {
                let problem = tool.problem();
                errors::Model::set(&txn, &errors::tool(&tool.name), problem.as_deref()).await?;
            }
        }
        // A task starts a run in each of its repos at once, and a clone takes one. The look
        // is after the write: the database takes one writer at a time, so no save of a repo
        // comes between the two. It's for each repos dir that comes, and not only for a new
        // one: another request could have changed what this one read.
        if placed {
            if let Some((one, other)) = repos::Model::in_one_clone(&txn, &record).await? {
                return Ok(Err(format!(
                    "With the repos dir {}, the repos {} and {} are one clone, and a clone is \
                     one repo. Change or remove one of them first.",
                    record.repos_dir, one.path, other.path
                )));
            }
        }
        // The checkout of the dotfiles repo is m8r's to keep, and no repo's clone. This
        // looks only when the save puts the checkout at another place: a repo that the
        // data has at the place where the checkout is has an error of its own (see
        // `repos::Model::check`), and must not stop every other save.
        let checkout = |record: &Self| {
            let checkout = dotfiles::Checkout::of(record, &home()).and_then(Result::ok);
            checkout.map(|checkout| checkout.dir)
        };
        if let Some(dir) = checkout(&record).filter(|dir| Some(dir) != checkout(&before).as_ref()) {
            if let Some(repo) = repos::Model::at_dotfiles(&txn, &record).await? {
                return Ok(Err(format!(
                    "With these settings, the checkout of the dotfiles repo is {}, and that's \
                     the clone of the repo {}. m8r keeps the checkout itself, so remove that \
                     repo or change its path first.",
                    dir.display(),
                    repo.path
                )));
            }
        }
        let needs_restart = record.applied() != before.applied();
        let changed: Vec<&str> = [
            ("username", record.username != before.username),
            (
                "dotfiles_repo",
                record.dotfiles_repo != before.dotfiles_repo,
            ),
            ("repos_dir", record.repos_dir != before.repos_dir),
            ("fqdn", record.fqdn != before.fqdn),
            (
                "memory_limit_gb",
                record.memory_limit_gb != before.memory_limit_gb,
            ),
            (
                "tools_updated_at",
                record.tools_updated_at != before.tools_updated_at,
            ),
        ]
        .into_iter()
        .filter_map(|(name, changed)| changed.then_some(name))
        .collect();
        let Some(managed) = managed else {
            txn.commit().await?;
            return Ok(Ok(Saved {
                record,
                needs_restart,
                changed,
            }));
        };
        // The record and the files change together: the files are written before the
        // commit, which a file that can't be written stops.
        let ended = match managed.write_files(&files(&record, None)) {
            Ok(()) => txn.commit().await.map_err(|err| (None, err.into())),
            Err((name, err)) => {
                // A transaction that goes away is rolled back, whatever this answers.
                let _ = txn.rollback().await;
                let problem = managed.cant_write(name, &err);
                Err((Some(name), ModelError::Message(problem)))
            }
        };
        let Err((unwritten, err)) = ended else {
            return Ok(Ok(Saved {
                record,
                needs_restart,
                changed,
            }));
        };
        // The record keeps what it had, so the files say that again. The file that couldn't
        // be written says it still.
        Err(match managed.write_files(&files(&before, unwritten)) {
            Ok(()) => err,
            Err((name, again)) => ModelError::Message(format!(
                "{err} The file didn't get back what it said, and what starts m8r reads it: \
                 {}",
                managed.cant_write(name, &again)
            )),
        })
    }

    /// See to the account, where m8r manages it. The pages' process does this at its start.
    ///
    /// - A blank `username` takes the name that the account has, and so does one that
    ///   another account has, which the account can never take. Another name stays: it's
    ///   the one that the developer saved, and the account gets it at the next start.
    /// - A blank `fqdn` takes the name that people reach m8r at, if `settings.url` has one.
    ///   So the name that was only in the environment is in the record from then on.
    /// - The files of the data directory say what the record says, for what starts m8r.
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
        let username = (record.username.is_empty() || taken).then(|| managed.username.clone());
        let fqdn = managed.fqdn().filter(|_| record.fqdn.is_empty());
        if username.is_some() || fqdn.is_some() {
            let mut taken = record.into_active_model();
            if let Some(username) = username {
                taken.username = Set(username);
            }
            if let Some(fqdn) = fqdn {
                taken.fqdn = Set(fqdn);
            }
            record = taken.update(db).await?;
        }
        if let Err((name, err)) = managed.write_files(&record.files()) {
            return Ok(Err(managed.cant_write(name, &err)));
        }

        let files = KeyFiles::of(&managed.home);
        if record.ssh_private_key.is_empty() || record.ssh_public_key.is_empty() {
            let keys = match files.found_or_made(&managed.host()).await {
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
