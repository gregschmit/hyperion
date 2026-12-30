//! What m8r runs from its user's environment: the commands of the runs, which start the
//! agents, `gh` and `glab`, and the commands that the dotfiles repo declares (see
//! `dotfiles`). A terminal starts the same way (see `terminals`).
//!
//! Each one starts through the user's login shell, so it gets the `PATH` and the environment
//! that the developer set up there. Any of them can be missing. It gets nothing of m8r's own
//! environment (see `KEPT`).

use std::{ffi::OsString, fs::File, io, path::Path, process::Stdio, time::Duration};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    signal::unix::{signal, SignalKind},
    sync::watch,
};

/// How long `gh` or `glab` gets to answer.
pub const ANSWER_LIMIT: Duration = Duration::from_secs(15);

/// The most that m8r reads of what a line prints to answer something (see `ask`), from each
/// of its two streams. A version or a status is some lines.
pub const ANSWER_BYTES: u64 = 1024 * 1024;

/// How often m8r looks at how much a command has printed (see `Apart::most`).
const LOOK_EVERY: Duration = Duration::from_millis(20);

/// What the shell says when it finds no such command.
const NOT_FOUND: i32 = 127;

/// All that a tool gets of the environment that m8r itself runs in: who the user is, and what
/// a login starts from, as `su -l` gives it. The login shell adds the developer's own.
///
/// m8r's settings are in its environment too (`DATABASE_URL`, `LOCO_ENV`, its secret), and a
/// tool that knows one of those names takes m8r's value for its own. That's how an agent that
/// ran `rails db:drop` in a repo dropped m8r's database. So a tool gets these, and no others.
const KEPT: [&str; 9] = [
    "HOME", "USER", "LOGNAME", "SHELL", "PATH", "LANG", "LC_ALL", "TZ", "TERM",
];

/// `KEPT` of m8r's environment: all of it that a tool gets.
pub(crate) fn kept() -> impl Iterator<Item = (OsString, OsString)> {
    std::env::vars_os().filter(|(name, _)| KEPT.iter().any(|kept| name == kept))
}

/// The login shell, to start a tool with: with `KEPT` of m8r's environment, and no more.
fn login(shell: &str) -> Command {
    let mut command = Command::new(shell);
    command.env_clear().envs(kept());
    command
}

/// What a tool printed, and how it ended.
#[derive(Debug)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    #[must_use]
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }

    /// The tool isn't on the user's `PATH`.
    #[must_use]
    pub fn missing(&self) -> bool {
        self.code == Some(NOT_FOUND)
    }

    /// One line that says what went wrong: what the tool printed, on stderr if it used it.
    #[must_use]
    pub fn complaint(&self) -> String {
        let said = [&self.stderr, &self.stdout]
            .into_iter()
            .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
            .find(|text| !text.is_empty());
        match (said, self.code) {
            (Some(text), _) => text.chars().take(300).collect(),
            (None, Some(code)) => format!("exited with {code}"),
            (None, None) => "was killed".to_string(),
        }
    }
}

/// Run a tool with its arguments, and return what it printed. The shell only looks the tool
/// up: the arguments never pass through its parser.
///
/// # Errors
/// When the shell can't start, or the tool takes longer than `limit`.
pub async fn run(shell: &str, argv: &[String], limit: Duration) -> io::Result<Output> {
    let mut command = login(shell);
    command
        .args(["-lc", r#"exec "$@""#, "m8r"])
        .args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(limit, command.output())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "gave no answer in time"))??;
    Ok(Output {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// Ask something with `line`, a line for the shell, in `dir`, and return what it printed. It
/// gets no input. With a `stop`, it ends when m8r is told to stop, and it doesn't start
/// after that.
///
/// # Errors
/// When the shell can't start, the line takes longer than `limit`, it prints more than
/// `ANSWER_BYTES` to one of its streams, or m8r is told to stop.
pub async fn ask(
    shell: &str,
    line: &str,
    dir: &Path,
    limit: Duration,
    stop: Option<&mut Stop>,
) -> io::Result<Output> {
    let stopped = || io::Error::new(io::ErrorKind::Interrupted, "m8r stopped");
    if stop.as_ref().is_some_and(|stop| stop.came()) {
        return Err(stopped());
    }
    let mut child = login(shell)
        .args(["-lc", line])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // A group of its own, so that all that the line started ends with it.
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let group = child.id();
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let answer = tokio::time::timeout(limit, async {
        // Both at the same time: a line that fills one of them waits for its reader. The
        // first that has too much ends this, and the group with it.
        let (stdout, stderr) = tokio::try_join!(answer(stdout), answer(stderr))?;
        Ok::<_, io::Error>((child.wait().await?, stdout, stderr))
    });
    let output = match stop {
        Some(stop) => tokio::select! {
            output = answer => Some(output),
            () = stop.told() => None,
        },
        None => Some(answer.await),
    };
    if let Some(group) = group {
        signal_group(group, "-KILL").await;
    }
    let output = output.ok_or_else(stopped)?;
    let (status, stdout, stderr) =
        output.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "gave no answer in time"))??;
    Ok(Output {
        code: status.code(),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

/// Give `input` to `line`, a line for the shell, on its stdin, with `env` added to what a
/// tool gets, and return what it printed. That's how a tool gets a secret: on no command
/// line, and in no file.
///
/// # Errors
/// When the shell can't start, or the line takes longer than `limit`.
pub async fn give(
    shell: &str,
    line: &str,
    dir: &Path,
    env: &[(&str, &str)],
    input: &str,
    limit: Duration,
) -> io::Result<Output> {
    let mut child = login(shell)
        .args(["-lc", line])
        .envs(env.iter().copied())
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let group = child.id();
    let stdin = child.stdin.take();
    let given = tokio::time::timeout(limit, async {
        if let Some(mut stdin) = stdin {
            // A line that reads nothing closes its end, and that's no failure of this.
            let _ = stdin.write_all(input.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }
        child.wait_with_output().await
    })
    .await;
    if let Some(group) = group {
        signal_group(group, "-KILL").await;
    }
    let output =
        given.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "gave no answer in time"))??;
    Ok(Output {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// All that `pipe` gives of an answer.
///
/// # Errors
/// When it gives more than `ANSWER_BYTES`: m8r keeps none of an answer that it can't keep
/// whole.
async fn answer(pipe: Option<impl AsyncRead + Unpin>) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(pipe) = pipe {
        pipe.take(ANSWER_BYTES + 1).read_to_end(&mut bytes).await?;
    }
    if u64::try_from(bytes.len()).is_ok_and(|length| length <= ANSWER_BYTES) {
        return Ok(bytes);
    }
    let why = "printed more than m8r reads of an answer";
    Err(io::Error::new(io::ErrorKind::FileTooLarge, why))
}

/// A stop of m8r: SIGTERM or SIGINT, at any time after `listen`.
///
/// Tokio's listener takes the place of the signal's own action for the life of the process,
/// and a listener that starts later never hears of a signal that came before it. So what
/// runs several commands keeps one of these from its first command to its last: a stop
/// that comes between two of them isn't lost.
#[derive(Debug, Clone)]
pub struct Stop(watch::Receiver<bool>);

impl Stop {
    /// Listen from now on.
    ///
    /// # Errors
    /// When the system gives no listener for a signal.
    pub fn listen() -> io::Result<Self> {
        let mut terminate = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        let (tell, told) = watch::channel(false);
        tokio::spawn(async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
                // Nobody listens any more.
                () = tell.closed() => return,
            }
            let _ = tell.send(true);
        });
        Ok(Self(told))
    }

    /// Whether m8r was told to stop.
    #[must_use]
    pub fn came(&self) -> bool {
        *self.0.borrow()
    }

    /// Wait until m8r is told to stop. It ends at once if that came already.
    pub async fn told(&mut self) {
        if self.0.wait_for(|came| *came).await.is_err() {
            // The listener went away with its runtime, so nothing tells any more.
            std::future::pending::<()>().await;
        }
    }
}

/// A word as the shell reads it back: in single quotes, so that nothing in it is the
/// shell's to read.
#[must_use]
pub fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// What git gets in its environment where nobody is there to answer it: git asks for no
/// name and no password, and ssh asks nothing either. ssh takes the key of a host that it
/// sees for the first time, and refuses a host whose key changed.
#[must_use]
pub(crate) fn unattended_git() -> [(&'static str, String); 2] {
    let ssh = "ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new";
    [
        ("GIT_TERMINAL_PROMPT", "0".to_string()),
        ("GIT_SSH_COMMAND", ssh.to_string()),
    ]
}

/// How a run's command ended.
#[derive(Debug, PartialEq, Eq)]
pub enum End {
    /// It exited by itself, with this status (none if a signal killed it).
    Exited(Option<i32>),
    /// It passed the time limit, and m8r killed it.
    TimedOut,
    /// It printed more than it may (see `Apart::most`). m8r killed it, if it hadn't ended.
    PrintedTooMuch,
    /// m8r was told to stop, and took the command with it.
    Interrupted,
}

impl End {
    /// Why the run failed, or nothing if it didn't.
    #[must_use]
    pub fn problem(&self, limit: Duration) -> Option<String> {
        match self {
            Self::Exited(Some(0)) => None,
            Self::Exited(Some(NOT_FOUND)) => {
                Some("the command wasn't found (exit status 127)".to_string())
            }
            Self::Exited(Some(code)) => Some(format!("the command exited with status {code}")),
            Self::Exited(None) => Some("a signal killed the command".to_string()),
            Self::TimedOut => Some(format!(
                "the run passed the time limit of {} minutes",
                limit.as_secs() / 60
            )),
            Self::PrintedTooMuch => Some("the command printed more than m8r keeps".to_string()),
            Self::Interrupted => Some("m8r stopped while the run was in progress".to_string()),
        }
    }
}

/// Run a run's `command`, a line for the shell, in `dir`, with `input` on its stdin and `env`
/// in its environment, and wait for it to end. It runs `apart`: what it prints, stdout and
/// stderr together, goes to that file.
///
/// # Errors
/// When the shell can't start.
pub async fn run_command(
    shell: &str,
    command: &str,
    dir: &Path,
    input: &str,
    apart: Apart<'_>,
    env: &[(&str, String)],
) -> io::Result<End> {
    if apart.stop.came() {
        return Ok(End::Interrupted);
    }
    let until = apart.until()?;
    let child = login(shell)
        .args(["-lc", command])
        .current_dir(dir)
        .envs(env.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::from(apart.output.try_clone()?))
        .stderr(Stdio::from(apart.output.try_clone()?))
        // A group of its own, so that the command's whole tree of processes can be ended.
        .process_group(0)
        .spawn()?;
    supervise(child, input, apart, until).await
}

/// Where a command runs that has no terminal: what it prints goes to the file `output`,
/// from where that file is, it gets `limit` at most, and it ends at a `stop` of m8r.
#[derive(Debug)]
pub struct Apart<'a> {
    pub output: &'a File,
    pub limit: Duration,
    /// The most bytes that the command may print. Past them m8r ends it, the file keeps no
    /// more of what it printed, and that's how it ended. None: as much as it prints.
    pub most: Option<u64>,
    pub stop: &'a mut Stop,
}

impl Apart<'_> {
    /// How long the file may get: as long as it is now, and `most` more. None: as long as
    /// the command makes it.
    fn until(&self) -> io::Result<Option<u64>> {
        let Some(most) = self.most else {
            return Ok(None);
        };
        Ok(Some(self.output.metadata()?.len().saturating_add(most)))
    }
}

/// Wait until `file` is longer than `until`. For ever, with no `until`.
async fn longer(file: &File, until: Option<u64>) {
    let Some(until) = until else {
        return std::future::pending().await;
    };
    let mut look = tokio::time::interval(LOOK_EVERY);
    loop {
        look.tick().await;
        if file.metadata().is_ok_and(|file| file.len() > until) {
            return;
        }
    }
}

/// Run `line`, a line for the shell, in `dir`, with `env` in its environment, and wait for
/// it to end. An update of the tools runs its commands so (see `dotfiles`).
///
/// With `apart`, the line has no terminal and no input. With none, it has what m8r has:
/// its terminal, where a person reads and answers, and so no time limit.
///
/// # Errors
/// When the shell can't start.
pub async fn run_line(
    shell: &str,
    line: &str,
    dir: &Path,
    apart: Option<Apart<'_>>,
    env: &[(&str, String)],
) -> io::Result<End> {
    let mut command = login(shell);
    command
        .args(["-lc", line])
        .current_dir(dir)
        .envs(env.iter().map(|(name, value)| (name, value)));
    let Some(apart) = apart else {
        // In m8r's own process group: what the terminal sends to one, it sends to both.
        let status = command.status().await?;
        return Ok(End::Exited(status.code()));
    };
    if apart.stop.came() {
        return Ok(End::Interrupted);
    }
    let until = apart.until()?;
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::from(apart.output.try_clone()?))
        .stderr(Stdio::from(apart.output.try_clone()?))
        .process_group(0)
        .spawn()?;
    supervise(child, "", apart, until).await
}

/// Wait for a command that leads a process group of its own to end, with `input` on its
/// stdin if it has one. It ends when it passes its time limit, when its file gets longer
/// than `until` (see `Apart::until`), and when m8r is told to stop. Nothing of its group
/// outlives it.
async fn supervise(
    mut child: Child,
    input: &str,
    apart: Apart<'_>,
    until: Option<u64>,
) -> io::Result<End> {
    let Apart {
        output,
        limit,
        stop,
        ..
    } = apart;
    let group = child.id();
    let stdin = child.stdin.take();

    let end = {
        let wait = async {
            // The command may read slowly, or not at all, so feed it while waiting for it.
            let feed = async {
                if let Some(mut stdin) = stdin {
                    let _ = stdin.write_all(input.as_bytes()).await;
                    let _ = stdin.shutdown().await;
                }
            };
            let ((), status) = tokio::join!(feed, child.wait());
            status
        };
        tokio::select! {
            status = wait => End::Exited(status?.code()),
            () = tokio::time::sleep(limit) => End::TimedOut,
            () = longer(output, until) => End::PrintedTooMuch,
            () = stop.told() => End::Interrupted,
        }
    };

    if let Some(group) = group {
        // One that prints too much gets no time to print more.
        if matches!(end, End::TimedOut | End::Interrupted) {
            // Ask first, then insist.
            signal_group(group, "-TERM").await;
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        // Also after a clean exit: nothing that the command started outlives it.
        signal_group(group, "-KILL").await;
    }
    if !matches!(end, End::Exited(_)) {
        let _ = child.wait().await;
    }
    // Also what came between two looks, and from a command that ended by itself before
    // one: the file keeps no more than it may, and the command's end doesn't hang on when
    // m8r looked.
    let Some(until) = until else {
        return Ok(end);
    };
    if output.metadata()?.len() <= until {
        return Ok(end);
    }
    output.set_len(until)?;
    Ok(match end {
        End::Interrupted => end,
        _ => End::PrintedTooMuch,
    })
}

/// A process group as `kill` takes it: `-<group>`. None for a number that's no group of
/// m8r's making. To `kill`, `-0` is m8r's own group and `-1` is every process that the
/// account has, and a number too big for a process ID wraps around to a small one. The ID
/// of a process that m8r started is never one of those. This holds whatever gives the number.
#[must_use]
pub fn group(group: u32) -> Option<String> {
    let real = group > 1 && i32::try_from(group).is_ok();
    real.then(|| format!("-{group}"))
}

/// Send a signal to every process in the group. Nothing, if that's no group (see `group`).
/// False when no process took it: the group is gone, or `kill` didn't run.
pub(crate) async fn signal_group(group: u32, signal: &str) -> bool {
    let Some(group) = self::group(group) else {
        return false;
    };
    let sent = Command::new("kill")
        .args([signal, "--", &group])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    sent.is_ok_and(|sent| sent.success())
}

/// Whether the group still has a process. Signal 0 only asks.
pub(crate) async fn has_group(group: u32) -> bool {
    signal_group(group, "-0").await
}
