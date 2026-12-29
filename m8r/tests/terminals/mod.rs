use std::{
    fs,
    io::{self, Write},
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use loco_rs::{app::Hooks, testing::prelude::*};
use m8r::{
    app::App,
    terminals::{self, Attachment, Output, Size, Terminal, Terminals, CHUNK, MAX, SCROLLBACK},
};
use serial_test::serial;

use crate::support::Sandbox;

/// How long a test waits for a terminal: long, for a machine that's busy.
const PATIENCE: Duration = Duration::from_secs(30);

/// A login shell for a test's terminals, which reads nobody's profile. Asked for itself
/// (`-l`), it's a `/bin/sh` for someone to type in. It keeps no history: a terminal's home
/// is the developer's own, and a test leaves that as it is.
pub fn shell(sandbox: &Sandbox) -> String {
    sandbox.tool(
        "login",
        "if [ \"$1\" = -l ]; then\n  HISTFILE=/dev/null\n  export HISTFILE\n  exec /bin/sh\nfi\n\
         shift\nexec /bin/sh -c \"$@\"",
    );
    sandbox.path("bin/login").to_string_lossy().into_owned()
}

/// A page that shows a terminal, as a test has one: an attachment, and what the terminal
/// printed since the attachment last started.
struct Page {
    attachment: Attachment,
    printed: Vec<u8>,
    /// The parts that it got, as the attachment counts: where each starts and ends.
    parts: Vec<(u64, u64)>,
    /// Where the next part starts.
    at: u64,
}

impl Page {
    fn of(terminal: &Terminal) -> Self {
        Self {
            attachment: terminal.attach(),
            printed: Vec::new(),
            parts: Vec::new(),
            at: 0,
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.printed).into_owned()
    }

    /// Take the next that the attachment gives. Once the terminal has ended, this gives its
    /// exit status.
    async fn take(&mut self) -> Option<Option<i32>> {
        match self.attachment.next().await {
            Some(Output::Start(at)) => {
                self.printed.clear();
                self.parts.clear();
                self.at = at;
            }
            Some(Output::Printed(bytes)) => {
                let to = self.at + bytes.len() as u64;
                self.parts.push((self.at, to));
                self.at = to;
                self.printed.extend(bytes);
            }
            Some(Output::Ended(exit_status)) => return Some(exit_status),
            None => panic!("the attachment gives no more"),
        }
        None
    }

    /// Read until the terminal has printed `words`, and give all that it printed.
    async fn until(&mut self, words: &str) -> String {
        let read = async {
            while !self.text().contains(words) {
                let ended = self.take().await;
                assert!(ended.is_none(), "the terminal ended before {words}");
            }
        };
        let read = tokio::time::timeout(PATIENCE, read).await;
        assert!(read.is_ok(), "the terminal never printed {words}");
        self.text()
    }

    /// Read to the terminal's end, and give all that it printed and its exit status.
    async fn until_end(&mut self) -> (String, Option<i32>) {
        let read = async {
            loop {
                if let Some(exit_status) = self.take().await {
                    return exit_status;
                }
            }
        };
        let exit_status = tokio::time::timeout(PATIENCE, read).await;
        (self.text(), exit_status.expect("the terminal never ended"))
    }
}

/// Whether the process is there. One that ended is gone once its parent has taken note.
/// Signal 0 only asks, and this asks about one process: never a group, never all of them.
fn alive(pid: &str) -> bool {
    let pid: u32 = pid.parse().expect("a process's ID");
    assert!(pid > 1, "{pid} is no process that a test started");
    let pid = pid.to_string();
    let status = Command::new("kill").args(["-0", &pid]).output().unwrap();
    status.status.success()
}

#[tokio::test]
async fn what_you_type_comes_back() {
    let sandbox = Sandbox::new("terminals-typed");
    let terminals = Terminals::default();
    let terminal = terminals.open(&shell(&sandbox), "login shell", "").unwrap();
    assert_eq!((&*terminal.name, &*terminal.command), ("login shell", ""));
    assert_eq!(terminal.path(), format!("/terminals/{}", terminal.id));
    assert_eq!(terminal.ended(), None);
    let mut page = Page::of(&terminal);

    assert!(terminal.write(b"echo $((6 * 7)) apples\n".to_vec()).await);
    let printed = page.until("42 apples").await;
    // The terminal shows what you type, as a terminal does.
    assert!(printed.contains("echo $((6 * 7)) apples"), "{printed}");

    assert!(terminal.write(b"exit 3\n".to_vec()).await);
    assert_eq!(page.until_end().await.1, Some(3));
    assert!(page.attachment.next().await.is_none());
    assert_eq!(terminal.ended(), Some(Some(3)));
    // Nothing takes what you type now, and the terminal stays until someone closes it.
    assert!(!terminal.write(b"echo more\n".to_vec()).await);
    assert_eq!(terminals.list().len(), 1);
    assert!(terminals.close(&terminal.id).await);
    assert!(terminals.list().is_empty());
    assert!(!terminals.close(&terminal.id).await);
}

#[tokio::test]
async fn a_tests_login_shell_keeps_no_history() {
    let sandbox = Sandbox::new("terminals-history");
    let terminals = Terminals::default();
    let terminal = terminals.open(&shell(&sandbox), "login shell", "").unwrap();
    let mut page = Page::of(&terminal);

    // The shell that someone types in would save each line in the home of whoever runs the
    // tests, when it ends.
    assert!(
        terminal
            .write(b"echo \"history in $HISTFILE.\"\n".to_vec())
            .await
    );
    page.until("history in /dev/null.").await;

    assert!(terminals.close(&terminal.id).await);
}

#[tokio::test]
async fn a_terminals_id_is_its_own_whenever_m8r_started() {
    let sandbox = Sandbox::new("terminals-id");
    let shell = shell(&sandbox);
    let terminals = Terminals::default();
    let first = terminals.open(&shell, "first", "cat").unwrap();
    let second = terminals.open(&shell, "second", "cat").unwrap();
    // The ID is part of an address, and no number that says how many there were.
    for id in [&first.id, &second.id] {
        assert_eq!(id.len(), 8, "{id}");
        let plain = |character: char| character.is_ascii_lowercase() || character.is_ascii_digit();
        assert!(id.chars().all(plain), "{id}");
    }
    assert_ne!(first.id, second.id);

    // m8r starts again, and has new terminals. A page from before finds none of them.
    let started_again = Terminals::default();
    let new = started_again.open(&shell, "first", "cat").unwrap();
    assert!(started_again.find(&first.id).is_none());
    assert!(!started_again.close(&first.id).await);
    assert_eq!(new.ended(), None);
    assert!(terminals.find(&new.id).is_none());

    assert!(started_again.close(&new.id).await);
    for terminal in [first, second] {
        assert!(terminals.close(&terminal.id).await);
    }
}

#[tokio::test]
async fn a_page_that_comes_back_gets_what_it_missed() {
    let sandbox = Sandbox::new("terminals-scrollback");
    let terminals = Terminals::default();
    let command = "echo one; read word; echo \"two $word\"; cat";
    let terminal = terminals.open(&shell(&sandbox), "notes", command).unwrap();
    assert_eq!(terminal.command, command);

    let mut first = Page::of(&terminal);
    assert_eq!(first.until("one\r\n").await, "one\r\n");
    // The page goes, and the terminal goes on.
    drop(first);
    assert!(terminal.write(b"more\n".to_vec()).await);

    let mut second = Page::of(&terminal);
    let printed = second.until("two more\r\n").await;
    assert_eq!(printed, "one\r\nmore\r\ntwo more\r\n");
    // Two pages show the same terminal, and each gets all of it.
    let mut third = Page::of(&terminal);
    assert!(terminal.write(b"three\n".to_vec()).await);
    for page in [&mut second, &mut third] {
        let printed = page.until("three\r\nthree\r\n").await;
        assert_eq!(printed, "one\r\nmore\r\ntwo more\r\nthree\r\nthree\r\n");
    }

    assert!(terminals.close(&terminal.id).await);
    // A close is a signal's work, so there's no exit status.
    assert_eq!(second.until_end().await.1, None);
    assert_eq!(terminal.exit_status().await, None);
}

#[tokio::test]
async fn a_question_gets_one_answer_whatever_the_number_of_pages() {
    let sandbox = Sandbox::new("terminals-answer");
    let terminals = Terminals::default();
    // `cat` gives back each answer that the terminal takes.
    let command = "stty -echo; echo 'two questions, at 4 and at 16'; cat";
    let terminal = terminals.open(&shell(&sandbox), "asks", command).unwrap();
    // What a page's terminal answers to the question at a place.
    let answer = |page: u64, at: u64, words: &str| terminal.answer(page, at, words.into());
    let asked = "two questions, at 4 and at 16\r\n";
    // The program asked, and nothing answered: a page that only reads changes nothing.
    // Pages that come later get the questions, and the first answer is the program's.
    Page::of(&terminal).until(asked).await;
    let mut first = Page::of(&terminal);
    let second = Page::of(&terminal);
    assert_eq!(first.until(asked).await, asked);
    let (one, other) = (first.attachment.page(), second.attachment.page());
    assert_ne!(one, other);

    assert!(answer(one, 4, "at 4\n").await);
    // The other page's terminal answers the same question.
    assert!(!answer(other, 4, "twice\n").await);
    // An answer can come in more than one piece, from the page that gave it.
    assert!(answer(one, 4, "and more\n").await);
    // The page that was first for one question isn't for the next: it went, or it's slow.
    assert!(answer(other, 16, "at 16\n").await);
    assert!(!answer(one, 16, "twice\n").await);
    // Each page answers the questions in their order. So one before the last that has its
    // answer gets none any more, from any page.
    assert!(!answer(one, 4, "late\n").await);
    assert!(!answer(other, 4, "late\n").await);
    assert!(!answer(other, 9, "late\n").await);
    // A question is in what the terminal printed.
    assert!(!answer(one, asked.len() as u64, "none\n").await);
    assert!(!answer(one, 1_000_000, "none\n").await);
    // Both type all the same.
    assert!(terminal.write(b"typed\n".to_vec()).await);
    let all = format!("{asked}at 4\r\nand more\r\nat 16\r\ntyped\r\n");
    assert_eq!(first.until("typed\r\n").await, all);

    // A page that comes back gets the questions again, in what the terminal printed. Each
    // has its answer. A question in what the terminal printed since is new.
    let mut back = Page::of(&terminal);
    assert_eq!(back.until("typed\r\n").await, all);
    let page = back.attachment.page();
    assert!(!answer(page, 4, "twice\n").await);
    assert!(!answer(page, 16, "twice\n").await);
    assert!(answer(page, asked.len() as u64 + 2, "new\n").await);
    first.until("new\r\n").await;
    assert_eq!(first.text(), format!("{all}new\r\n"));

    assert!(terminals.close(&terminal.id).await);
    // A terminal that has ended takes no answer.
    assert!(!answer(one, all.len() as u64 + 2, "none\n").await);
}

#[tokio::test]
async fn the_first_thing_that_a_terminal_prints_can_be_a_question() {
    let sandbox = Sandbox::new("terminals-answer-first");
    let terminals = Terminals::default();
    let command = "stty -echo; printf '?'; cat";
    let terminal = terminals.open(&shell(&sandbox), "asks", command).unwrap();
    let mut page = Page::of(&terminal);
    page.until("?").await;
    let number = page.attachment.page();

    // Its place is 0, before all that the terminal printed.
    assert!(terminal.answer(number, 0, b"first\n".to_vec()).await);
    assert!(!terminal.answer(number + 1, 0, b"twice\n".to_vec()).await);
    assert_eq!(page.until("first\r\n").await, "?first\r\n");

    assert!(terminals.close(&terminal.id).await);
}

#[tokio::test]
async fn m8r_keeps_the_last_of_what_a_terminal_printed() {
    let sandbox = Sandbox::new("terminals-scrollback-limit");
    let terminals = Terminals::default();
    // 20,000 lines of 63 characters and a line end of two: more than the scrollback holds.
    let line = "a line of the many that this terminal prints, one after another";
    let all = "ready\r\ngo\r\n".len() + 20_000 * (line.len() + 2) + "the end\r\n".len();
    let command = format!("echo ready; read go; yes '{line}' | head -n 20000; echo the end; cat");
    let terminal = terminals.open(&shell(&sandbox), "a lot", &command).unwrap();
    Page::of(&terminal).until("ready").await;
    // A page comes, and reads nothing for a while: not even what it missed.
    let mut slow = Page::of(&terminal);
    assert!(matches!(
        slow.attachment.next().await,
        Some(Output::Start(0))
    ));

    assert!(terminal.write(b"go\n".to_vec()).await);
    Page::of(&terminal).until("the end\r\n").await;

    // A page that comes now gets the last of it, from the start of a line. It learns how
    // much the terminal printed before that.
    let mut late = Page::of(&terminal);
    let printed = late.until("the end\r\n").await;
    // Nothing but the lines: a count that's wrong then says what else there was.
    let odd = |line: &&str| ![line, "the end", ""].contains(line);
    let others: Vec<&str> = printed.split("\r\n").filter(odd).collect();
    assert!(others.is_empty(), "{others:?}");
    assert_eq!(late.at, all as u64);
    assert!(printed.len() <= SCROLLBACK, "{}", printed.len());
    assert!(printed.len() > SCROLLBACK - 16 * 1024, "{}", printed.len());
    assert!(printed.starts_with(line), "{:?}", &printed[..80]);
    assert_eq!(late.parts[0].0, (all - printed.len()) as u64);
    // One that read nothing all that time fell behind by more than m8r keeps. It starts anew
    // at the same place.
    assert_eq!(slow.until("the end\r\n").await, printed);
    assert_eq!(slow.parts[0].0, late.parts[0].0);
    assert_eq!(slow.at, late.at);

    assert!(terminals.close(&terminal.id).await);
}

#[tokio::test]
async fn a_page_that_starts_anew_gets_its_first_part_with_the_start() {
    let sandbox = Sandbox::new("terminals-start-anew");
    let terminals = Terminals::default();
    // More than the scrollback holds, and then more when someone says so.
    let line = "a line of the many that this terminal prints, one after another";
    let lines = format!("yes '{line}' | head -n");
    let command = format!("{lines} 20000; echo full; read go; {lines} 4000; echo the end; cat");
    let terminal = terminals.open(&shell(&sandbox), "a lot", &command).unwrap();
    Page::of(&terminal).until("full\r\n").await;

    // A page starts where the scrollback does.
    let mut page = Page::of(&terminal);
    let Some(Output::Start(start)) = page.attachment.next().await else {
        panic!("the page got no start");
    };
    // The terminal prints on before the page comes back, so the scrollback starts later
    // now. The page still gets what was there at its start: a start says where what
    // follows is, and something follows it.
    assert!(terminal.write(b"go\n".to_vec()).await);
    Page::of(&terminal).until("the end\r\n").await;
    let Some(Output::Printed(first)) = page.attachment.next().await else {
        panic!("the page got a start, and then no part");
    };
    assert_eq!(first.len(), CHUNK);
    assert!(first.starts_with(line.as_bytes()));
    // It fell behind after that, so it starts anew, and reads to the end.
    let Some(Output::Start(again)) = page.attachment.next().await else {
        panic!("the page fell behind, and got no start");
    };
    assert!(again > start + CHUNK as u64, "{again} {start}");
    page.at = again;
    let all = 24_000 * (line.len() + 2) + "full\r\ngo\r\nthe end\r\n".len();
    assert!(page.until("the end\r\n").await.starts_with(line));
    assert_eq!(page.at, all as u64);

    assert!(terminals.close(&terminal.id).await);
}

#[tokio::test]
async fn a_terminal_is_as_big_as_its_page_says() {
    let sandbox = Sandbox::new("terminals-size");
    let terminals = Terminals::default();
    let command = "stty size; trap 'stty size' WINCH; echo ready; while :; do sleep 0.1; done";
    let terminal = terminals.open(&shell(&sandbox), "size", command).unwrap();
    let mut page = Page::of(&terminal);

    let printed = page.until("ready").await;
    assert!(printed.starts_with("24 80\r\n"), "{printed:?}");

    terminal.resize(Size {
        rows: 30,
        cols: 100,
    });
    page.until("\n30 100\r").await;
    // A page is tiny only for a moment, and what draws for such a size erases its lines.
    // So the terminal takes none under 2 rows of 10: it stays as big as it was, for as
    // long as the page says nothing else.
    for (rows, cols) in [(0, 0), (1, 80), (24, 9)] {
        terminal.resize(Size { rows, cols });
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    terminal.resize(Size { rows: 2, cols: 10 });
    let printed = page.until("\n2 10\r\n").await;
    assert_eq!(printed, "24 80\r\nready\r\n30 100\r\n2 10\r\n");
    // No page shows a thousand.
    terminal.resize(Size {
        rows: 60000,
        cols: 60000,
    });
    page.until("\n1000 1000\r").await;

    assert!(terminals.close(&terminal.id).await);
}

#[tokio::test]
async fn a_terminal_that_closes_ends_all_that_it_started() {
    let sandbox = Sandbox::new("terminals-close");
    let terminals = Terminals::default();
    let pid = sandbox.path("pid");
    // The command takes no hangup, and neither does what it starts.
    let command = format!(
        "trap '' HUP; sleep 300 & echo $! > '{}'; echo started; sleep 300",
        pid.display()
    );
    let terminal = terminals
        .open(&shell(&sandbox), "stubborn", &command)
        .unwrap();
    let mut page = Page::of(&terminal);
    page.until("started").await;
    let pid = fs::read_to_string(pid).unwrap().trim().to_string();
    assert!(alive(&pid));

    let closed_at = Instant::now();
    assert!(terminals.close(&terminal.id).await);
    // m8r asked first, and waited. Then it killed the whole group.
    assert!(closed_at.elapsed() >= Duration::from_secs(1));
    assert_eq!(terminal.ended(), Some(None));
    assert!(terminals.find(&terminal.id).is_none());
    let gone_by = Instant::now() + PATIENCE;
    while alive(&pid) && Instant::now() < gone_by {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!alive(&pid), "what the terminal started outlived it");
    assert_eq!(page.until_end().await.1, None);
}

#[tokio::test]
async fn what_a_closed_terminal_started_has_time_to_end_after_its_shell() {
    let sandbox = Sandbox::new("terminals-close-grace");
    let terminals = Terminals::default();
    let saved = sandbox.path("saved");
    // The shell ends at the hangup. What it started takes the hangup, and needs a moment
    // to write down what it has.
    let command = format!(
        "(trap 'sleep 0.3; echo saved > \"{}\"; exit 0' HUP; echo started; \
         while :; do sleep 0.05; done) & wait",
        saved.display()
    );
    let terminal = terminals.open(&shell(&sandbox), "saves", &command).unwrap();
    Page::of(&terminal).until("started").await;

    let closed_at = Instant::now();
    assert!(terminals.close(&terminal.id).await);
    // m8r waited for it, and no longer than it took.
    assert_eq!(fs::read_to_string(&saved).unwrap(), "saved\n");
    assert!(closed_at.elapsed() < Duration::from_secs(1));
    assert_eq!(terminal.ended(), Some(None));
}

#[tokio::test]
#[serial]
async fn the_terminals_end_when_the_pages_stop() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("terminals-stop");
    let ctx = sandbox.context(&boot.app_context, "cat");
    let pid = sandbox.path("pid");
    // One takes no hangup, and neither does what it left in the background. The other is a
    // shell that waits for someone to type.
    let command = format!(
        "trap '' HUP; sleep 300 & echo $! > '{}'; echo started; sleep 300",
        pid.display()
    );
    let stubborn = terminals::open(&ctx, "stubborn", &command)
        .unwrap()
        .unwrap();
    let waiting = Terminals::of(&ctx)
        .unwrap()
        .open(&shell(&sandbox), "login shell", "")
        .unwrap();
    Page::of(&stubborn).until("started").await;
    let pid = fs::read_to_string(pid).unwrap().trim().to_string();
    assert!(alive(&pid));

    // What Loco calls when the pages' process is told to stop.
    App::on_shutdown(&boot.app_context).await;

    assert_eq!(stubborn.ended(), Some(None));
    assert_eq!(waiting.ended(), Some(None));
    assert!(Terminals::of(&ctx).unwrap().list().is_empty());
    // None opens from now on: nothing would close it.
    let late = terminals::open(&ctx, "late", "cat").unwrap();
    assert_eq!(
        late.unwrap_err(),
        "m8r's pages stop now, so no terminal opens."
    );
    let gone_by = Instant::now() + PATIENCE;
    while alive(&pid) && Instant::now() < gone_by {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!alive(&pid), "what a terminal started outlived the pages");
}

#[tokio::test]
async fn m8r_keeps_no_more_terminals_than_max() {
    let sandbox = Sandbox::new("terminals-max");
    let terminals = Terminals::default();
    let shell = shell(&sandbox);
    assert_eq!(MAX, 8);
    let full = "8 terminals are open, and m8r keeps no more. Close one first.";
    let ids = |terminals: &Terminals| -> Vec<String> {
        let kept = terminals.list();
        kept.iter().map(|one| one.id.clone()).collect()
    };
    let mut opened = Vec::new();
    for _ in 0..MAX {
        assert!(!terminals.full());
        let terminal = terminals.open(&shell, "one of many", "cat").unwrap();
        opened.push(terminal.id.clone());
    }
    // The oldest first.
    assert_eq!(ids(&terminals), opened);

    assert!(terminals.full());
    let problem = terminals.open(&shell, "one too many", "cat").unwrap_err();
    assert_eq!(problem, full);
    assert_eq!(terminals.list().len(), MAX);

    // One whose process ended stays, with what it printed, until a new one needs its place.
    let third = terminals.find(&opened[2]).unwrap();
    // The end of what `cat` reads, as Ctrl-D types it.
    assert!(third.write(vec![0x04]).await);
    assert_eq!(third.exit_status().await, Some(0));
    assert!(!terminals.full());
    assert_eq!(terminals.list().len(), MAX);
    // A shell that doesn't start costs it nothing.
    assert!(terminals.open("/no/such/shell", "none", "cat").is_err());
    assert_eq!(ids(&terminals), opened);
    let ninth = terminals.open(&shell, "the ninth", "cat").unwrap();
    opened.remove(2);
    opened.push(ninth.id.clone());
    assert_eq!(ids(&terminals), opened);
    assert!(terminals.full());

    // A close makes room too, once the terminal has ended. Until then it has its place:
    // this one goes on after a hangup, so m8r waits a second before it kills it.
    assert!(terminals.close(&opened[0]).await);
    let stubborn = "trap 'echo no' HUP; echo started; while :; do sleep 0.1; done";
    let stubborn = terminals.open(&shell, "stubborn", stubborn).unwrap();
    let mut page = Page::of(&stubborn);
    page.until("started").await;
    let closing = {
        let (terminals, id) = (terminals.clone(), stubborn.id.clone());
        tokio::spawn(async move { terminals.close(&id).await })
    };
    // It got the hangup, so the close has begun. Nearly all of that second is left.
    page.until("no").await;
    assert!(terminals.full());
    assert_eq!(terminals.open(&shell, "too soon", "cat").unwrap_err(), full);
    assert_eq!(terminals.list().len(), MAX);
    assert!(closing.await.unwrap());
    assert!(!terminals.full());
    assert!(terminals.open(&shell, "the tenth", "cat").is_ok());
}

#[tokio::test]
async fn a_shell_that_does_not_start_gives_no_terminal() {
    let terminals = Terminals::default();

    let problem = terminals
        .open("/no/such/shell", "login shell", "")
        .unwrap_err();

    assert!(
        problem.starts_with("m8r couldn't start a terminal with /no/such/shell: "),
        "{problem}"
    );
    assert!(terminals.list().is_empty());
}

#[tokio::test]
#[serial]
async fn whoever_opens_a_terminal_for_a_command_gets_its_exit_status() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("terminals-command");
    let ctx = sandbox.context(&boot.app_context, "cat");

    let command = "echo updating; exit 7";
    let terminal = terminals::open(&ctx, "update the agent", command)
        .unwrap()
        .unwrap();
    assert_eq!(
        (&*terminal.name, &*terminal.command),
        ("update the agent", command)
    );
    assert_eq!(terminal.exit_status().await, Some(7));
    // Anyone who asks later gets the same, and the page still shows what it printed.
    assert_eq!(terminal.exit_status().await, Some(7));
    let (printed, exit_status) = Page::of(&terminal).until_end().await;
    assert_eq!((&*printed, exit_status), ("updating\r\n", Some(7)));
    // The pages' process keeps it, where its page finds it.
    let kept = Terminals::of(&boot.app_context).unwrap();
    assert_eq!(kept.find(&terminal.id).unwrap().path(), terminal.path());

    // A command that isn't there is the shell's to report.
    let missing = terminals::open(&ctx, "missing", "no-such-command")
        .unwrap()
        .unwrap();
    assert_eq!(missing.exit_status().await, Some(127));
    // One that someone closes has no exit status, however soon the close comes.
    let closed = terminals::open(&ctx, "closed", "sleep 300")
        .unwrap()
        .unwrap();
    let closed_at = Instant::now();
    assert!(kept.close(&closed.id).await);
    assert_eq!(closed.exit_status().await, None);
    assert!(closed_at.elapsed() < PATIENCE);
}

#[tokio::test]
async fn a_terminal_gets_what_a_run_gets_of_m8rs_environment() {
    let sandbox = Sandbox::new("terminals-environment");
    let terminals = Terminals::default();
    // As the tools' own test sets them (see `a_tool_gets_nothing_of_m8rs_own_environment`).
    std::env::set_var("M8R_SECRET", "hunter2");
    std::env::set_var("M8R_TEST_DATABASE_URL", "sqlite:///var/lib/m8r/m8r.sqlite");
    std::env::set_var("M8R_TEST_LOCO_ENV", "production");
    let home = std::env::var("HOME").unwrap();

    let terminal = terminals
        .open(&shell(&sandbox), "environment", "env; pwd")
        .unwrap();
    let (printed, exit_status) = Page::of(&terminal).until_end().await;

    assert_eq!(exit_status, Some(0));
    for name in ["hunter2", "M8R_SECRET", "M8R_TEST_", "m8r.sqlite", "CARGO"] {
        assert!(!printed.contains(name), "{name}: {printed}");
    }
    let lines: Vec<&str> = printed.lines().collect();
    assert!(lines.contains(&&*format!("HOME={home}")), "{printed}");
    // What the page's xterm.js is, whatever m8r's own terminal was.
    let term: Vec<&&str> = lines.iter().filter(|l| l.starts_with("TERM=")).collect();
    assert_eq!(term, [&"TERM=xterm-256color"], "{printed}");
    assert!(lines.contains(&"COLORTERM=truecolor"), "{printed}");
    // It starts in the account's home.
    let home = fs::canonicalize(home).unwrap();
    assert_eq!(lines.last(), Some(&&*home.to_string_lossy()), "{printed}");
}

#[tokio::test]
#[serial]
async fn a_terminal_for_m8rs_own_program_starts_it_as_the_pages_started() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("terminals-own");
    let ctx = sandbox.context(&boot.app_context, "cat");
    // This process runs the tests and not m8r, so a script stands in for the program. It's
    // no command of the login shell's: that shell isn't there.
    sandbox.tool(
        "m8r",
        "echo \"asked: $*\"\necho \"in $(pwd)\"\necho \"cargo: ${CARGO_MANIFEST_DIR:+set}\"\n\
         echo \"term: $TERM\"\nexit 3",
    );
    let own = Terminals::default().with_program(sandbox.path("bin/m8r"));
    ctx.shared_store.insert(own);
    fs::remove_file(sandbox.path("bin/shell")).unwrap();

    let terminal = terminals::open_own(&ctx, "update", &["task", "update"])
        .unwrap()
        .unwrap();

    // The pages show what a person would type for it.
    assert_eq!(
        (&*terminal.name, &*terminal.command),
        ("update", "m8r task update")
    );
    let (printed, exit_status) = Page::of(&terminal).until_end().await;
    assert_eq!(exit_status, Some(3));
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(lines[0], "asked: task update", "{printed}");
    // In m8r's own directory and with its own environment, where its config and its
    // database are. What it starts gets the login shell's.
    let here = std::env::current_dir().unwrap();
    assert_eq!(lines[1], format!("in {}", here.display()), "{printed}");
    assert_eq!(lines[2], "cargo: set", "{printed}");
    assert_eq!(lines[3], "term: xterm-256color", "{printed}");

    // A program that isn't there gives no terminal, and says so.
    let missing = Terminals::default().with_program(sandbox.path("bin/nope"));
    ctx.shared_store.insert(missing);
    let refused = terminals::open_own(&ctx, "update", &["task", "update"]);
    let refused = refused.unwrap().unwrap_err();
    assert!(
        refused.starts_with("m8r couldn't start a terminal with "),
        "{refused}"
    );
    assert!(Terminals::of(&ctx).unwrap().list().is_empty());
}

/// What m8r logs while a test has this, at every level: the events on the test's thread, and
/// the records of the crates that use `log`.
pub struct Logged {
    events: Arc<Mutex<Vec<u8>>>,
    _events_go_here: tracing::subscriber::DefaultGuard,
}

static RECORDS: Mutex<Option<String>> = Mutex::new(None);

struct Records;

impl log::Log for Records {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        if let Some(records) = RECORDS.lock().unwrap().as_mut() {
            records.push_str(&format!("{} {}\n", record.target(), record.args()));
        }
    }

    fn flush(&self) {}
}

#[derive(Clone)]
struct Events(Arc<Mutex<Vec<u8>>>);

impl Write for Events {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Logged {
    /// Start to take the log. One test at a time does: the tests that do are `serial`.
    pub fn start() -> Self {
        let events = Arc::new(Mutex::new(Vec::new()));
        let writer = Events(events.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        *RECORDS.lock().unwrap() = Some(String::new());
        // The logger is the process's own, so it stays. It takes records only while a test
        // has this.
        let _ = log::set_logger(&Records);
        log::set_max_level(log::LevelFilter::Trace);
        Self {
            events,
            _events_go_here: tracing::subscriber::set_default(subscriber),
        }
    }

    /// The log so far.
    pub fn text(&self) -> String {
        let events = String::from_utf8_lossy(&self.events.lock().unwrap()).into_owned();
        let records = RECORDS.lock().unwrap().clone().unwrap_or_default();
        format!("{events}{records}")
    }

    /// Fail if the log has `words`, as they are or as the hexadecimal digits of their bytes,
    /// which is how a WebSocket message's content shows in a log.
    pub fn assert_lacks(&self, words: &str) {
        let text = self.text();
        let hex: String = words.bytes().map(|byte| format!("{byte:02x}")).collect();
        assert!(
            !text.contains(words) && !text.contains(&hex),
            "the log has {words}"
        );
    }
}

impl Drop for Logged {
    fn drop(&mut self) {
        log::set_max_level(log::LevelFilter::Off);
        *RECORDS.lock().unwrap() = None;
    }
}

#[tokio::test]
#[serial]
async fn what_a_terminal_prints_stays_out_of_the_log() {
    let logged = Logged::start();
    let sandbox = Sandbox::new("terminals-log");
    let terminals = Terminals::default();
    let terminal = terminals.open(&shell(&sandbox), "login shell", "").unwrap();
    let mut page = Page::of(&terminal);

    // What someone types is as private as what comes back: it can be a password.
    assert!(
        terminal
            .write(b"echo typed-$((40 + 2))-words\n".to_vec())
            .await
    );
    page.until("typed-42-words").await;
    terminal.resize(Size {
        rows: 30,
        cols: 100,
    });
    assert!(terminals.close(&terminal.id).await);
    page.until_end().await;
    tracing::trace!("the log takes events of {:?}", terminal);
    log::debug!("the log takes records");
    log::trace!("the log takes records of every message");

    for words in ["typed-", "-words", "echo"] {
        logged.assert_lacks(words);
    }
    let text = logged.text();
    // The log was there to take it, and a terminal shows in it as its ID and no more.
    let shown = format!(
        "the log takes events of Terminal {{ id: {:?}, .. }}",
        terminal.id
    );
    assert!(text.contains(&shown), "{text}");
    assert!(text.contains("the log takes records\n"), "{text}");
    // No crate's record at the trace level is in the binary: there the WebSocket's crate
    // logs every message.
    assert!(!text.contains("records of every message"), "{text}");
}
