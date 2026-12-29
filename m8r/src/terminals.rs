//! Terminals: a shell in a page, as the account that m8r runs as.
//!
//! A terminal is a pseudo-terminal with a process under it: the account's login shell in its
//! home, or one command that the login shell runs, as it runs a run's command (see `tools`).
//! The pages' process keeps the terminals (see `Terminals`). So they end with it, and no
//! table holds them.
//!
//! A terminal keeps the last of what it printed (see `SCROLLBACK`). A page that attaches
//! gets that first and then what comes, so a page that comes back sees what it missed. What
//! a terminal prints goes to the pages that are attached, and nowhere else: never to the
//! log. So nothing here that holds it is `Debug`.
//!
//! Several pages can show one terminal, and each can type. A program that asks its terminal
//! something still gets one answer (see `Terminal::answer`).
//!
//! A terminal can do all that the account can. So no scope names the terminals (see
//! `tokens::covers`): only a session covers them, or a token that covers everything.
//!
//! A terminal ends when its process does. It then stays, with what it printed, until someone
//! closes it or a new terminal needs its place.

use std::{
    collections::VecDeque,
    fmt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    time::Duration,
};

use chrono::Local;
use loco_rs::{hash, prelude::*};
use serde::Deserialize;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Child,
    sync::{mpsc, watch},
    time::Instant,
};

use crate::{models::Checked, settings::Settings, tools};

/// What a caller must cover to have a terminal (see `tokens::covers`). No scope names it.
pub const RESOURCE: &str = "terminals";

/// How many terminals m8r keeps.
pub const MAX: usize = 8;

/// How much of what a terminal printed m8r keeps, in bytes.
pub const SCROLLBACK: usize = 1024 * 1024;

/// The most that an attachment gives at a time, in bytes, so that no message to a page is
/// big.
pub const CHUNK: usize = 64 * 1024;

/// How many characters a terminal's ID has: enough that no two terminals get the same one,
/// however often m8r starts.
const ID: usize = 8;

/// What the page's xterm.js is, for the programs that ask: an xterm with 256 colors, and
/// with all of them.
const TERM: &str = "xterm-256color";
const COLORTERM: &str = "truecolor";

/// How much the pump reads of what a terminal prints at a time, in bytes.
const READ: usize = 8 * 1024;

/// How many messages of what someone typed wait for a terminal that doesn't read them.
/// After that, whoever types waits too.
const TYPED: usize = 16;

/// How long a terminal that someone closed gets to end by itself, before m8r kills it.
const CLOSE_GRACE: Duration = Duration::from_secs(1);

/// How often m8r looks whether a closed terminal's group is gone, once its shell is.
const GROUP_CHECK: Duration = Duration::from_millis(20);

/// How long m8r waits for more of what a terminal printed, once its process has ended, and
/// how long that reading takes at most.
const LAST_WORDS: Duration = Duration::from_millis(50);
const LAST_WORDS_LIMIT: Duration = Duration::from_secs(1);

/// Open a terminal for `command`, a line that the login shell runs as it runs a run's
/// command, and call it `name` on the pages. A blank command opens the login shell itself.
/// This gives the terminal, or why there's none: m8r keeps `MAX` of them, and the shell
/// must start.
///
/// Call it where the pages run: their process keeps the terminal.
///
/// # Errors
/// When m8r's settings are missing.
pub fn open(ctx: &AppContext, name: &str, command: &str) -> Result<Checked<Arc<Terminal>>> {
    let shell = Settings::from_context(ctx)?.shell;
    Ok(Terminals::of(ctx)?.open(&shell, name, command))
}

/// Open a terminal for m8r's own program with `args`, such as `task update`, and call it
/// `name` on the pages. The program starts as the pages' process did: in its directory and
/// with its environment, so it finds the same database. No login shell is between them, and
/// what the program starts gets its login shell from the program (see `tools`).
///
/// # Errors
/// When m8r's settings are missing.
pub fn open_own(ctx: &AppContext, name: &str, args: &[&str]) -> Result<Checked<Arc<Terminal>>> {
    let terminals = Terminals::of(ctx)?;
    let program = terminals.program();
    let said = std::iter::once("m8r").chain(args.iter().copied());
    let command = said.collect::<Vec<_>>().join(" ");
    let start = || start_own(&program, args);
    Ok(terminals.open_with(name, &command, &program.to_string_lossy(), start))
}

/// A terminal's size, in characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Size {
    pub rows: u16,
    pub cols: u16,
}

impl Size {
    /// What a terminal starts with, until a page says how big it shows it.
    pub const START: Self = Self { rows: 24, cols: 80 };

    /// The least that a terminal takes. A page is smaller than this only for a moment, as
    /// while a browser lays it out, and a program that draws for such a size erases its
    /// lines on every page.
    pub const LEAST: Self = Self { rows: 2, cols: 10 };

    /// The most that a side has. No page shows more.
    const SIDE: u16 = 1000;

    /// The size as a pseudo-terminal takes it.
    fn bounded(self) -> pty_process::Size {
        let side = |side: u16| side.min(Self::SIDE);
        pty_process::Size::new(side(self.rows), side(self.cols))
    }
}

/// What a terminal printed, and how it ended.
#[derive(Default)]
struct Printed {
    /// The last of it: `SCROLLBACK` bytes at most.
    scrollback: VecDeque<u8>,
    /// How many bytes it printed in all. The scrollback ends there.
    total: u64,
    /// Once its process has ended, the exit status: none if a signal killed it.
    ended: Option<Option<i32>>,
}

impl Printed {
    /// Where the scrollback starts, counted as `total` is.
    fn start(&self) -> u64 {
        self.total - self.scrollback.len() as u64
    }

    fn add(&mut self, bytes: &[u8]) {
        self.scrollback.extend(bytes);
        self.total += bytes.len() as u64;
        let excess = self.scrollback.len().saturating_sub(SCROLLBACK);
        if excess == 0 {
            return;
        }
        // Up to the end of a line, if one ends soon: a page that starts there starts
        // outside a character and, as a rule, outside an escape sequence.
        let line = self
            .scrollback
            .range(excess - 1..)
            .take(READ)
            .position(|byte| *byte == b'\n')
            .unwrap_or_default();
        self.scrollback.drain(..excess + line);
    }
}

/// What the pages ask of a terminal. Its pump does it.
#[derive(Clone, Copy)]
struct Asked {
    size: Size,
    closed: bool,
}

/// A pseudo-terminal with a process under it.
pub struct Terminal {
    /// Its own among all the terminals that m8r ever had. So a page from before m8r started
    /// again finds no terminal, and never another one.
    pub id: String,
    /// What the pages call it.
    pub name: String,
    /// The line that the login shell runs. Blank: the terminal is the login shell itself.
    /// For m8r's own program, what a person would type to start it (see `open_own`).
    pub command: String,
    pub created_at: DateTimeWithTimeZone,
    printed: watch::Sender<Printed>,
    asked: watch::Sender<Asked>,
    /// What someone typed, for the pump to give to the process.
    typed: mpsc::Sender<Vec<u8>>,
    /// How many pages have attached. Each has its number.
    pages: AtomicU64,
    /// The last answer that the terminal took to a question of its program: the question's
    /// place and the page's number (see `Terminal::answer`).
    answered: Mutex<Option<(u64, u64)>>,
}

// Never what it printed: a log is no place for that.
impl fmt::Debug for Terminal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Terminal")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Terminal {
    /// Where its page is.
    #[must_use]
    pub fn path(&self) -> String {
        format!("/terminals/{}", self.id)
    }

    /// Whether its process has ended, and then with which exit status: none if a signal
    /// killed it, as a close does.
    #[must_use]
    pub fn ended(&self) -> Option<Option<i32>> {
        self.printed.borrow().ended
    }

    /// Wait until the terminal's process has ended, and give its exit status: none if a
    /// signal killed it, as a close does.
    pub async fn exit_status(&self) -> Option<i32> {
        let mut printed = self.printed.subscribe();
        let ended = printed.wait_for(|printed| printed.ended.is_some()).await;
        ended.ok().and_then(|printed| printed.ended.flatten())
    }

    /// Read the terminal: what it printed, from the start of the scrollback, and then what
    /// it prints.
    #[must_use]
    pub fn attach(&self) -> Attachment {
        Attachment {
            page: self.pages.fetch_add(1, Ordering::SeqCst) + 1,
            printed: self.printed.subscribe(),
            given: None,
            first: None,
            over: false,
            ready_at: Instant::now(),
        }
    }

    /// Give the terminal what a page's terminal answered. A program can ask its terminal
    /// something, such as where the cursor is, and a page's terminal answers as if someone
    /// typed the answer. Each page that shows the terminal gets the question, and a page
    /// that comes later gets it again. So a page says which question the answer is for:
    /// `at` is the question's place in all that the terminal printed (see
    /// `Output::Start`), the same for each page, and `page` is the page's number (see
    /// `Attachment::page`).
    ///
    /// The terminal takes the first answer to a question, and then more from that page for
    /// that question. It takes none to a question that came before one which has its
    /// answer: each page answers the questions in their order. So a question gets one
    /// answer at most, from the first page that gives one. False when the terminal takes
    /// none.
    pub async fn answer(&self, page: u64, at: u64, bytes: Vec<u8>) -> bool {
        // A place for the answer first, which can take time. So the terminal takes an
        // answer or leaves the question open: nothing can stop it between the two.
        let Ok(place) = self.typed.reserve().await else {
            return false;
        };
        let printed = self.printed.borrow().total;
        let answered = self.answered.lock();
        let mut answered = answered.unwrap_or_else(PoisonError::into_inner);
        let first = at < printed && answered.is_none_or(|(last, _)| last < at);
        if !first && *answered != Some((at, page)) {
            return false;
        }
        *answered = Some((at, page));
        place.send(bytes);
        true
    }

    /// Give the terminal what someone typed. This waits while the terminal's process leaves
    /// earlier input unread. False when the terminal has ended.
    pub async fn write(&self, bytes: Vec<u8>) -> bool {
        self.typed.send(bytes).await.is_ok()
    }

    /// Make the terminal as big as the page that shows it. With several pages, the last one
    /// to say so wins. The terminal stays as big as it is for a size under `Size::LEAST`.
    pub fn resize(&self, size: Size) {
        if size.rows < Size::LEAST.rows || size.cols < Size::LEAST.cols {
            return;
        }
        self.asked.send_modify(|asked| asked.size = size);
    }

    /// End the terminal, as a terminal window that closes does: its process group gets a
    /// hangup, and then, if it's still there, a kill. This waits until the process has ended.
    pub async fn close(&self) {
        self.ask_to_close();
        self.exit_status().await;
    }

    fn ask_to_close(&self) {
        self.asked.send_modify(|asked| asked.closed = true);
    }

    fn print(&self, bytes: &[u8]) {
        self.printed.send_modify(|printed| printed.add(bytes));
    }
}

/// What an attachment gives.
pub enum Output {
    /// What came before no longer holds: what follows starts anew, at the start of the
    /// scrollback. An attachment says this first, and again when its reader fell behind by
    /// more than the scrollback. The number is how many bytes the terminal had printed
    /// before that start. So a reader that counts on from it knows the place of each byte
    /// that it gets (see `Terminal::answer`).
    Start(u64),
    /// More of what the terminal printed: the next part.
    Printed(Vec<u8>),
    /// The terminal's process has ended, with this exit status: none if a signal killed it.
    /// An attachment says this last.
    Ended(Option<i32>),
}

/// One reader of a terminal: a page that shows it.
pub struct Attachment {
    /// Its number among the terminal's pages.
    page: u64,
    printed: watch::Receiver<Printed>,
    /// How many of the terminal's bytes it has given. None: it hasn't started.
    given: Option<u64>,
    /// The first part after a start, which it took with the start and gives next.
    first: Option<Vec<u8>>,
    over: bool,
    /// When it gives more.
    ready_at: Instant,
}

impl Attachment {
    /// The page's number, for `Terminal::answer`.
    #[must_use]
    pub fn page(&self) -> u64 {
        self.page
    }

    /// The next of what the terminal printed, when there is some. None after
    /// `Output::Ended`.
    pub async fn next(&mut self) -> Option<Output> {
        if self.over {
            return None;
        }
        tokio::time::sleep_until(self.ready_at).await;
        loop {
            if let Some(output) = self.take() {
                return Some(output);
            }
            self.printed.changed().await.ok()?;
        }
    }

    /// What there is to give now.
    fn take(&mut self) -> Option<Output> {
        if let Some(bytes) = self.first.take() {
            return Some(self.part(bytes));
        }
        let printed = self.printed.borrow_and_update();
        let start = printed.start();
        let part = |from: u64| -> Vec<u8> {
            let from = usize::try_from(from - start).unwrap_or_default();
            let part = printed.scrollback.range(from..).take(CHUNK);
            part.copied().collect()
        };
        // A reader that has nothing yet starts at the scrollback's start. So does one that
        // fell behind: the scrollback no longer has what comes next for it.
        let Some(given) = self.given.filter(|given| *given >= start) else {
            // The first part is taken now, with the start. A terminal that prints on moves
            // the scrollback's start all the time, and a reader that came back for that
            // part would get one start after another, and nothing to show.
            let first = part(start);
            self.given = Some(start + first.len() as u64);
            self.first = Some(first).filter(|first| !first.is_empty());
            return Some(Output::Start(start));
        };
        if given < printed.total {
            let bytes = part(given);
            self.given = Some(given + bytes.len() as u64);
            drop(printed);
            return Some(self.part(bytes));
        }
        let exit_status = printed.ended?;
        self.over = true;
        Some(Output::Ended(exit_status))
    }

    /// The next part to give, and when the one after it comes.
    fn part(&mut self, bytes: Vec<u8>) -> Output {
        // What goes out takes time to send and to show. So after a lot of it, the next
        // waits longer: a mebibyte in a second, at most. A reader that can't keep up
        // falls behind, and starts anew at what the scrollback has by then.
        self.ready_at = Instant::now() + Duration::from_millis(bytes.len() as u64 / 1024);
        Output::Printed(bytes)
    }
}

/// The terminals that the pages' process keeps: `MAX` at most. A clone has the same ones.
#[derive(Clone, Default)]
pub struct Terminals(Arc<Mutex<Kept>>);

#[derive(Default)]
struct Kept {
    /// The oldest first.
    terminals: Vec<Arc<Terminal>>,
    /// The pages stop: `close_all` closed the terminals, and none opens after it.
    stopped: bool,
    /// m8r's own program, where it isn't the one that this process runs (see
    /// `Terminals::with_program`).
    program: Option<PathBuf>,
}

impl Terminals {
    /// The ones of the process that `ctx` is of.
    ///
    /// # Errors
    /// When m8r started without them.
    pub fn of(ctx: &AppContext) -> Result<Self> {
        ctx.shared_store
            .get::<Self>()
            .ok_or_else(|| Error::string("m8r keeps no terminals in this process"))
    }

    fn kept(&self) -> MutexGuard<'_, Kept> {
        // The list is whole whatever stopped the last one to hold it.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The oldest first.
    #[must_use]
    pub fn list(&self) -> Vec<Arc<Terminal>> {
        self.kept().terminals.clone()
    }

    #[must_use]
    pub fn find(&self, id: &str) -> Option<Arc<Terminal>> {
        let kept = self.kept();
        kept.terminals.iter().find(|one| one.id == id).cloned()
    }

    /// Whether a new terminal has no place: `MAX` of them are kept, and none has ended.
    #[must_use]
    pub fn full(&self) -> bool {
        let kept = self.kept();
        kept.terminals.len() >= MAX && kept.terminals.iter().all(|one| one.ended().is_none())
    }

    /// These terminals, with `program` for m8r's own program. A test's process runs the
    /// test and not m8r, so it says which program stands in.
    #[must_use]
    pub fn with_program(self, program: PathBuf) -> Self {
        self.kept().program = Some(program);
        self
    }

    /// m8r's own program: the one that this process runs.
    fn program(&self) -> PathBuf {
        let said = self.kept().program.clone();
        said.or_else(|| std::env::current_exe().ok())
            .unwrap_or_default()
    }

    /// Open a terminal that `shell`, the login shell, starts (see `open`).
    ///
    /// # Panics
    /// Outside a Tokio runtime: the terminal's pump is a task of it.
    pub fn open(&self, shell: &str, name: &str, command: &str) -> Checked<Arc<Terminal>> {
        self.open_with(name, command, shell, || start(shell, command))
    }

    /// Open a terminal whose process `start` starts: the program `starter` with `command`.
    fn open_with(
        &self,
        name: &str,
        command: &str,
        starter: &str,
        start: impl FnOnce() -> pty_process::Result<(pty_process::Pty, Child)>,
    ) -> Checked<Arc<Terminal>> {
        // Under the lock until the terminal is in the list, so the bound holds.
        let mut kept = self.kept();
        if kept.stopped {
            return Err("m8r's pages stop now, so no terminal opens.".to_string());
        }
        // One that ended gives its place: the oldest.
        let ended = kept.terminals.iter().position(|one| one.ended().is_some());
        if kept.terminals.len() >= MAX && ended.is_none() {
            return Err(format!(
                "{MAX} terminals are open, and m8r keeps no more. Close one first."
            ));
        }
        let (pty, child) = start()
            .map_err(|error| format!("m8r couldn't start a terminal with {starter}: {error}"))?;
        // Only now: a shell that didn't start costs no terminal its place.
        if let Some(ended) = ended.filter(|_| kept.terminals.len() >= MAX) {
            kept.terminals.remove(ended);
        }
        let (typed, taken) = mpsc::channel(TYPED);
        // The pump gets all that the pages ask from here on, also what they ask before it
        // has started.
        let (asked, asks) = watch::channel(Asked {
            size: Size::START,
            closed: false,
        });
        let terminal = Arc::new(Terminal {
            id: hash::random_string(ID).to_lowercase(),
            name: name.to_string(),
            command: command.to_string(),
            created_at: Local::now().fixed_offset(),
            printed: watch::Sender::new(Printed::default()),
            asked,
            typed,
            pages: AtomicU64::default(),
            answered: Mutex::default(),
        });
        kept.terminals.push(terminal.clone());
        // A task of the pages' process, and no worker's job: the terminal is this process's
        // own, and ends with it.
        tokio::spawn(pump(terminal.clone(), pty, child, taken, asks));
        Ok(terminal)
    }

    /// Close a terminal and forget it (see `Terminal::close`). False when there's none.
    pub async fn close(&self, id: &str) -> bool {
        let Some(terminal) = self.find(id) else {
            return false;
        };
        terminal.close().await;
        // Only now: until its process has ended, it has its place, so the bound holds.
        self.forget(&[terminal]);
        true
    }

    /// Close every terminal and forget it, all at the same time. For when the pages stop: a
    /// terminal then ends as one that someone closed. None opens after this: a request that
    /// is still on its way would else leave a terminal that nothing closes.
    pub async fn close_all(&self) {
        let terminals = {
            let mut kept = self.kept();
            kept.stopped = true;
            kept.terminals.clone()
        };
        for terminal in &terminals {
            terminal.ask_to_close();
        }
        for terminal in &terminals {
            terminal.exit_status().await;
        }
        self.forget(&terminals);
    }

    fn forget(&self, terminals: &[Arc<Terminal>]) {
        let gone = |one: &Arc<Terminal>| terminals.iter().any(|gone| Arc::ptr_eq(one, gone));
        self.kept().terminals.retain(|one| !gone(one));
    }
}

/// Start a terminal's process on a new pseudo-terminal: the login shell in the account's
/// home, which runs `command`, or itself if that's blank.
fn start(shell: &str, command: &str) -> pty_process::Result<(pty_process::Pty, Child)> {
    let (pty, pts) = pty_process::open()?;
    pty.resize(Size::START.bounded())?;
    // What a run gets of m8r's environment, and what says which terminal this is. Never
    // m8r's secret or its database.
    let kept: Vec<_> = tools::kept().collect();
    let home = kept.iter().find(|(name, _)| name == "HOME");
    let home = home.map(|(_, home)| PathBuf::from(home));
    let mut process = pty_process::Command::new(shell)
        .env_clear()
        .envs(kept)
        .env("TERM", TERM)
        .env("COLORTERM", COLORTERM)
        .kill_on_drop(true);
    process = if command.is_empty() {
        process.arg("-l")
    } else {
        process.args(["-lc", command])
    };
    if let Some(home) = home {
        process = process.current_dir(home);
    }
    // The process leads a session and a process group of its own, with the pseudo-terminal
    // as its controlling terminal.
    let child = process.spawn(pts)?;
    Ok((pty, child))
}

/// Start m8r's own `program` with `args` on a new pseudo-terminal, as the pages' process
/// itself started: in its directory, with its environment.
fn start_own(program: &Path, args: &[&str]) -> pty_process::Result<(pty_process::Pty, Child)> {
    let (pty, pts) = pty_process::open()?;
    pty.resize(Size::START.bounded())?;
    let process = pty_process::Command::new(program)
        .args(args)
        .env("TERM", TERM)
        .env("COLORTERM", COLORTERM)
        .kill_on_drop(true);
    let child = process.spawn(pts)?;
    Ok((pty, child))
}

/// Keep a terminal going until its process ends: take what it prints, give it what someone
/// typed, and do what the pages ask.
async fn pump(
    terminal: Arc<Terminal>,
    mut pty: pty_process::Pty,
    mut child: Child,
    mut typed: mpsc::Receiver<Vec<u8>>,
    mut asked: watch::Receiver<Asked>,
) {
    let group = child.id();
    let mut size = Size::START;
    let (mut reader, mut writer) = pty.split();
    let mut buffer = vec![0; READ];
    // What someone typed that the process hasn't taken yet, and how much of it it has.
    let mut waiting: Vec<u8> = Vec::new();
    let mut taken = 0;
    // Whether the pseudo-terminal still has something to read.
    let mut open = true;
    let mut closing = false;
    // When to kill a terminal that someone closed.
    let mut kill_at: Option<Instant> = None;

    // Each of these goes on by itself. A process that reads nothing mustn't keep m8r from
    // reading what it prints, or from closing it.
    let status = loop {
        tokio::select! {
            status = child.wait() => break status,
            read = reader.read(&mut buffer), if open => match read {
                // No process has the pseudo-terminal open any more.
                Ok(0) | Err(_) => open = false,
                Ok(count) => terminal.print(&buffer[..count]),
            },
            written = writer.write(&waiting[taken..]), if taken < waiting.len() => {
                taken = written.map_or(waiting.len(), |count| taken + count);
            }
            Some(bytes) = typed.recv(), if taken >= waiting.len() => {
                waiting = bytes;
                taken = 0;
            }
            Ok(()) = asked.changed() => {
                let now = *asked.borrow_and_update();
                if now.size != size {
                    size = now.size;
                    let _ = writer.resize(size.bounded());
                }
                if now.closed && !closing {
                    closing = true;
                    // As a terminal window that closes: a shell passes the hangup on to
                    // its jobs, which have groups of their own.
                    if let Some(group) = group {
                        tools::signal_group(group, "-HUP").await;
                    }
                    kill_at = Some(Instant::now() + CLOSE_GRACE);
                }
            }
            () = tokio::time::sleep_until(kill_at.unwrap_or_else(Instant::now)), if kill_at.is_some() => {
                kill_at = None;
                if let Some(group) = group {
                    tools::signal_group(group, "-KILL").await;
                }
                // Without a `kill` command too.
                let _ = child.start_kill();
            }
        }
    };

    // Nothing that the terminal started in its group outlives it, as with a run. When
    // someone closed it, the rest of the group has until `kill_at` too: a shell ends at
    // the hangup, and what it started may still write down what it has.
    if let Some(group) = group {
        while kill_at.is_some_and(|at| Instant::now() < at) && tools::has_group(group).await {
            tokio::time::sleep(GROUP_CHECK).await;
        }
        tools::signal_group(group, "-KILL").await;
    }
    // The last of what it printed, which the pseudo-terminal still holds.
    let limit = Instant::now() + LAST_WORDS_LIMIT;
    while open && Instant::now() < limit {
        match tokio::time::timeout(LAST_WORDS, reader.read(&mut buffer)).await {
            Ok(Ok(count)) if count > 0 => terminal.print(&buffer[..count]),
            _ => open = false,
        }
    }
    let exit_status = status.ok().and_then(|status| status.code());
    // Nothing takes what someone types now, and whoever types learns it (see `write`).
    typed.close();
    terminal
        .printed
        .send_modify(|printed| printed.ended = Some(exit_status));
}
