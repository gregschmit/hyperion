//! What m8r runs from its user's environment: the commands of the runs, which start the
//! agents, and `gh` and `glab`. A terminal starts the same way (see `terminals`).
//!
//! Each one starts through the user's login shell, so it gets the `PATH` and the environment
//! that the developer set up there. m8r installs none of them, so any of them can be missing.
//! It gets nothing of m8r's own environment (see `KEPT`).

use std::{ffi::OsString, fs::File, io, path::Path, process::Stdio, time::Duration};

use tokio::{
    io::AsyncWriteExt,
    process::Command,
    signal::unix::{signal, SignalKind},
};

/// How long `gh` or `glab` gets to answer.
pub const ANSWER_LIMIT: Duration = Duration::from_secs(15);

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

/// How a run's command ended.
#[derive(Debug, PartialEq, Eq)]
pub enum End {
    /// It exited by itself, with this status (none if a signal killed it).
    Exited(Option<i32>),
    /// It passed the time limit, and m8r killed it.
    TimedOut,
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
            Self::Interrupted => Some("m8r stopped while the run was in progress".to_string()),
        }
    }
}

/// Run a run's `command`, a line for the shell, in `dir`, with `input` on its stdin and `env`
/// in its environment, and wait for it to end. What it prints, stdout and stderr together,
/// goes to the file `output`.
///
/// # Errors
/// When the output file can't be made, or the shell can't start.
pub async fn run_command(
    shell: &str,
    command: &str,
    dir: &Path,
    input: &str,
    output: &Path,
    limit: Duration,
    env: &[(&str, String)],
) -> io::Result<End> {
    let stdout = File::create(output)?;
    let stderr = stdout.try_clone()?;
    let mut child = login(shell)
        .args(["-lc", command])
        .current_dir(dir)
        .envs(env.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        // A group of its own, so that the command's whole tree of processes can be ended.
        .process_group(0)
        .spawn()?;
    let group = child.id();
    let stdin = child.stdin.take();
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;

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
            _ = terminate.recv() => End::Interrupted,
            _ = interrupt.recv() => End::Interrupted,
        }
    };

    if let Some(group) = group {
        if matches!(end, End::TimedOut | End::Interrupted) {
            // Ask first, then insist.
            signal_group(group, "-TERM").await;
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        // Also after a clean exit: nothing that the run started outlives it.
        signal_group(group, "-KILL").await;
    }
    if matches!(end, End::TimedOut | End::Interrupted) {
        let _ = child.wait().await;
    }
    Ok(end)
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
