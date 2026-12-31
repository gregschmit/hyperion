use loco_rs::prelude::*;
use m8r::{
    app::App,
    models::{
        agent_task_repos,
        agent_task_runs::{self, Status},
        agent_tasks, repos,
    },
};
use serial_test::serial;

use crate::support::{
    agent_that_runs, ask, line_of, queue, queue_all, queue_one, start, unchecked,
};

#[tokio::test]
#[serial]
async fn the_queue_holds_one_waiting_run_for_a_task() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;

    let first = queue(db, "triage", "/a", "cat").await;
    assert_eq!(first.status, "queued");
    assert_eq!(
        (
            first.name.as_str(),
            first.repo.as_str(),
            first.command.as_str()
        ),
        ("triage", "/a", line_of("cat").as_str())
    );
    let (task, _) = agent_tasks::Model::find(db, first.agent_task_id)
        .await
        .unwrap();
    // The same again waits behind nothing: it's already waiting, and that's the answer.
    let again = queue_one(db, &task).await;
    assert_eq!(again.id, first.id);
    // It knows its repo, and keeps the path of the repo's clone.
    let repo = repos::Model::at(db, "/a").await.unwrap().unwrap();
    assert_eq!(first.repo_id, Some(repo.id));
    // Another task is another run, in the same repo too.
    let other = queue(db, "review", "/a", "cat").await;
    assert_ne!(other.id, first.id);
    assert_eq!(other.repo_id, Some(repo.id));

    // The oldest goes first. Once it has started, its task can queue again.
    let next = agent_task_runs::Model::next(db).await.unwrap().unwrap();
    assert_eq!(next.id, first.id);
    let running = start(db, next, "the input").await;
    assert_eq!(running.status, "running");
    assert_eq!(running.input, "the input");
    assert!(running.started_at.is_some());
    assert!(agent_task_runs::Model::is_running(db, running.id)
        .await
        .unwrap());
    let later = queue_one(db, &task).await;
    assert_ne!(later.id, first.id);
    assert_eq!(
        agent_task_runs::Model::next(db).await.unwrap().unwrap().id,
        other.id
    );
}

#[tokio::test]
#[serial]
async fn a_task_queues_a_run_for_each_of_its_repos_and_they_start_together() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let ids = |runs: &[agent_task_runs::Model]| runs.iter().map(|run| run.id).collect::<Vec<_>>();

    let before = queue(db, "review", "/elsewhere", "cat").await;
    let task = unchecked(db, "triage", "/a\n/b\n/c", "cat").await;
    let queued = queue_all(db, &task).await;
    let repos: Vec<_> = queued.iter().map(|run| run.repo.as_str()).collect();
    assert_eq!(repos, ["/a", "/b", "/c"]);
    assert!(queued.iter().all(|run| {
        (run.agent_task_id, run.status.as_str(), run.command.as_str())
            == (task.id, "queued", line_of("cat").as_str())
    }));
    let after = queue(db, "develop", "/a", "cat").await;
    // Queued again, they're the same runs: one waits in each repo.
    let again = queue_all(db, &task).await;
    assert_eq!(ids(&again), ids(&queued));

    // The tasks take turns, the one that has waited the longest first. A task's runs
    // go together.
    assert_eq!(
        ids(&agent_task_runs::Model::next_batch(db).await.unwrap()),
        [before.id]
    );
    start(db, before, "p").await;
    let batch = agent_task_runs::Model::next_batch(db).await.unwrap();
    assert_eq!(ids(&batch), ids(&queued));

    // One of them has started. The task queues again: a new run where none waits.
    let mut batch = batch;
    let started = start(db, batch.remove(1), "p").await;
    assert_eq!(started.repo, "/b");
    let next = queue_all(db, &task).await;
    assert_eq!((next[0].id, next[2].id), (queued[0].id, queued[2].id));
    assert!(next[1].id > after.id);
    // That one starts with the rest of its task's, though it was queued after another
    // task's run.
    assert_eq!(
        ids(&agent_task_runs::Model::next_batch(db).await.unwrap()),
        [queued[0].id, queued[2].id, next[1].id]
    );

    // A task with a run in progress stays until the run is over.
    let refused = agent_tasks::Model::remove(db, task.id).await.unwrap();
    assert_eq!(
        refused.unwrap_err(),
        "A run of \"triage\" is in progress. Remove the task when the run is over."
    );
    let over = started.clone().into_active_model().finished(
        db,
        agent_task_runs::Status::Done,
        String::new(),
        String::new(),
    );
    over.await.unwrap();

    // A task that's removed takes its runs with it: the ones that wait, and its history. So
    // the next in line is another task's.
    agent_tasks::Model::remove(db, task.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ids(&agent_task_runs::Model::next_batch(db).await.unwrap()),
        [after.id]
    );
    let gone = agent_task_runs::Model::find(db, started.id).await;
    assert!(matches!(gone, Err(ModelError::EntityNotFound)));
}

#[tokio::test]
#[serial]
async fn a_run_takes_its_task_its_agent_and_its_repo_as_they_are_when_the_run_starts() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let run = queue(db, "triage", "/a", "cat").await;

    // The task changes while its run waits, it gets another agent, and the repo's clone
    // moves.
    let (task, repos) = agent_tasks::Model::find(db, run.agent_task_id)
        .await
        .unwrap();
    let mut task = task.into_active_model();
    task.name = Set("mornings".to_string());
    task.agent_id = Set(agent_that_runs(db, "cat -n").await.id);
    task.update(db).await.unwrap();
    let mut repo = repos[0].clone().into_active_model();
    repo.path = Set("/moved".to_string());
    repo.update(db).await.unwrap();

    let run = start(db, run, "p").await;
    assert_eq!(
        (run.name.as_str(), run.command.as_str(), run.repo.as_str()),
        ("mornings", line_of("cat -n").as_str(), "/moved")
    );

    // The history outlives the repo, which the task leaves first.
    agent_task_repos::Entity::delete_many()
        .filter(agent_task_repos::Column::AgentTaskId.eq(run.agent_task_id))
        .exec(db)
        .await
        .unwrap();
    let repo = repos::Model::find(db, run.repo_id.unwrap()).await.unwrap();
    repo.removed(db).await.unwrap().unwrap();
    let kept = agent_task_runs::Model::find(db, run.id).await.unwrap();
    assert_eq!(kept.repo_id, None);
    assert_eq!(
        (
            kept.name.as_str(),
            kept.command.as_str(),
            kept.repo.as_str(),
            kept.input.as_str()
        ),
        ("mornings", line_of("cat -n").as_str(), "/moved", "p")
    );

    // It goes with its task, once it's over.
    let over = kept.into_active_model().finished(
        db,
        agent_task_runs::Status::Failed,
        String::new(),
        "m8r stopped while the run was in progress".to_string(),
    );
    over.await.unwrap();
    agent_tasks::Model::remove(db, run.agent_task_id)
        .await
        .unwrap()
        .unwrap();
    let gone = agent_task_runs::Model::find(db, run.id).await;
    assert!(matches!(gone, Err(ModelError::EntityNotFound)));
}

#[tokio::test]
#[serial]
async fn a_run_that_was_cut_off_fails() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let run = queue(db, "develop", "/a", "cat").await;
    let run = start(db, run, "p").await;
    let waiting = queue(db, "review", "/a", "cat").await;

    agent_task_runs::Model::fail_running(db, "m8r stopped")
        .await
        .unwrap();

    let run = agent_task_runs::Model::find(db, run.id).await.unwrap();
    assert_eq!(run.status, Status::Failed.as_str());
    assert_eq!(run.error, "m8r stopped");
    assert!(run.finished_at.is_some());
    assert!(!agent_task_runs::Model::is_running(db, run.id)
        .await
        .unwrap());
    assert_eq!(
        agent_task_runs::Model::find(db, waiting.id)
            .await
            .unwrap()
            .status,
        "queued"
    );
}

#[tokio::test]
#[serial]
async fn a_run_has_a_prompt_of_its_own_or_none() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let task = unchecked(db, "ad hoc", "/a", "cat").await;
    let next = || async move {
        let batch = agent_task_runs::Model::next_batch(db).await.unwrap();
        batch.into_iter().map(|run| run.id).collect::<Vec<_>>()
    };

    // A time's run has none, and neither has a "Run" with nothing typed. One of them waits.
    let blank = queue_one(db, &task).await;
    assert_eq!(blank.prompt, "");
    assert_eq!(ask(db, &task, "").await.id, blank.id);
    assert_eq!(ask(db, &task, " \n\t").await.id, blank.id);

    // A prompt makes a run of its own, behind the one that waits. The run keeps it as typed,
    // without the blank lines before it and the space after it. Its input comes when it
    // starts.
    let first = ask(db, &task, " \r\n\nFix the flaky test.\n\nThe one in CI.\n").await;
    assert_ne!(first.id, blank.id);
    assert_eq!(first.prompt, "Fix the flaky test.\n\nThe one in CI.");
    assert_eq!(
        (
            first.status.as_str(),
            first.input.as_str(),
            first.agent_task_id
        ),
        ("queued", "", task.id)
    );
    // The same prompt again, while that run waits, is that run: a form that went twice. A
    // space at its end, which a phone's keyboard adds, makes no other prompt of it.
    let again = ask(db, &task, "Fix the flaky test.\n\nThe one in CI.").await;
    assert_eq!(again.id, first.id);
    let again = ask(db, &task, "\nFix the flaky test.\n\nThe one in CI.  ").await;
    assert_eq!(again.id, first.id);
    // Another prompt is another run, however little differs.
    let second = ask(db, &task, "Fix the flaky test.\n\nThe one in ci.").await;
    assert!(second.id > first.id);
    // A time's run isn't one of them: it's the one with no prompt, which waits already.
    assert_eq!(queue_one(db, &task).await.id, blank.id);
    // Another task's run with that prompt is its own.
    let other = unchecked(db, "investigate", "/a", "cat").await;
    let elsewhere = ask(db, &other, "Fix the flaky test.\n\nThe one in CI.").await;
    assert!(elsewhere.id > second.id);

    // They start in the order asked, one at a time: a clone holds one run of a task.
    assert_eq!(next().await, [blank.id]);
    start(db, blank, "p").await;
    assert_eq!(next().await, [first.id]);
    let started = start(db, first, "p").await;
    // What a run asked for stays with it.
    assert_eq!(
        (started.prompt.as_str(), started.input.as_str()),
        ("Fix the flaky test.\n\nThe one in CI.", "p")
    );
    assert_eq!(next().await, [second.id]);

    // Once a run has started, its prompt can be asked again: that's a new run, at the end.
    let later = ask(db, &task, "Fix the flaky test.\n\nThe one in CI.").await;
    assert!(later.id > elsewhere.id);
    start(db, second, "p").await;
    // The tasks take turns: the other one's run has waited longer than that one.
    assert_eq!(next().await, [elsewhere.id]);
    start(db, elsewhere, "p").await;
    assert_eq!(next().await, [later.id]);
}

#[tokio::test]
#[serial]
async fn a_runs_prompt_keeps_the_indent_of_its_first_line() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let task = unchecked(db, "ad hoc", "/a", "cat").await;

    // Code that someone pasted, and then a question about it.
    let pasted = "\n    if flaky {\r\n        retry();\r\n    }\r\nWhy does this retry? \n";
    let run = ask(db, &task, pasted).await;
    assert_eq!(
        run.prompt,
        "    if flaky {\r\n        retry();\r\n    }\r\nWhy does this retry?"
    );
    assert_eq!(ask(db, &task, pasted).await.id, run.id);
    // Without the indent, it's another prompt.
    let flat = "if flaky {\r\n        retry();\r\n    }\r\nWhy does this retry?";
    assert_ne!(ask(db, &task, flat).await.id, run.id);
}

#[tokio::test]
#[serial]
async fn a_repo_that_left_the_task_gets_no_run() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let task = unchecked(db, "ad hoc", "/a\n/b", "cat").await;
    // Someone reads the task's repos to queue its runs. Then the task leaves `/a`, before
    // the runs are queued.
    let read = task.repos(db).await.unwrap();
    assert_eq!(read.len(), 2);
    let left = agent_task_repos::Entity::delete_many()
        .filter(agent_task_repos::Column::AgentTaskId.eq(task.id))
        .filter(agent_task_repos::Column::RepoId.eq(read[0].id))
        .exec(db)
        .await
        .unwrap();
    assert_eq!((read[0].path.as_str(), left.rows_affected), ("/a", 1));

    let queued = agent_task_runs::Model::queue(db, &task, &read, "Deploy.")
        .await
        .unwrap();
    let places: Vec<_> = queued.iter().map(|run| run.repo.as_str()).collect();
    assert_eq!(places, ["/b"]);
    let only = agent_task_runs::Model::queue(db, &task, &read[..1], "Deploy.").await;
    assert!(only.unwrap().is_empty());
    assert_eq!(
        agent_task_runs::Model::unfinished(db).await.unwrap().len(),
        1
    );

    // The same when the task itself went.
    agent_tasks::Model::remove(db, task.id)
        .await
        .unwrap()
        .unwrap();
    let queued = agent_task_runs::Model::queue(db, &task, &read, "Deploy.").await;
    assert!(queued.unwrap().is_empty());
}

#[tokio::test]
#[serial]
async fn runs_with_prompts_of_their_own_start_in_order_in_each_repo() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let task = unchecked(db, "ad hoc", "/a\n/b", "cat").await;
    let ask = |prompt: &'static str, repos: Option<&'static str>| async move {
        let params = agent_task_runs::Params {
            prompt: prompt.to_string(),
            repos: repos.map(Into::into),
        };
        let queued = agent_tasks::Model::run(db, task.id, &params).await;
        queued.unwrap().unwrap()
    };
    let places = |runs: &[agent_task_runs::Model]| -> Vec<(String, String)> {
        let place = |run: &agent_task_runs::Model| (run.repo.clone(), run.prompt.clone());
        runs.iter().map(place).collect()
    };
    let pair = |repo: &str, prompt: &str| (repo.to_string(), prompt.to_string());

    // With no choice, a run in each of the task's repos. With one, only there.
    let everywhere = ask("Update the changelog.", None).await;
    assert_eq!(
        places(&everywhere),
        [
            pair("/a", "Update the changelog."),
            pair("/b", "Update the changelog.")
        ]
    );
    let in_b = ask("Tag the release.", Some("/b")).await;
    assert_eq!(places(&in_b), [pair("/b", "Tag the release.")]);
    // Asked again for both repos, the one that waits is itself, and the other repo gets its
    // own.
    let both = ask("Tag the release.", Some("/b\n/a")).await;
    assert_eq!(
        places(&both),
        [
            pair("/a", "Tag the release."),
            pair("/b", "Tag the release.")
        ]
    );
    assert_eq!(both[1].id, in_b[0].id);
    assert!(both[0].id > in_b[0].id);

    // The oldest in each repo start together. The ones behind them wait for the next tick.
    let batch = agent_task_runs::Model::next_batch(db).await.unwrap();
    assert_eq!(places(&batch), places(&everywhere));
    for run in batch {
        start(db, run, "p").await;
    }
    let batch = agent_task_runs::Model::next_batch(db).await.unwrap();
    assert_eq!(
        places(&batch),
        [
            pair("/b", "Tag the release."),
            pair("/a", "Tag the release.")
        ]
    );

    // A repo that isn't the task's, and no repo at all, are problems: nothing is queued.
    let waiting = agent_task_runs::Model::unfinished(db).await.unwrap().len();
    let problem = |repos: &'static str| async move {
        let params = agent_task_runs::Params {
            prompt: "Go.".to_string(),
            repos: Some(repos.into()),
        };
        let queued = agent_tasks::Model::run(db, task.id, &params).await;
        queued.unwrap().unwrap_err()
    };
    assert_eq!(
        problem("/a\n/elsewhere").await,
        "\"/elsewhere\" isn't one of the task's repos."
    );
    assert_eq!(problem(" \n").await, "Choose a repo to run in.");
    assert_eq!(
        agent_task_runs::Model::unfinished(db).await.unwrap().len(),
        waiting
    );
    // And there's no run without a task.
    let params = agent_task_runs::Params::default();
    let unknown = agent_tasks::Model::run(db, task.id + 1, &params).await;
    assert!(matches!(unknown, Err(ModelError::EntityNotFound)));
}

#[tokio::test]
#[serial]
async fn a_run_that_waits_can_be_removed_and_one_that_has_started_cannot() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let task = unchecked(db, "ad hoc", "/a", "cat").await;
    let wrong = ask(db, &task, "Delete the tests.").await;
    let right = ask(db, &task, "Delete the flaky test.").await;

    // The one that waits goes, and the one behind it is next.
    assert!(agent_task_runs::Model::remove(db, wrong.id).await.unwrap());
    assert!(matches!(
        agent_task_runs::Model::find(db, wrong.id).await,
        Err(ModelError::EntityNotFound)
    ));
    let next = agent_task_runs::Model::next(db).await.unwrap().unwrap();
    assert_eq!(next.id, right.id);
    // Gone is gone: there's no such run to remove again. A tick that had it ready to start
    // finds no row to start.
    assert!(matches!(
        agent_task_runs::Model::remove(db, wrong.id).await,
        Err(ModelError::EntityNotFound)
    ));
    let repo = repos::Model::at(db, "/a").await.unwrap().unwrap();
    let late = wrong.into_active_model();
    let late = late.started(db, &task, &repo, "cat", "p".to_string()).await;
    assert!(matches!(
        late,
        Err(ModelError::DbErr(DbErr::RecordNotUpdated))
    ));

    // One that has started stays, in progress and when it's over.
    let started = start(db, right, "p").await;
    assert!(!agent_task_runs::Model::remove(db, started.id)
        .await
        .unwrap());
    let over = started.into_active_model();
    let over = over
        .finished(db, Status::Done, "It's gone.".to_string(), String::new())
        .await
        .unwrap();
    assert!(!agent_task_runs::Model::remove(db, over.id).await.unwrap());
    let kept = agent_task_runs::Model::find(db, over.id).await.unwrap();
    assert_eq!(
        (
            kept.status.as_str(),
            kept.prompt.as_str(),
            kept.output.as_str()
        ),
        ("done", "Delete the flaky test.", "It's gone.")
    );
}

#[tokio::test]
#[serial]
async fn two_who_ask_at_the_same_moment_each_get_an_answer() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let db = &ctx.db;
    let task = unchecked(db, "ad hoc", "/a", "cat").await;
    let repos = task.repos(db).await.unwrap();
    // The pages have several connections, and each request asks on its own.
    let other = &loco_rs::db::connect(&ctx.config.database).await.unwrap();
    // The run that `prompt` gets on a connection.
    let ask = |db, prompt: String| {
        let (task, repos) = (&task, &repos);
        async move {
            let queued = agent_task_runs::Model::queue(db, task, repos, &prompt).await;
            queued.map(|runs| runs[0].id)
        }
    };

    for round in 0..10 {
        // The same prompt twice, as from a form that a phone sent twice: one run, for both.
        let typed = format!("Fix the flaky test, try {round}.");
        let (one, two) = tokio::join!(ask(db, typed.clone()), ask(other, typed));
        assert_eq!(one.unwrap(), two.unwrap(), "{round}");
        // Two prompts: two runs, and neither is lost.
        let (first, second) = (format!("First, {round}."), format!("Second, {round}."));
        let (one, two) = tokio::join!(ask(db, first), ask(other, second));
        assert_ne!(one.unwrap(), two.unwrap(), "{round}");
    }
    assert_eq!(
        agent_task_runs::Model::unfinished(db).await.unwrap().len(),
        30
    );
}
