use std::{
    fs,
    time::{Duration, Instant},
};

use m8r::tools::{self, Apart, End, Stop};

use crate::support::Sandbox;

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_string()).collect()
}

#[test]
fn a_signal_goes_to_a_group_that_m8r_made_and_to_no_other() {
    // To `kill`, `-0` is m8r's own group, and `-1` is every process that the account has.
    assert_eq!(tools::group(0), None);
    assert_eq!(tools::group(1), None);
    // These wrap around, in `kill`, to process 1, to group 0 and to process 2.
    assert_eq!(tools::group(u32::MAX), None);
    assert_eq!(tools::group(1 << 31), None);
    assert_eq!(tools::group(u32::MAX - 1), None);

    assert_eq!(tools::group(2).as_deref(), Some("-2"));
    assert_eq!(tools::group(54321).as_deref(), Some("-54321"));
    assert_eq!(
        tools::group(i32::MAX as u32).as_deref(),
        Some("-2147483647")
    );
}

#[tokio::test]
async fn a_tool_gets_its_arguments_as_they_are() {
    let sandbox = Sandbox::new("tools-run");
    sandbox.tool("show", r#"for word in "$@"; do echo "[$word]"; done"#);

    let output = tools::run(
        &sandbox.shell(),
        &argv(&["show", "a b", "$(id)", "; rm -rf /", "%2F"]),
        tools::ANSWER_LIMIT,
    )
    .await
    .unwrap();

    assert!(output.ok());
    assert_eq!(output.stdout, "[a b]\n[$(id)]\n[; rm -rf /]\n[%2F]\n");
}

#[tokio::test]
async fn a_tool_gets_nothing_of_m8rs_own_environment() {
    let sandbox = Sandbox::new("tools-environment");
    // Set for this process as the units set them. No other test reads these: the names are
    // not the real ones, which a test's own database goes by. A tool takes a name that it
    // knows for its own setting, as Rails takes DATABASE_URL, so it gets none of them.
    std::env::set_var("M8R_SECRET", "hunter2");
    std::env::set_var("M8R_TEST_DATABASE_URL", "sqlite:///var/lib/m8r/m8r.sqlite");
    std::env::set_var("M8R_TEST_LOCO_ENV", "production");
    let home = std::env::var("HOME").unwrap();
    let own = ["hunter2", "M8R_SECRET", "M8R_TEST_", "m8r.sqlite", "CARGO"];

    let output = tools::run(&sandbox.shell(), &argv(&["env"]), tools::ANSWER_LIMIT)
        .await
        .unwrap();
    for name in own {
        assert!(!output.stdout.contains(name), "{name}: {}", output.stdout);
    }
    // It gets who the user is, which a login starts from.
    assert!(
        output.stdout.contains(&format!("HOME={home}\n")),
        "{}",
        output.stdout
    );

    // A run's command gets the same, and what m8r gives it for the API.
    let printed = sandbox.path("printed");
    let apart = Apart {
        output: &fs::File::create(&printed).unwrap(),
        limit: Duration::from_secs(30),
        most: None,
        stop: &mut Stop::listen().unwrap(),
    };
    tools::run_command(
        &sandbox.shell(),
        "env",
        &sandbox.dir,
        "",
        apart,
        &[("M8R_URL", "http://127.0.0.1:5150".to_string())],
    )
    .await
    .unwrap();
    let printed = fs::read_to_string(&printed).unwrap();
    for name in own {
        assert!(!printed.contains(name), "{name}: {printed}");
    }
    assert!(printed.contains(&format!("HOME={home}\n")), "{printed}");
    assert!(
        printed.contains("M8R_URL=http://127.0.0.1:5150\n"),
        "{printed}"
    );
}

#[tokio::test]
async fn a_tool_that_is_not_installed_is_missing() {
    let sandbox = Sandbox::new("tools-missing");
    let shell = sandbox.shell();

    let output = tools::run(&shell, &argv(&["gh", "api"]), tools::ANSWER_LIMIT)
        .await
        .unwrap();
    assert!(output.missing() && !output.ok());

    sandbox.tool("gh", "echo 'gh: Bad credentials (HTTP 401)' >&2\nexit 1");
    let output = tools::run(&shell, &argv(&["gh", "api"]), tools::ANSWER_LIMIT)
        .await
        .unwrap();
    assert!(!output.missing() && !output.ok());
    assert_eq!(output.complaint(), "gh: Bad credentials (HTTP 401)");

    // No shell at all is an error, not a missing tool.
    assert!(
        tools::run("/no/such/shell", &argv(&["gh"]), tools::ANSWER_LIMIT)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_tool_that_gives_no_answer_is_cut_off() {
    let sandbox = Sandbox::new("tools-slow");
    let started = Instant::now();

    let result = tools::run(
        &sandbox.shell(),
        &argv(&["sleep", "30"]),
        Duration::from_millis(200),
    )
    .await;

    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn an_agent_gets_the_prompt_on_stdin_and_runs_in_the_repo() {
    let sandbox = Sandbox::new("tools-agent");
    let repo = sandbox.path("repo");
    fs::create_dir_all(&repo).unwrap();
    let printed = sandbox.path("printed");

    let apart = Apart {
        output: &fs::File::create(&printed).unwrap(),
        limit: Duration::from_secs(30),
        most: None,
        stop: &mut Stop::listen().unwrap(),
    };
    let end = tools::run_command(
        &sandbox.shell(),
        "pwd; cat; echo ' (stderr)' >&2; exit 7",
        &repo,
        "the prompt",
        apart,
        &[],
    )
    .await
    .unwrap();

    assert_eq!(end, End::Exited(Some(7)));
    assert_eq!(
        end.problem(Duration::from_secs(60)).unwrap(),
        "the command exited with status 7"
    );
    let repo = fs::canonicalize(&repo).unwrap();
    assert_eq!(
        fs::read_to_string(&printed).unwrap(),
        format!("{}\nthe prompt (stderr)\n", repo.display())
    );
    assert_eq!(End::Exited(Some(0)).problem(Duration::from_secs(60)), None);
}

#[tokio::test]
async fn an_agent_that_passes_the_time_limit_is_killed_with_what_it_started() {
    let sandbox = Sandbox::new("tools-agent-limit");
    let child = sandbox.path("child-finished");
    let printed = sandbox.path("printed");
    // The agent starts a child of its own that would outlive it, and ignores a polite request.
    let command = format!(
        "trap '' TERM; (sleep 6; touch '{}') & echo started; sleep 30",
        child.display()
    );
    let started = Instant::now();

    let apart = Apart {
        output: &fs::File::create(&printed).unwrap(),
        limit: Duration::from_millis(1500),
        most: None,
        stop: &mut Stop::listen().unwrap(),
    };
    let end = tools::run_command(&sandbox.shell(), &command, &sandbox.dir, "", apart, &[])
        .await
        .unwrap();

    assert_eq!(end, End::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(6));
    assert_eq!(
        end.problem(Duration::from_secs(120)).unwrap(),
        "the run passed the time limit of 2 minutes"
    );
    assert_eq!(fs::read_to_string(&printed).unwrap(), "started\n");
    // Its child went with it: it never gets to the end of its sleep.
    tokio::time::sleep(Duration::from_secs(8).saturating_sub(started.elapsed())).await;
    assert!(!child.exists());
}

#[test]
fn a_quoted_word_is_one_word_to_the_shell() {
    assert_eq!(tools::quote("~/git/dotfiles"), "'~/git/dotfiles'");
    assert_eq!(tools::quote(""), "''");
    // The shell reads each of these back as it was written.
    for word in [
        "a b",
        "it's",
        "$(id); rm -rf /",
        "`id`",
        "a\\b\"c",
        "-x",
        "two\nlines",
    ] {
        let read = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("printf %s {}", tools::quote(word))])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&read.stdout), word);
    }
}

#[tokio::test]
async fn a_line_that_m8r_asks_gets_no_input_and_ends_at_its_limit_with_what_it_started() {
    let sandbox = Sandbox::new("tools-ask");
    let dir = sandbox.repo();

    // The line is the shell's to read, it runs in the directory, and `cat` ends at once.
    let line = "pwd && cat; echo 'a complaint' >&2; exit 3";
    let said = tools::ask(&sandbox.shell(), line, &dir, tools::ANSWER_LIMIT, None).await;
    let said = said.unwrap();
    assert_eq!(said.code, Some(3));
    assert_eq!(said.stdout, format!("{}\n", dir.display()));
    assert_eq!(said.stderr, "a complaint\n");

    // One that gives no answer is cut off, and so is what it started.
    let child = sandbox.path("child-finished");
    let line = format!("(sleep 3; touch '{}') & sleep 30", child.display());
    let started = Instant::now();
    let limit = Duration::from_millis(300);
    let slow = tools::ask(&sandbox.shell(), &line, &dir, limit, None).await;
    assert_eq!(slow.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(3));
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!child.exists(), "what the line started outlived it");
    assert!(
        tools::ask("/no/such/shell", "true", &dir, tools::ANSWER_LIMIT, None)
            .await
            .is_err()
    );

    // With something that tells of a stop of m8r, the line still gets its time and its
    // answer, while no stop comes.
    let mut stop = Stop::listen().unwrap();
    let said = tools::ask(&sandbox.shell(), "echo hi", &dir, limit, Some(&mut stop)).await;
    assert_eq!(said.unwrap().stdout, "hi\n");
    let slow = tools::ask(&sandbox.shell(), "sleep 30", &dir, limit, Some(&mut stop)).await;
    assert_eq!(slow.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    assert!(!stop.came());
}

#[tokio::test]
async fn a_line_that_prints_more_than_m8r_reads_of_an_answer_is_cut_off() {
    let sandbox = Sandbox::new("tools-ask-flood");
    let dir = sandbox.repo();
    let shell = sandbox.shell();
    let flood = |bytes: u64| format!("head -c {bytes} /dev/zero | tr '\\0' x");

    // As much as m8r reads is an answer.
    let most = tools::ANSWER_BYTES;
    let said = tools::ask(&shell, &flood(most), &dir, tools::ANSWER_LIMIT, None).await;
    assert_eq!(said.unwrap().stdout.len() as u64, most);

    // One byte more is none, on either output. The line doesn't get the rest of its time,
    // and what it started ends with it.
    let child = sandbox.path("child-finished");
    let limit = Duration::from_secs(15);
    for output in ["", " >&2"] {
        let line = format!(
            "(sleep 3; touch '{}') & {}{output}; sleep 30",
            child.display(),
            flood(most + 1)
        );
        let started = Instant::now();
        let said = tools::ask(&shell, &line, &dir, limit, None).await;
        assert_eq!(
            said.unwrap_err().kind(),
            std::io::ErrorKind::FileTooLarge,
            "{output}"
        );
        assert!(started.elapsed() < Duration::from_secs(3), "{output}");
    }
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!child.exists(), "what the line started outlived it");
}

#[tokio::test]
async fn a_line_of_an_update_that_prints_more_than_it_may_ends_there() {
    let sandbox = Sandbox::new("tools-line-flood");
    let dir = sandbox.repo();
    let printed = sandbox.path("printed");
    fs::write(&printed, "what was there\n").unwrap();
    let file = fs::File::options().append(true).open(&printed).unwrap();
    let mut stop = Stop::listen().unwrap();
    let limit = Duration::from_secs(60);
    let length = || fs::metadata(&printed).unwrap().len();
    let had = length();

    // A line may print as much as its limit says, after what the file had.
    let apart = Apart {
        output: &file,
        limit,
        most: Some(1000),
        stop: &mut stop,
    };
    let line = "head -c 1000 /dev/zero | tr '\\0' x";
    let end = tools::run_line(&sandbox.shell(), line, &dir, Some(apart), &[]).await;
    assert_eq!(end.unwrap(), End::Exited(Some(0)));
    assert_eq!(length(), had + 1000);

    // One that prints more is killed at once, with what it started, and the file keeps no
    // more of it than the limit. It doesn't get the time that a line gets to end itself.
    let child = sandbox.path("child-finished");
    let line = format!(
        "trap '' TERM; (sleep 3; touch '{}') & head -c 5000000 /dev/zero | tr '\\0' x; sleep 30",
        child.display()
    );
    let apart = Apart {
        output: &file,
        limit,
        most: Some(1000),
        stop: &mut stop,
    };
    let started = Instant::now();
    let end = tools::run_line(&sandbox.shell(), &line, &dir, Some(apart), &[]).await;
    let end = end.unwrap();
    assert_eq!(end, End::PrintedTooMuch);
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(length(), had + 2000);
    assert_eq!(
        end.problem(limit).unwrap(),
        "the command printed more than m8r keeps"
    );
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!child.exists(), "what the line started outlived it");

    // One that prints too much and ends by itself before m8r looks ends the same way.
    let apart = Apart {
        output: &file,
        limit,
        most: Some(10),
        stop: &mut stop,
    };
    let line = "echo 0123456789abcdef";
    let end = tools::run_line(&sandbox.shell(), line, &dir, Some(apart), &[]).await;
    assert_eq!(end.unwrap(), End::PrintedTooMuch);
    assert_eq!(length(), had + 2010);
    assert!(fs::read_to_string(&printed)
        .unwrap()
        .ends_with("x0123456789"));
}

#[tokio::test]
async fn a_line_of_an_update_prints_to_the_end_of_its_file_and_ends_at_its_limit() {
    let sandbox = Sandbox::new("tools-line");
    let dir = sandbox.repo();
    let printed = sandbox.path("printed");
    fs::write(&printed, "what was there\n").unwrap();
    let file = fs::File::options().append(true).open(&printed).unwrap();
    let env = [("GIT_TERMINAL_PROMPT", "0".to_string())];

    // It has no input, and what it prints on both outputs goes after what the file had.
    let line = "cat; pwd; echo \"prompt: $GIT_TERMINAL_PROMPT\" >&2";
    let mut stop = Stop::listen().unwrap();
    let limit = Duration::from_secs(60);
    let apart = Apart {
        output: &file,
        limit,
        most: None,
        stop: &mut stop,
    };
    let end = tools::run_line(&sandbox.shell(), line, &dir, Some(apart), &env).await;
    assert_eq!(end.unwrap(), End::Exited(Some(0)));
    assert_eq!(
        fs::read_to_string(&printed).unwrap(),
        format!("what was there\n{}\nprompt: 0\n", dir.display())
    );
    let apart = Apart {
        output: &file,
        limit,
        most: None,
        stop: &mut stop,
    };
    let end = tools::run_line(&sandbox.shell(), "exit 9", &dir, Some(apart), &[]).await;
    assert_eq!(end.unwrap(), End::Exited(Some(9)));

    // One that hangs is killed at the limit, with what it started.
    let child = sandbox.path("child-finished");
    let line = format!(
        "(sleep 5; touch '{}') & echo started; sleep 30",
        child.display()
    );
    let started = Instant::now();
    let limit = Duration::from_millis(500);
    let apart = Apart {
        output: &file,
        limit,
        most: None,
        stop: &mut stop,
    };
    let end = tools::run_line(&sandbox.shell(), &line, &dir, Some(apart), &[]).await;
    assert_eq!(end.unwrap(), End::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(fs::read_to_string(&printed).unwrap().ends_with("started\n"));
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(!child.exists(), "what the line started outlived it");

    // With no file, the line has what m8r has, which here is this test's own output.
    let end = tools::run_line(&sandbox.shell(), "exit 4", &dir, None, &[]).await;
    assert_eq!(end.unwrap(), End::Exited(Some(4)));
}
