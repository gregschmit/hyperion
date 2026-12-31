use std::fs::{self, File};

use loco_rs::{boot::run_task, prelude::*};
use m8r::{
    app::App,
    models::{
        agent_task_repos, agent_task_runs, agent_tasks, errors, git_items, repos, sessions,
        settings as record, sign_in_codes,
    },
    settings::Settings,
};
use serial_test::serial;

use crate::{
    stream::{STEPS, STREAM},
    support::{
        self, ask, queue_all, queue_one, start, task, task_params, watch, Sandbox, GH, ISSUES,
        REQUESTS,
    },
};

async fn tick(ctx: &AppContext) {
    // Loco's command-line task, by its path: `task` alone is one of m8r's here.
    run_task::<App>(
        ctx,
        Some(&"tick".to_string()),
        &loco_rs::task::Vars::default(),
    )
    .await
    .unwrap();
}

/// Queue a run of a new task in the sandbox's repo: the agent's command, with `prompt`.
/// The first one is called `triage`, and each later one has a name of its own.
async fn queue(ctx: &AppContext, sandbox: &Sandbox, prompt: &str) -> agent_task_runs::Model {
    let made = agent_tasks::Entity::find().count(&ctx.db).await.unwrap();
    let name = match made {
        0 => "triage".to_string(),
        made => format!("triage {}", made + 1),
    };
    let params = agent_tasks::Params {
        name,
        ..task_params(&sandbox.repo(), prompt)
    };
    let task = task(ctx, &params).await;
    queue_one(&ctx.db, &task).await
}

/// The clone at `dir` as one of m8r's repos, with the project at `url`.
async fn repo(ctx: &AppContext, dir: &std::path::Path, url: &str) -> m8r::models::repos::Model {
    support::repo(&ctx.db, &dir.to_string_lossy(), url).await
}

/// What the open errors are about.
async fn errors(ctx: &AppContext) -> Vec<String> {
    let open = errors::Model::open(&ctx.db).await.unwrap();
    open.into_iter().map(|error| error.subject).collect()
}

/// A command that prints on both of its outputs, and then ends as `$1` says.
const PRINTER: &str = r#"
cat > /dev/null
echo "working in $(pwd)"
echo "done" >&2
exit "${1:-0}"
"#;

#[tokio::test]
#[serial]
async fn a_tick_runs_the_oldest_queued_run_with_its_compiled_prompt() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-run");
    // The forges say that each of the git items is open.
    sandbox.tool("gh", r#"echo '{"title": "An open one", "state": "open"}'"#);
    sandbox.tool(
        "glab",
        r#"echo '{"title": "An open one", "state": "opened"}'"#,
    );
    let ctx = sandbox.context(&boot.app_context, "cat");
    // The run's repo has an issue and a PR, and another repo has an MR.
    repo(&ctx, &sandbox.repo(), "https://github.com/o/r").await;
    repo(
        &ctx,
        &sandbox.another_repo("other"),
        "https://git.example.com/g/p",
    )
    .await;
    watch(&ctx, "https://github.com/o/r/issues/1").await;
    watch(&ctx, "https://github.com/o/r/pull/2").await;
    watch(&ctx, "https://git.example.com/g/p/-/merge_requests/3").await;
    // A review of the PRs/MRs: the task's category says which of its repo's items its
    // prompt gets.
    let params = agent_tasks::Params {
        name: "review".to_string(),
        category: REQUESTS.to_string(),
        ..task_params(
            &sandbox.repo(),
            "{{ m8r_prompt }}\n\nReview these:\n{{ git_items }}",
        )
    };
    let reviews = task(&ctx, &params).await;
    let run = queue_one(&ctx.db, &reviews).await;
    let elsewhere = sandbox.another_repo("elsewhere");
    let later = support::queue(&ctx.db, "triage", &elsewhere.to_string_lossy(), "cat").await;

    tick(&ctx).await;

    let run = agent_task_runs::Model::find(&ctx.db, run.id).await.unwrap();
    assert_eq!(run.status, "done", "{}", run.error);
    assert!(run.started_at.is_some() && run.finished_at.is_some());
    // `cat` prints its input back. A time started the run, so it has no prompt of its own.
    assert_eq!(run.output, run.input);
    assert_eq!(run.prompt, "");
    assert!(
        run.input.starts_with("You are running in m8r"),
        "{}",
        run.input
    );
    assert!(
        run.input.ends_with(
            "\n\nReview these:\n\
             - item 2 (medium): https://github.com/o/r/pull/2"
        ),
        "{}",
        run.input
    );
    // The file that held what the run printed while it was in progress is gone.
    let printed = Settings::from_context(&ctx).unwrap().output_file(run.id);
    assert!(!printed.exists());
    // One task for each tick: the next one's run waits for the next tick.
    assert_eq!(
        agent_task_runs::Model::find(&ctx.db, later.id)
            .await
            .unwrap()
            .status,
        "queued"
    );
    assert!(errors(&ctx).await.is_empty());
}

#[tokio::test]
#[serial]
async fn a_run_keeps_what_its_command_printed_when_the_command_fails() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-failed");
    sandbox.tool("printer", PRINTER);
    let ctx = sandbox.context(&boot.app_context, "printer 3");
    let run = queue(&ctx, &sandbox, "{{ m8r_prompt }}").await;

    tick(&ctx).await;

    let run = agent_task_runs::Model::find(&ctx.db, run.id).await.unwrap();
    assert_eq!(run.status, "failed");
    assert_eq!(run.error, "the command exited with status 3");
    // What it printed, stdout and stderr together. It ran in the repo.
    let repo = fs::canonicalize(sandbox.repo()).unwrap();
    assert_eq!(run.output, format!("working in {}\ndone\n", repo.display()));
}

/// An agent that keeps the git items as m8r's prompt says, with the prompt's own commands: it
/// takes each one from its prompt, puts in what the prompt leaves open, and runs it. Then it
/// tries what its token doesn't cover, and leaves the token for the test.
const KEEPER: &str = r#"
prompt=$(cat)
# The prompt's command that has `$1` in it: a command is one line.
given() { printf '%s\n' "$prompt" | grep -- "$1"; }

echo "listed: $(eval "$(given 'api/git_items?repo_id=')")"
# The PR of item 1 merged, and the review of item 2 is done.
eval "$(given '-X DELETE' | sed 's/NUMBER/1/')" > /dev/null
eval "$(given '-X PATCH' | sed 's/NUMBER/2/')" > /dev/null
# The agent opened a PR for the developer to follow, and one in a repo that m8r doesn't have.
add=$(given '"url": "URL"')
added() { printf '%s\n' "$add" | sed -e "s|\"URL\"|\"$1\"|"; }
eval "$(added https://github.com/o/r/pull/9)" > /dev/null
echo "elsewhere: $(eval "$(added https://github.com/o/unknown/pull/1)")"

echo "tasks: $(curl -sS -o /dev/null -w '%{http_code}' "$M8R_URL/api/agent_tasks" -H "Authorization: Bearer $M8R_TOKEN")"
printf '%s %s' "$M8R_URL" "$M8R_TOKEN" > left-by-the-run
"#;

#[tokio::test]
#[serial]
async fn a_runs_agent_keeps_the_git_items_with_the_commands_of_m8rs_prompt() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-git-items-api");
    sandbox.tool("keeper", KEEPER);
    // The pages are up, where the run's environment says.
    sandbox.serve(boot.router.clone().unwrap());
    let ctx = sandbox.context(&boot.app_context, "keeper");
    // The run's repo has two PRs, and another repo has an MR.
    repo(&ctx, &sandbox.repo(), "https://github.com/o/r").await;
    let merged = watch(&ctx, "https://github.com/o/r/pull/1").await;
    let review = git_items::Params {
        url: "https://github.com/o/r/pull/2".to_string(),
        changes: git_items::Changes {
            action: Some("review".to_string()),
            ..git_items::Changes::default()
        },
    };
    git_items::Model::create(&ctx.db, &review)
        .await
        .unwrap()
        .unwrap();
    let other = watch(&ctx, "https://git.example.com/g/p/-/merge_requests/3").await;
    let params = agent_tasks::Params {
        agent_id: support::agent_that_runs(&ctx.db, "keeper").await.id,
        category: agent_tasks::Items::All.as_str().into(),
        ..task_params(&sandbox.repo(), "{{ m8r_prompt }}")
    };
    let keeper = task(&ctx, &params).await;
    let run = queue_one(&ctx.db, &keeper).await;

    tick(&ctx).await;

    let run = agent_task_runs::Model::find(&ctx.db, run.id).await.unwrap();
    assert_eq!(run.status, "done", "{} {}", run.error, run.output);
    // It read the list of its own repo: the pending review first, and no other repo's.
    assert!(
        run.output
            .starts_with(r#"listed: [{"action":"review","category":"pull/merge requests","checked_at":null,"id":2,"#),
        "{}",
        run.output
    );
    assert!(!run.output.contains(&other.url), "{}", run.output);
    // m8r takes an item only for a repo that it has, and says so.
    assert!(
        run.output.contains(
            "elsewhere: {\"error\":\"Bad Request\",\"description\":\"m8r has no repo for \
             https://github.com/o/unknown. Add that repo first: an item is in one.\"}"
        ),
        "{}",
        run.output
    );
    // Its token cannot change tasks.
    assert!(run.output.ends_with("tasks: 403\n"), "{}", run.output);
    // The input, which the run's page shows, holds neither the address nor the token.
    assert!(!run.input.contains("http://127.0.0.1"), "{}", run.input);
    assert!(!run.input.contains("eyJ"), "{}", run.input);

    let mut left: Vec<_> = git_items::Model::list(&ctx.db, git_items::Filter::default())
        .await
        .unwrap()
        .into_iter()
        .map(|(item, repo)| (item.url, item.action, item.note, repo.url))
        .collect();
    // The path of the temporary clone sorts differently on different hosts.
    left.sort();
    assert!(!left.iter().any(|item| item.0 == merged.url));
    let item = |url: &str, action: &str, note: &str, project: &str| {
        (
            url.to_string(),
            action.to_string(),
            note.to_string(),
            project.to_string(),
        )
    };
    assert_eq!(
        left,
        [
            item(&other.url, "", "", "https://git.example.com/g/p"),
            item(
                "https://github.com/o/r/pull/2",
                "",
                "",
                "https://github.com/o/r"
            ),
            item(
                "https://github.com/o/r/pull/9",
                "review",
                "Why the developer follows it",
                "https://github.com/o/r"
            ),
        ]
    );

    // The run is over, and so is its token.
    let left = fs::read_to_string(sandbox.repo().join("left-by-the-run")).unwrap();
    let (url, token) = left.split_once(' ').unwrap();
    // Not std's Command: the test's own thread serves the pages.
    let status = tokio::process::Command::new("curl")
        .args(["-sS", "-o", "/dev/null", "-w", "%{http_code}"])
        .args([&format!("{url}/api/git_items"), "-H"])
        .arg(format!("Authorization: Bearer {token}"))
        .output()
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&status.stdout), "401");
}

#[tokio::test]
#[serial]
async fn the_report_of_an_agent_that_prints_a_stream_is_its_answer() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-stream");
    // An agent that prints its steps as it takes them, as `claude -p --output-format
    // stream-json --verbose` does. With an argument, it's killed before its answer.
    let lines: Vec<&str> = STREAM.lines().collect();
    let (steps, answer) = (lines[..7].join("\n"), lines[7]);
    sandbox.tool(
        "streamer",
        &format!(
            "cat > /dev/null\ncat <<'STEPS'\n{steps}\nSTEPS\n[ -n \"$1\" ] && exit 3\n\
             cat <<'ANSWER'\n{answer}\nANSWER"
        ),
    );
    let ctx = sandbox.context(&boot.app_context, "streamer");
    let run = queue(&ctx, &sandbox, "Review it.").await;

    tick(&ctx).await;

    let run = agent_task_runs::Model::find(&ctx.db, run.id).await.unwrap();
    assert_eq!(run.status, "done", "{}", run.error);
    // Not the lines of JSON: what `claude -p` prints alone.
    assert_eq!(run.output, "## Review\n\nLooks **good**.");

    // One that ends with no answer leaves the steps that it got to.
    let ctx = sandbox.context(&boot.app_context, "streamer cut");
    let run = queue(&ctx, &sandbox, "Review it.").await;
    tick(&ctx).await;
    let run = agent_task_runs::Model::find(&ctx.db, run.id).await.unwrap();
    assert_eq!(
        (run.status.as_str(), run.error.as_str()),
        ("failed", "the command exited with status 3")
    );
    assert_eq!(run.output, STEPS);
}

#[tokio::test]
#[serial]
async fn a_run_fails_at_once_when_it_cannot_start() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-cannot-start");
    let ctx = sandbox.context(&boot.app_context, "cat");
    let failed = |ctx: AppContext, run: agent_task_runs::Model| async move {
        tick(&ctx).await;
        let run = agent_task_runs::Model::find(&ctx.db, run.id).await.unwrap();
        assert_eq!(run.status, "failed");
        assert!(run.started_at.is_none());
        run.error
    };

    // The clone is gone.
    let run = support::queue(&ctx.db, "gone clone", "/no/such/clone", "cat").await;
    assert_eq!(
        failed(ctx.clone(), run).await,
        "/no/such/clone isn't a directory."
    );

    // The repo went while its run waited.
    let run = queue(&ctx, &sandbox, "Triage.").await;
    let mut nowhere = run.clone().into_active_model();
    nowhere.repo_id = Set(None);
    nowhere.update(&ctx.db).await.unwrap();
    assert_eq!(
        failed(ctx.clone(), run).await,
        "The run's repo was removed before the run started."
    );

    // The prompt doesn't compile. m8r checks one when it saves it, so this one came another
    // way.
    let run = queue(&ctx, &sandbox, "Triage.").await;
    let found = agent_tasks::Model::find(&ctx.db, run.agent_task_id).await;
    let mut broken = found.unwrap().0.into_active_model();
    broken.prompt = Set("{{ gone }}".to_string());
    broken.update(&ctx.db).await.unwrap();
    let error = failed(ctx.clone(), run).await;
    assert!(error.starts_with("The prompt doesn't compile."), "{error}");

    // The task left the repo at the moment when the run was queued, so the change to the task
    // found no run to drop. The task's command doesn't start in a repo that isn't its own.
    let run = queue(&ctx, &sandbox, "Triage.").await;
    agent_task_repos::Entity::delete_many()
        .filter(agent_task_repos::Column::AgentTaskId.eq(run.agent_task_id))
        .exec(&ctx.db)
        .await
        .unwrap();
    assert_eq!(
        failed(ctx.clone(), run).await,
        "The run's task stopped running in this repo before the run started."
    );
}

#[tokio::test]
#[serial]
async fn a_tick_queues_the_tasks_that_are_due() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-tasks");
    let ctx = sandbox.context(&boot.app_context, "cat");
    // One that's due every minute, one whose only time is long gone, and one with no times,
    // which runs only when asked.
    for (name, when) in [
        ("triage", "every minute"),
        ("review", "on 2001-01-01 at 00:00"),
        ("deploy", ""),
    ] {
        let params = agent_tasks::Params {
            name: name.to_string(),
            schedule: when.into(),
            ..task_params(&sandbox.repo(), "Go.")
        };
        task(&ctx, &params).await;
    }

    tick(&ctx).await;
    let queued = agent_task_runs::Model::recent(&ctx.db, 10).await.unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(
        (queued[0].name.as_str(), queued[0].status.as_str()),
        ("triage", "done")
    );
    assert_eq!(queued[0].output, "Go.");
}

#[tokio::test]
#[serial]
async fn a_task_that_is_not_enabled_runs_only_when_asked() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-not-enabled");
    let ctx = sandbox.context(&boot.app_context, "cat");
    let params = agent_tasks::Params {
        schedule: "every minute".into(),
        enabled: false,
        ..task_params(&sandbox.repo(), "Go.")
    };
    let off = task(&ctx, &params).await;

    // Its time comes every minute, and nothing starts. m8r has a task, so nothing is
    // wrong either.
    tick(&ctx).await;
    assert!(agent_task_runs::Model::recent(&ctx.db, 10)
        .await
        .unwrap()
        .is_empty());
    assert!(errors(&ctx).await.is_empty());

    // "Run" queues its run all the same, and a tick starts it.
    queue_one(&ctx.db, &off).await;
    tick(&ctx).await;
    let ran = agent_task_runs::Model::recent(&ctx.db, 10).await.unwrap();
    assert_eq!(ran.len(), 1);
    assert_eq!(
        (ran[0].status.as_str(), ran[0].output.as_str()),
        ("done", "Go.")
    );
}

#[tokio::test]
#[serial]
async fn a_tasks_error_lasts_until_its_next_run_goes_well() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-task-error");
    // The agent's tool isn't there yet: the developer still has to install it.
    let ctx = sandbox.context(&boot.app_context, "cat");
    sandbox.remove_tool("claude");
    let run = queue(&ctx, &sandbox, "Triage.").await;
    let (task, _) = agent_tasks::Model::find(&ctx.db, run.agent_task_id)
        .await
        .unwrap();
    let repo = sandbox.repo();
    let open = |ctx: AppContext| async move { errors::Model::open(&ctx.db).await.unwrap() };

    tick(&ctx).await;
    let run = agent_task_runs::Model::find(&ctx.db, run.id).await.unwrap();
    assert_eq!(run.status, "failed");
    assert_eq!(run.error, "the command wasn't found (exit status 127)");
    // The run that failed raised the error of its task in its repo, which leads to the run.
    let raised = open(ctx.clone()).await;
    assert_eq!(raised.len(), 1);
    assert_eq!(
        raised[0].subject,
        format!("task {} in {}", task.id, repo.display())
    );
    assert_eq!(
        raised[0].message,
        format!(
            "Run {} (triage) failed: the command wasn't found (exit status 127)",
            run.id
        )
    );
    assert_eq!(raised[0].agent_task_run_id, Some(run.id));

    // It fails again: still one error, which says what the latest run did.
    let again = queue_one(&ctx.db, &task).await;
    tick(&ctx).await;
    let still = open(ctx.clone()).await;
    assert_eq!(still.len(), 1);
    assert_eq!(still[0].id, raised[0].id);
    assert_eq!(still[0].agent_task_run_id, Some(again.id));
    assert!(still[0].message.starts_with(&format!("Run {} ", again.id)));

    // The developer installs the tool. The next run goes well, and that clears the error.
    sandbox.tool("claude", "cat");
    queue_all(&ctx.db, &task).await;
    tick(&ctx).await;
    assert!(open(ctx.clone()).await.is_empty());
    // The list keeps it.
    let kept = errors::Model::list(&ctx.db, 10).await.unwrap();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].cleared_at.is_some());
}

#[tokio::test]
#[serial]
async fn a_tick_says_what_m8r_needs_before_anything_runs() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-setup");
    let ctx = sandbox.context(&boot.app_context, "cat");

    // A new m8r has no task.
    tick(&ctx).await;
    assert_eq!(errors(&ctx).await, ["tasks"]);

    // The error goes when there's one.
    let only = task(&ctx, &task_params(&sandbox.repo(), "Go.")).await;
    tick(&ctx).await;
    assert!(errors(&ctx).await.is_empty());

    // And it's back when that goes.
    agent_tasks::Model::remove(&ctx.db, only.id)
        .await
        .unwrap()
        .unwrap();
    tick(&ctx).await;
    assert_eq!(errors(&ctx).await, ["tasks"]);
}

/// A command that isn't an agent's: it says what it was started with and what it got.
const OTHER: &str = r#"
echo "arguments: $*"
echo "stdin: $(cat)"
echo "api: ${M8R_URL:+there} ${M8R_TOKEN:+there}"
"#;

#[tokio::test]
#[serial]
async fn a_run_is_its_tasks_agent_with_its_prompt_on_stdin() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-other");
    sandbox.tool("other-tool", OTHER);
    // The default agent is another one: a run starts its task's.
    let ctx = sandbox.context(&boot.app_context, "false");
    let command = r#"other-tool "Update the changelog.""#;
    let agent = support::agent_that_runs(&ctx.db, command).await;
    let agent_id = agent.id;
    let params = |prompt: &str| agent_tasks::Params {
        name: "other".to_string(),
        schedule: "every minute".into(),
        agent_id,
        ..task_params(&sandbox.repo(), prompt)
    };
    // An agent needs no prompt of its task's.
    let blank = task(&ctx, &params("")).await;

    tick(&ctx).await;

    let ran = agent_task_runs::Model::recent(&ctx.db, 10).await.unwrap();
    assert_eq!(ran.len(), 1);
    assert_eq!(ran[0].status, "done", "{}", ran[0].error);
    // The run keeps the line that m8r started the agent with.
    assert_eq!(ran[0].command, agent.line(None).unwrap());
    assert_eq!(ran[0].input, "");
    assert_eq!(
        ran[0].output,
        "arguments: Update the changelog.\nstdin: \napi: there there\n"
    );

    // And one with a prompt gets it. Its task has no category, so it gets no items,
    // whatever is on the git items.
    blank.delete(&ctx.db).await.unwrap();
    watch(&ctx, "https://github.com/o/r/issues/1").await;
    task(&ctx, &params("For [{{ category }}]: {{ git_items }}")).await;
    tick(&ctx).await;
    let ran = agent_task_runs::Model::recent(&ctx.db, 1).await.unwrap();
    assert_eq!(
        ran[0].output,
        "arguments: Update the changelog.\nstdin: For []: (nothing)\napi: there there\n"
    );
}

/// An agent that keeps what it got on stdin, in its clone, and reports.
const AGENT: &str = r#"
cat > got
echo "I did what the prompt said."
"#;

#[tokio::test]
#[serial]
async fn a_run_gets_its_own_prompt_where_its_tasks_prompt_names_it() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-run-prompt");
    sandbox.tool("agent", AGENT);
    let ctx = sandbox.context(&boot.app_context, "agent");
    // A task with no times, for work that someone asks for. It takes its repo's issues, and
    // m8r has no git items.
    repo(&ctx, &sandbox.repo(), "https://github.com/o/r").await;
    let params = agent_tasks::Params {
        name: "ad hoc".to_string(),
        schedule: "".into(),
        category: ISSUES.to_string(),
        agent_id: support::agent_that_runs(&ctx.db, "agent").await.id,
        ..task_params(
            &sandbox.repo(),
            "{{ m8r_prompt }}\n\nThis time:\n{{ run_prompt }}\n\nThe git items now:\n\
             {{ git_items }}",
        )
    };
    let ad_hoc = task(&ctx, &params).await;
    let got = || fs::read_to_string(sandbox.repo().join("got")).unwrap();

    // Nobody asked, so a tick starts nothing.
    tick(&ctx).await;
    assert!(agent_task_runs::Model::recent(&ctx.db, 10)
        .await
        .unwrap()
        .is_empty());

    // Someone asks, and says what to do this time.
    let asked = ask(&ctx.db, &ad_hoc, "Fix the flaky test.\nIt's the one in CI.").await;
    tick(&ctx).await;
    let run = agent_task_runs::Model::find(&ctx.db, asked.id)
        .await
        .unwrap();
    assert_eq!(run.status, "done", "{}", run.error);
    assert_eq!(run.output, "I did what the prompt said.\n");
    // The run keeps its own prompt. Its input is what its agent got: the task's prompt, with
    // the run's where that names it. Nothing is on the git items, and the run started all
    // the same.
    assert_eq!(run.prompt, "Fix the flaky test.\nIt's the one in CI.");
    assert_eq!(run.input, got());
    assert!(
        run.input.starts_with("You are running in m8r"),
        "{}",
        run.input
    );
    assert!(
        run.input.ends_with(
            "\n\nThis time:\nFix the flaky test.\nIt's the one in CI.\n\n\
             The git items now:\n(nothing)"
        ),
        "{}",
        run.input
    );
    // Once: the prompt named it, so m8r adds nothing at the end.
    assert_eq!(run.input.matches("Fix the flaky test.").count(), 1);

    // A run with no prompt of its own gets nothing there.
    let unprompted = queue_one(&ctx.db, &ad_hoc).await;
    tick(&ctx).await;
    let run = agent_task_runs::Model::find(&ctx.db, unprompted.id)
        .await
        .unwrap();
    assert_eq!(run.status, "done", "{}", run.error);
    assert_eq!((run.prompt.as_str(), run.input.as_str()), ("", &*got()));
    assert!(
        run.input
            .ends_with("\n\nThis time:\n\n\nThe git items now:\n(nothing)"),
        "{}",
        run.input
    );
    assert!(errors(&ctx).await.is_empty());
}

#[tokio::test]
#[serial]
async fn a_run_gets_its_own_prompt_at_the_end_of_a_prompt_that_does_not_name_it() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-run-prompt-end");
    sandbox.tool("agent", AGENT);
    let ctx = sandbox.context(&boot.app_context, "agent");
    // A task with times, whose prompt says nothing of a run's own.
    let params = agent_tasks::Params {
        schedule: "every minute".into(),
        agent_id: support::agent_that_runs(&ctx.db, "agent").await.id,
        ..task_params(
            &sandbox.repo(),
            "{{ m8r_prompt }}\n\nUpdate the changelog.\n",
        )
    };
    let changelog = task(&ctx, &params).await;
    let got = || fs::read_to_string(sandbox.repo().join("got")).unwrap();

    // Someone asks for a run of it with a prompt, in the minute before its time comes.
    let asked = ask(&ctx.db, &changelog, "Only the entries since v2.").await;
    tick(&ctx).await;

    // The run that was asked for went first, and its agent got its prompt after the task's,
    // with a blank line between them.
    let run = agent_task_runs::Model::find(&ctx.db, asked.id)
        .await
        .unwrap();
    assert_eq!(run.status, "done", "{}", run.error);
    assert_eq!(run.prompt, "Only the entries since v2.");
    assert_eq!(run.input, got());
    assert!(
        run.input
            .ends_with("\n\nUpdate the changelog.\n\nOnly the entries since v2."),
        "{}",
        run.input
    );
    // The time's run is another one, which waited behind it: one run of a task at a time
    // works in a clone.
    let all = agent_task_runs::Model::recent(&ctx.db, 10).await.unwrap();
    assert_eq!(all.len(), 2);
    let timed = &all[0];
    assert_eq!(
        (timed.status.as_str(), timed.prompt.as_str()),
        ("queued", "")
    );

    // The next tick starts it. It gets the task's prompt, and no more.
    tick(&ctx).await;
    let timed = agent_task_runs::Model::find(&ctx.db, timed.id)
        .await
        .unwrap();
    assert_eq!(timed.status, "done", "{}", timed.error);
    assert_eq!(timed.input, got());
    assert!(
        timed.input.ends_with("\n\nUpdate the changelog.\n"),
        "{}",
        timed.input
    );
    assert!(!timed.input.contains("Only the entries since v2."));
}

#[tokio::test]
#[serial]
async fn runs_that_were_asked_for_start_in_the_order_asked() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-run-order");
    let ctx = sandbox.context(&boot.app_context, "cat");
    // The task's own prompt is blank, so `cat` gets a run's own prompt and prints it back.
    let params = agent_tasks::Params {
        name: "ad hoc".to_string(),
        schedule: "".into(),
        ..task_params(&sandbox.repo(), "")
    };
    let ad_hoc = task(&ctx, &params).await;
    let statuses = || async {
        let mut all = agent_task_runs::Model::recent(&ctx.db, 10).await.unwrap();
        all.reverse();
        let status = |run: agent_task_runs::Model| (run.prompt, run.status, run.output);
        all.into_iter().map(status).collect::<Vec<_>>()
    };
    let state = |prompt: &str, status: &str, output: &str| {
        (prompt.to_string(), status.to_string(), output.to_string())
    };

    // Three are asked for, one after the other. The last one's form went twice.
    let first = ask(&ctx.db, &ad_hoc, "Fix the flaky test.").await;
    let wrong = ask(&ctx.db, &ad_hoc, "Delete the tests.").await;
    let last = ask(&ctx.db, &ad_hoc, "Update the changelog.").await;
    assert_eq!(
        ask(&ctx.db, &ad_hoc, "Update the changelog.").await.id,
        last.id
    );
    assert!(first.id < wrong.id && wrong.id < last.id);
    // The second one was a mistake: it's taken back while it waits.
    assert!(agent_task_runs::Model::remove(&ctx.db, wrong.id)
        .await
        .unwrap());

    // Each tick starts the one that has waited the longest, and the others wait.
    tick(&ctx).await;
    assert_eq!(
        statuses().await,
        [
            state("Fix the flaky test.", "done", "Fix the flaky test."),
            state("Update the changelog.", "queued", ""),
        ]
    );
    tick(&ctx).await;
    assert_eq!(
        statuses().await,
        [
            state("Fix the flaky test.", "done", "Fix the flaky test."),
            state("Update the changelog.", "done", "Update the changelog."),
        ]
    );
    // That's all: the one that was removed never starts.
    tick(&ctx).await;
    assert_eq!(statuses().await.len(), 2);
    assert!(errors(&ctx).await.is_empty());
}

/// An agent that keeps what it got, and says where it works.
const WHERE: &str = r#"
cat > got
echo "I work in $(pwd)."
"#;

#[tokio::test]
#[serial]
async fn a_run_that_was_asked_by_a_path_from_the_repos_dir_starts_in_that_clone() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-run-repos-dir");
    sandbox.tool("agent", WHERE);
    let ctx = sandbox.context(&boot.app_context, "agent");
    // The clones are in a repos dir of their own, and m8r has each repo by its path from it.
    let clones = sandbox.another_repo("clones");
    let moved = record::Model::keep_repos_in(&ctx.db, &clones.to_string_lossy()).await;
    moved.unwrap().unwrap();
    for path in ["o/r", "o/s"] {
        sandbox.another_repo(&format!("clones/{path}"));
        let params = repos::Params {
            path: path.to_string(),
            url: String::new(),
        };
        let made = repos::Model::create(&ctx.db, &sandbox.shell(), &params).await;
        assert_eq!(made.unwrap().unwrap().path, path);
    }
    let params = agent_tasks::Params {
        name: "ad hoc".to_string(),
        repos: "o/r\no/s".into(),
        schedule: "".into(),
        agent_id: support::agent_that_runs(&ctx.db, "agent").await.id,
        prompt: "The task's prompt, in {{ repo }}.".to_string(),
        ..agent_tasks::Params::default()
    };
    let (ad_hoc, _) = agent_tasks::Model::create(&ctx.db, &params)
        .await
        .unwrap()
        .unwrap();

    // Someone asks for a run in one of the two, by that path.
    let asked = agent_task_runs::Params {
        prompt: "Say hello.".to_string(),
        repos: Some("o/r".into()),
    };
    let queued = agent_tasks::Model::run(&ctx.db, ad_hoc.id, &asked).await;
    let queued = queued.unwrap().unwrap();
    assert_eq!(queued.len(), 1);
    tick(&ctx).await;

    // The run worked in that repo's clone, with the task's prompt and its own.
    let run = agent_task_runs::Model::find(&ctx.db, queued[0].id)
        .await
        .unwrap();
    assert_eq!(run.status, "done", "{}", run.error);
    let clone = fs::canonicalize(clones.join("o/r")).unwrap();
    assert_eq!(run.output, format!("I work in {}.\n", clone.display()));
    assert_eq!(run.repo, "o/r");
    assert_eq!(run.input, "The task's prompt, in o/r.\n\nSay hello.");
    assert_eq!(fs::read_to_string(clone.join("got")).unwrap(), run.input);
    // Nothing ran in the other repo.
    assert!(!clones.join("o/s/got").exists());
    assert_eq!(
        agent_task_runs::Entity::find()
            .count(&ctx.db)
            .await
            .unwrap(),
        1
    );
    assert!(errors(&ctx).await.is_empty());
}

#[tokio::test]
#[serial]
async fn a_tick_asks_the_forges_about_the_git_items() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-git_items");
    let ctx = sandbox.context(&boot.app_context, "cat");
    for url in [
        "https://github.com/o/r/issues/1",
        "https://github.com/o/r/issues/2",
    ] {
        watch(&ctx, url).await;
    }
    let listed = |ctx: AppContext| async move {
        let all = git_items::Filter::default();
        let listed = git_items::Model::list(&ctx.db, all).await.unwrap();
        listed.into_iter().map(|(item, _)| item).collect::<Vec<_>>()
    };

    // gh isn't installed: an error, and the items wait.
    tick(&ctx).await;
    assert!(errors(&ctx).await.contains(&"gh".to_string()));
    assert_eq!(listed(ctx.clone()).await.len(), 2);

    // It shows up: the open issue gets its title, and the closed one leaves the git items.
    sandbox.tool("gh", GH);
    tick(&ctx).await;
    assert!(!errors(&ctx).await.contains(&"gh".to_string()));
    let left = listed(ctx.clone()).await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].title, "An open one");
}

#[tokio::test]
#[serial]
async fn a_tick_says_when_a_run_could_not_reach_the_api() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-pages");
    let up = sandbox.context(&boot.app_context, "cat");
    // Nothing listens where the pages should be.
    let mut down = up.clone();
    down.config.server.port = sandbox.closed_port().into();

    tick(&down).await;
    let said = errors::Model::open(&down.db).await.unwrap();
    let said: Vec<_> = said.iter().filter(|error| error.subject == "API").collect();
    assert_eq!(said.len(), 1);
    assert!(
        said[0].message.starts_with(&format!(
            "A run can't reach m8r's API at http://127.0.0.1:{}, so its agent can't change \
             the git items:",
            down.config.server.port
        )),
        "{}",
        said[0].message
    );

    // They answer again, and the next tick sees it.
    tick(&up).await;
    assert!(!errors(&up).await.contains(&"API".to_string()));
}

#[tokio::test]
#[serial]
async fn a_run_reaches_pages_that_listen_on_every_address() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-every-address");
    // As in m8r's container, where the pages listen for the host's proxy too.
    let mut ctx = sandbox.context(&boot.app_context, r#"echo "$M8R_URL""#);
    ctx.config.server.binding = "0.0.0.0".to_string();
    let run = queue(&ctx, &sandbox, "").await;

    tick(&ctx).await;

    // The run gets an address that it can connect to, and the tick finds the pages there.
    let run = agent_task_runs::Model::find(&ctx.db, run.id).await.unwrap();
    assert_eq!(run.status, "done", "{}", run.error);
    assert_eq!(
        run.output,
        format!("http://127.0.0.1:{}\n", ctx.config.server.port)
    );
    assert!(!errors(&ctx).await.contains(&"API".to_string()));
}

#[tokio::test]
#[serial]
async fn the_pages_say_when_the_scheduler_does_not_tick() {
    use loco_rs::controller::views::engines::TeraView;
    use m8r::views;

    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-heartbeat");
    let ctx = sandbox.context(&boot.app_context, "cat");
    let engine = TeraView::build().unwrap();
    let page = |ctx: AppContext, engine: TeraView| async move {
        let caller = m8r::initializers::access::Caller::Holder {
            run_id: None,
            agent: false,
            name: "session".to_string(),
            scope: "all".to_string(),
        };
        let res = views::page(
            &engine,
            &ctx,
            &caller,
            "agents/index.html",
            "agents",
            serde_json::json!({ "agents": [] }),
        )
        .await
        .unwrap();
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(body.to_vec()).unwrap()
    };

    let before = page(ctx.clone(), engine.clone()).await;
    assert!(
        before.contains("<strong>scheduler:</strong> The scheduler isn&#39;t running"),
        "{before}"
    );
    assert!(before.contains("no tick yet"), "{before}");

    // A tick clears the error that the page raised.
    assert!(errors(&ctx).await.contains(&"scheduler".to_string()));
    tick(&ctx).await;
    assert!(!errors(&ctx).await.contains(&"scheduler".to_string()));
    let after = page(ctx.clone(), engine).await;
    assert!(!after.contains("<strong>scheduler:</strong>"), "{after}");
}

#[tokio::test]
#[serial]
async fn one_run_at_a_time() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-lock");
    let ctx = sandbox.context(&boot.app_context, "cat");
    let settings = Settings::from_context(&ctx).unwrap();
    fs::create_dir_all(&settings.data).unwrap();

    // Another tick has a run in progress: it holds the lock, and its run is marked running.
    let other = File::create(settings.lock_file()).unwrap();
    other.lock().unwrap();
    let in_progress = queue(&ctx, &sandbox, "Develop.").await;
    let in_progress = start(&ctx.db, in_progress, "p").await;
    let waiting = queue(&ctx, &sandbox, "Triage.").await;

    tick(&ctx).await;
    assert_eq!(
        agent_task_runs::Model::find(&ctx.db, waiting.id)
            .await
            .unwrap()
            .status,
        "queued"
    );
    assert_eq!(
        agent_task_runs::Model::find(&ctx.db, in_progress.id)
            .await
            .unwrap()
            .status,
        "running"
    );

    // That tick dies, and the lock goes with it. The next tick fails its run, and moves on.
    drop(other);
    tick(&ctx).await;
    let cut_off = agent_task_runs::Model::find(&ctx.db, in_progress.id)
        .await
        .unwrap();
    assert_eq!(cut_off.status, "failed");
    assert_eq!(cut_off.error, "m8r stopped while the run was in progress");
    assert_eq!(
        agent_task_runs::Model::find(&ctx.db, waiting.id)
            .await
            .unwrap()
            .status,
        "done"
    );
}

/// A command that waits for company. It leaves its mark beside the clones, and ends well once
/// `$1` clones have left theirs. Alone, it gives up.
const MEET: &str = r#"
marks="$(dirname "$(pwd)")/marks"
mkdir -p "$marks"
touch "$marks/$(basename "$(pwd)")"
tries=0
until [ "$(ls "$marks" | wc -l)" -ge "$1" ]; do
  tries=$((tries + 1))
  [ "$tries" -gt 100 ] && { echo "alone in $(basename "$(pwd)")"; exit 1; }
  sleep 0.1
done
echo "met in $(basename "$(pwd)")"
"#;

#[tokio::test]
#[serial]
async fn a_tasks_runs_start_together_one_in_each_of_its_repos() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-together");
    sandbox.tool("meet", MEET);
    let ctx = sandbox.context(&boot.app_context, "cat");
    let clones = [
        sandbox.repo(),
        sandbox.another_repo("second"),
        sandbox.another_repo("third"),
    ];
    let repos: Vec<_> = clones.iter().map(|clone| clone.to_string_lossy()).collect();
    let params = agent_tasks::Params {
        repos: repos.join("\n").as_str().into(),
        agent_id: support::agent_that_runs(&ctx.db, "meet 3").await.id,
        ..task_params(&clones[0], "")
    };
    let everywhere = task(&ctx, &params).await;
    let queued = queue_all(&ctx.db, &everywhere).await;
    assert_eq!(queued.len(), 3);
    let elsewhere = sandbox.another_repo("elsewhere");
    let later = support::queue(&ctx.db, "later", &elsewhere.to_string_lossy(), "cat").await;

    tick(&ctx).await;

    // Each command ended well, and it could only because the others ran at the same time.
    for (run, repo) in queued.iter().zip(&repos) {
        let run = agent_task_runs::Model::find(&ctx.db, run.id).await.unwrap();
        assert_eq!(run.status, "done", "{} {}", run.error, run.output);
        assert_eq!(&run.repo, repo);
        let clone = std::path::Path::new(&run.repo).file_name().unwrap();
        assert_eq!(run.output, format!("met in {}\n", clone.to_string_lossy()));
    }
    // The tasks take turns: another one's run waits for the next tick.
    assert_eq!(
        agent_task_runs::Model::find(&ctx.db, later.id)
            .await
            .unwrap()
            .status,
        "queued"
    );
    assert!(errors(&ctx).await.is_empty());
}

/// A command that fails in a clone that holds a file named `broken`.
const PICKY: &str = r#"
[ -e broken ] && { echo "broken here"; exit 3; }
echo "fine here"
"#;

#[tokio::test]
#[serial]
async fn each_of_a_tasks_repos_has_an_error_of_its_own() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-repo-errors");
    sandbox.tool("picky", PICKY);
    let ctx = sandbox.context(&boot.app_context, "cat");
    let (good, bad) = (sandbox.repo(), sandbox.another_repo("second"));
    fs::write(bad.join("broken"), "").unwrap();
    let params = agent_tasks::Params {
        repos: format!("{}\n{}", good.display(), bad.display())
            .as_str()
            .into(),
        agent_id: support::agent_that_runs(&ctx.db, "picky").await.id,
        ..task_params(&good, "")
    };
    let both = task(&ctx, &params).await;
    let statuses = |ctx: AppContext, runs: Vec<agent_task_runs::Model>| async move {
        let mut statuses = Vec::new();
        for run in runs {
            let run = agent_task_runs::Model::find(&ctx.db, run.id).await.unwrap();
            statuses.push(run.status);
        }
        statuses
    };

    // In one tick, the run in one clone goes well and the run in the other fails. The one
    // that went well doesn't clear the other's error.
    let queued = queue_all(&ctx.db, &both).await;
    tick(&ctx).await;
    assert_eq!(
        statuses(ctx.clone(), queued.clone()).await,
        ["done", "failed"]
    );
    let open = errors::Model::open(&ctx.db).await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(
        open[0].subject,
        format!("task {} in {}", both.id, bad.display())
    );
    assert_eq!(open[0].agent_task_run_id, Some(queued[1].id));
    assert_eq!(
        open[0].message,
        format!(
            "Run {} (triage) failed: the command exited with status 3",
            queued[1].id
        )
    );

    // That clone is put right, and its next run clears its error.
    fs::remove_file(bad.join("broken")).unwrap();
    let queued = queue_all(&ctx.db, &both).await;
    tick(&ctx).await;
    assert_eq!(statuses(ctx.clone(), queued).await, ["done", "done"]);
    assert!(errors(&ctx).await.is_empty());
}

#[tokio::test]
#[serial]
async fn each_run_gets_the_items_of_its_own_repo() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-repo-items");
    let ctx = sandbox.context(&boot.app_context, "cat");
    let (one, two) = (sandbox.repo(), sandbox.another_repo("second"));
    repo(&ctx, &one, "https://github.com/o/r").await;
    repo(&ctx, &two, "https://git.example.com/g/p").await;
    // One pending review and two done items in the first repo. One in the second repo.
    for (url, priority, action) in [
        ("https://github.com/o/r/issues/1", "medium", ""),
        ("https://github.com/o/r/pull/2", "medium", "review"),
        ("https://github.com/o/r/issues/3", "high", ""),
        (
            "https://git.example.com/g/p/-/merge_requests/4",
            "medium",
            "",
        ),
    ] {
        let params = git_items::Params {
            url: url.to_string(),
            changes: git_items::Changes {
                priority: Some(priority.to_string()),
                action: Some(action.to_string()),
                ..git_items::Changes::default()
            },
        };
        let listed = git_items::Model::create(&ctx.db, &params).await;
        listed.unwrap().unwrap();
    }
    // Only reviews go to this task, even when a repo has no matches.
    let params = agent_tasks::Params {
        name: "review".to_string(),
        category: "pull/merge requests".to_string(),
        action: "review".to_string(),
        max_items: 2,
        repos: format!("{}\n{}", one.display(), two.display())
            .as_str()
            .into(),
        ..task_params(
            &one,
            "{{ repo_url }}\n{{ action }}, {{ max_items }} at most:\n{{ git_items }}",
        )
    };
    let both = task(&ctx, &params).await;
    let queued = queue_all(&ctx.db, &both).await;

    tick(&ctx).await;

    let in_one = agent_task_runs::Model::find(&ctx.db, queued[0].id)
        .await
        .unwrap();
    assert_eq!(
        in_one.output,
        "https://github.com/o/r\nreview, 2 at most:\n\
         - item 2 (medium, review): https://github.com/o/r/pull/2"
    );
    let in_two = agent_task_runs::Model::find(&ctx.db, queued[1].id)
        .await
        .unwrap();
    assert_eq!(
        in_two.output,
        "https://git.example.com/g/p\nreview, 2 at most:\n(nothing)"
    );
}

#[tokio::test]
#[serial]
async fn a_tick_says_when_a_repos_clone_is_not_there() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-repos");
    let ctx = sandbox.context(&boot.app_context, "cat");
    let gone = sandbox.path("gone");
    let lost = repo(&ctx, &gone, "").await;
    repo(&ctx, &sandbox.repo(), "").await;

    tick(&ctx).await;
    let subject = format!("repo {}", lost.path);
    assert!(errors(&ctx).await.contains(&subject));

    // The clone comes, and the next tick sees it.
    fs::create_dir_all(&gone).unwrap();
    tick(&ctx).await;
    assert!(!errors(&ctx).await.iter().any(|it| it.starts_with("repo ")));
}

#[tokio::test]
#[serial]
async fn a_tick_drops_the_sessions_and_the_sign_in_codes_that_are_over() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("tick-sessions");
    let ctx = sandbox.context(&boot.app_context, "cat");
    let secret = &ctx.config.get_jwt_config().unwrap().secret;
    let past = chrono::Utc::now() - chrono::Duration::seconds(1);

    // A session that's live and one whose end has come.
    let (_, live) = sessions::Model::start(&ctx.db, None).await.unwrap();
    let (_, over) = sessions::Model::start(&ctx.db, None).await.unwrap();
    let mut over = over.into_active_model();
    over.expires_at = Set(past.into());
    over.update(&ctx.db).await.unwrap();
    // A code that works and one whose time is over.
    for _ in 0..2 {
        let made = sign_in_codes::Model::create(&ctx.db, secret, None).await;
        made.unwrap();
    }
    let codes = sign_in_codes::Entity::find().all(&ctx.db).await.unwrap();
    let mut old = codes[0].clone().into_active_model();
    old.expires_at = Set(past.into());
    old.update(&ctx.db).await.unwrap();

    tick(&ctx).await;

    let left = sessions::Entity::find().all(&ctx.db).await.unwrap();
    assert_eq!(left, [live]);
    let left = sign_in_codes::Entity::find().all(&ctx.db).await.unwrap();
    assert_eq!(left, [codes[1].clone()]);
}
