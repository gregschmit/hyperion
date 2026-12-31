use std::path::Path;

use jiff::{civil::date, Zoned};
use loco_rs::prelude::*;
use m8r::{
    app::App,
    models::{
        agent_task_runs::{self, Status},
        agent_tasks::{self, parse, Changes, Items, Params},
        errors,
        git_items::Category,
    },
    prompts,
};
use serial_test::serial;

use crate::support::{self, queue_all, start, watch, ISSUES, REQUESTS};

fn params(name: &str, repo: &str, schedule: &str) -> Params {
    Params {
        name: name.to_string(),
        repos: repo.into(),
        schedule: schedule.into(),
        ..Params::default()
    }
}

fn here() -> String {
    std::env::current_dir()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

/// The clone that the tests run in, as one of m8r's repos, and its path.
async fn repo_here(db: &DatabaseConnection) -> String {
    support::repo(db, &here(), "").await.path
}

/// How m8r reads `text`, in hron's own words.
fn read(text: &str) -> String {
    parse(text).unwrap().to_string()
}

/// A time on a server in Chicago. 2026-11-16 is a Monday.
fn chicago(day: i8, hour: i8, minute: i8, second: i8) -> Zoned {
    date(2026, 11, day)
        .at(hour, minute, second, 0)
        .in_tz("America/Chicago")
        .unwrap()
}

#[test]
fn a_task_says_when_in_words() {
    assert_eq!(read("every weekday at 6:00"), "every weekday at 06:00");
    assert_eq!(
        read("  Every Monday, Thursday at 9:00, 15:00 "),
        "every monday, thursday at 09:00, 15:00"
    );
    assert_eq!(
        read("every 30 min from 09:00 to 17:00 on weekdays"),
        "every 30 min from 09:00 to 17:00 on weekday"
    );
    assert_eq!(
        read("every day at 09:00 in america/new_york"),
        "every day at 09:00 in America/New_York"
    );
}

#[test]
fn an_interval_with_no_window_means_the_whole_day() {
    assert_eq!(read("every 12 hours"), "every 12 hours from 00:00 to 23:59");
    assert_eq!(read("Every hour"), "every 1 hour from 00:00 to 23:59");
    assert_eq!(
        read("every 15 minutes on weekdays"),
        "every 15 min from 00:00 to 23:59 on weekday"
    );
    // A window that's there stays, and so does what isn't an interval.
    assert_eq!(
        read("every 2 hours from 08:00 to 18:00"),
        "every 2 hours from 08:00 to 18:00"
    );
    assert_eq!(read("every 2 days at 9:00"), "every 2 days at 09:00");
}

#[test]
fn a_cron_expression_is_put_in_words() {
    assert_eq!(read("0 6 * * 1-5"), "every weekday at 06:00");
    assert_eq!(read(" */15  * * * * "), "every 15 min from 00:00 to 23:59");
    assert_eq!(read("30 13 * * *"), "every day at 13:30");

    // Not Loco's own form, with seconds first.
    let problem = parse("0 0 6 * * 1-5").unwrap_err();
    assert_eq!(
        problem,
        "m8r can't use that cron expression: expected 5 cron fields, got 6."
    );
    assert!(parse("61 6 * * *").is_err());
}

#[test]
fn a_time_that_m8r_cannot_read_says_where_it_went_wrong() {
    let problem = parse("every day at 6am").unwrap_err();
    assert_eq!(
        problem,
        "error: unknown keyword 'am'\n  every day at 6am\n                ^^"
    );
    for text in ["", "whenever", "every", "at six"] {
        assert!(parse(text).is_err(), "{text}");
    }
}

#[tokio::test]
#[serial]
async fn a_task_names_a_repo_by_its_clones_path_however_it_is_written() {
    let boot = boot_test::<App>().await.unwrap();
    // A task that names no agent gets the default one.
    support::agent(&boot.app_context.db).await;
    let db = &boot.app_context.db;
    // A clone that's there, written from the home directory.
    let home = std::env::home_dir().unwrap();
    let Ok(inside) = std::env::current_dir()
        .unwrap()
        .strip_prefix(&home)
        .map(Path::to_path_buf)
    else {
        // The tests don't run under the home directory here, so there's no such clone.
        return;
    };
    let repo = support::repo(db, &format!("~/{}", inside.display()), "").await;

    // The task names it by its full path, and it's that repo.
    let made =
        agent_tasks::Model::create(db, &params("triage", &here(), "every day at 9:00")).await;
    let (task, repos) = made.unwrap().unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0].id, repo.id);
    assert_eq!(task.repos(db).await.unwrap()[0].path, repo.path);
}

#[tokio::test]
#[serial]
async fn a_new_task_starts_with_the_default_agent_and_the_git_items_in_its_prompt() {
    let boot = boot_test::<App>().await.unwrap();
    let agent = support::agent(&boot.app_context.db).await;
    let starter = Params::starter(Some(&agent));
    assert_eq!(starter.name, "");
    assert_eq!(starter.agent_id, agent.id);
    // m8r's own part is in the agent's prompt, so the task's has only the items.
    assert_eq!(starter.prompt, prompts::STARTER);
    assert!(!starter.prompt.contains("m8r_prompt"));
    // With no agent yet, the form has none to choose.
    assert_eq!(Params::starter(None).agent_id, 0);
    // Its prompt names the git items, so it starts with every item, and with no cutoff.
    assert_eq!((starter.category.as_str(), starter.max_items), ("all", 0));
}

#[test]
fn a_task_takes_all_items_a_categorys_or_none() {
    assert_eq!(
        Items::CHOICES.map(Items::as_str),
        ["", "all", "issues", "pull/merge requests"]
    );
    assert_eq!(Items::parse(" "), Some(Items::None));
    assert_eq!(Items::parse("all"), Some(Items::All));
    assert_eq!(
        Items::parse("pull/merge requests"),
        Some(Items::Of(Category::Requests))
    );
    assert_eq!(Items::parse("Issue"), None);
}

#[tokio::test]
#[serial]
async fn a_task_needs_a_name_a_repo_and_a_command() {
    let boot = boot_test::<App>().await.unwrap();
    // A task that names no agent gets the default one.
    let agent = support::agent(&boot.app_context.db).await;
    let db = &boot.app_context.db;
    let here = repo_here(db).await;
    let saved = |params: Params| async move {
        let made = agent_tasks::Model::create(db, &params).await;
        made.unwrap().map(|(task, _)| task)
    };

    assert!(saved(params("triage", &here, "0 6 * * 1-5")).await.is_ok());
    assert!(saved(params("nightly docs", &here, "every 12 hours"))
        .await
        .is_ok());

    // A name is what you call it, and it's the only one of that name.
    assert_eq!(
        saved(params(" ", &here, "0 6 * * 1-5")).await.unwrap_err(),
        "Give the task a name."
    );
    assert_eq!(
        saved(params(" triage ", &here, "0 6 * * 1-5"))
            .await
            .unwrap_err(),
        "There's already a task \"triage\"."
    );

    // A repo is one that m8r has.
    assert_eq!(
        saved(params("deploy", " ", "0 6 * * 1-5"))
            .await
            .unwrap_err(),
        "Say which repos the task runs in."
    );
    assert_eq!(
        saved(params("deploy", "/no/such/clone", "0 6 * * 1-5"))
            .await
            .unwrap_err(),
        "\"/no/such/clone\" isn't one of m8r's repos. Add it to the repos first."
    );
    // A clone that's there isn't a repo until you add it.
    let unknown = format!("{here}/src");
    assert!(saved(params("deploy", &unknown, "0 6 * * 1-5"))
        .await
        .unwrap_err()
        .ends_with("isn't one of m8r's repos. Add it to the repos first."));

    // A time is one that m8r can read. It needs none: see the task with no times, below.
    assert!(saved(params("deploy", &here, "at six")).await.is_err());
    let no_agent = Params {
        agent_id: agent.id + 1,
        ..params("deploy", &here, "0 6 * * 1-5")
    };
    assert_eq!(
        saved(no_agent).await.unwrap_err(),
        "Choose the task's agent."
    );

    // It takes every item of its repo, a category's, or none: then its runs get no items.
    // And it can take only the first ones.
    let review = |name: &str, category: &str, max_items: u32| Params {
        category: category.to_string(),
        max_items,
        ..params(name, &here, "every day at 9:00")
    };
    let task = saved(review("review", REQUESTS, 50)).await.unwrap();
    assert_eq!(task.items(), Items::Of(Category::Requests));
    assert_eq!((task.category.as_str(), task.max_items()), (REQUESTS, 50));
    let task = saved(review("everything", " all ", 0)).await.unwrap();
    assert_eq!((task.items(), task.max_items()), (Items::All, 0));
    let task = saved(review("nothing", " ", 0)).await.unwrap();
    assert_eq!(task.items(), Items::None);
    assert!(saved(review("epics", "Epic", 0))
        .await
        .unwrap_err()
        .starts_with("A task's category is all, issues or pull/merge requests"));

    // Its prompt compiles with what a run would get.
    let prompted = |name: &str, prompt: &str| Params {
        prompt: prompt.to_string(),
        ..params(name, &here, "every day at 9:00")
    };
    assert!(saved(prompted("starter", prompts::STARTER)).await.is_ok());
    assert!(saved(prompted("blank", "")).await.is_ok());
    let broken = saved(prompted("broken", "{{ items }}")).await.unwrap_err();
    assert!(
        broken.starts_with("The prompt doesn't compile."),
        "{broken}"
    );
    // A run may have a prompt of its own, or none. The task's prompt compiles both ways, or
    // it isn't saved: a run must not be the first to find out.
    assert!(saved(prompted("asked", "Do this: {{ run_prompt }}"))
        .await
        .is_ok());
    for (name, prompt) in [
        ("with one", "{% if run_prompt %}{{ items }}{% endif %}"),
        ("with none", "{% if not run_prompt %}{{ items }}{% endif %}"),
    ] {
        let broken = saved(prompted(name, prompt)).await.unwrap_err();
        assert!(
            broken.starts_with("The prompt doesn't compile."),
            "{broken}"
        );
    }
    let names: Vec<String> = agent_tasks::Model::list(db)
        .await
        .unwrap()
        .into_iter()
        .map(|(task, _)| task.name)
        .collect();
    // By name.
    assert_eq!(
        names,
        [
            "asked",
            "blank",
            "everything",
            "nightly docs",
            "nothing",
            "review",
            "starter",
            "triage"
        ]
    );
}

#[tokio::test]
#[serial]
async fn a_change_to_a_task_keeps_what_it_does_not_name() {
    let boot = boot_test::<App>().await.unwrap();
    // A task that names no agent gets the default one.
    let agent = support::agent(&boot.app_context.db).await;
    let ctx = &boot.app_context;
    let here = repo_here(&ctx.db).await;
    watch(ctx, "https://github.com/o/r/issues/1").await;
    let asked = Params {
        prompt: "{{ git_items }}".to_string(),
        max_items: 5,
        ..params("triage", &here, "every day at 9:00")
    };
    let (task, _) = agent_tasks::Model::create(&ctx.db, &asked)
        .await
        .unwrap()
        .unwrap();

    // A change keeps what it doesn't name.
    let moved = Changes {
        category: Some(ISSUES.to_string()),
        schedule: Some("0 7 * * *".into()),
        ..Changes::default()
    };
    let (changed, repos) = agent_tasks::Model::change(&ctx.db, task.id, moved)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(changed.category, ISSUES);
    assert_eq!(
        (
            changed.name.as_str(),
            changed.schedule.as_str(),
            changed.agent_id,
            changed.prompt.as_str(),
            changed.max_items(),
        ),
        (
            "triage",
            "every day at 07:00",
            agent.id,
            "{{ git_items }}",
            5
        )
    );
    assert_eq!(repos[0].path, here);
    // And blank takes the items away again. A new name is fine, and its own name is too.
    let every = Changes {
        name: Some("mornings".to_string()),
        category: Some(String::new()),
        max_items: Some(0),
        ..Changes::default()
    };
    let (changed, _) = agent_tasks::Model::change(&ctx.db, task.id, every)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (changed.name.as_str(), changed.items(), changed.max_items()),
        ("mornings", Items::None, 0)
    );
}

#[tokio::test]
#[serial]
async fn a_task_is_due_for_the_whole_minute_of_its_time_on_the_servers_clock() {
    let boot = boot_test::<App>().await.unwrap();
    // A task that names no agent gets the default one.
    support::agent(&boot.app_context.db).await;
    let here = repo_here(&boot.app_context.db).await;
    let asked = params("review", &here, "30  6 * * 1-5");
    let (task, _) = agent_tasks::Model::create(&boot.app_context.db, &asked)
        .await
        .unwrap()
        .unwrap();
    // Kept as hron writes it, so the page shows how m8r read it.
    assert_eq!(task.schedule, "every weekday at 06:30");

    // A tick starts some seconds into its minute.
    assert!(task.is_due(&chicago(16, 6, 30, 0)));
    assert!(task.is_due(&chicago(16, 6, 30, 42)));
    assert!(!task.is_due(&chicago(16, 6, 31, 0)));
    assert!(!task.is_due(&chicago(16, 18, 30, 0)));
    let saturday = chicago(14, 6, 30, 0);
    assert!(!task.is_due(&saturday));
    // The clock is the server's: on a server in UTC, the same moment is 12:30.
    let utc = chicago(16, 6, 30, 0).in_tz("UTC").unwrap();
    assert!(!task.is_due(&utc));

    assert_eq!(task.next(&saturday), Some(chicago(16, 6, 30, 0)));
}

#[tokio::test]
#[serial]
async fn a_task_that_is_not_enabled_starts_nothing_at_its_times() {
    let boot = boot_test::<App>().await.unwrap();
    // A task that names no agent gets the default one.
    support::agent(&boot.app_context.db).await;
    let db = &boot.app_context.db;
    let (src, tests) = (format!("{}/src", here()), format!("{}/tests", here()));
    for path in [&src, &tests] {
        support::repo(db, path, "").await;
    }
    let asked = params("triage", &format!("{src}\n{tests}"), "30 6 * * 1-5");
    let (task, _) = agent_tasks::Model::create(db, &asked)
        .await
        .unwrap()
        .unwrap();
    let monday = chicago(16, 6, 30, 0);
    let status = |run: &agent_task_runs::Model| {
        let id = run.id;
        async move {
            agent_task_runs::Model::find(db, id)
                .await
                .ok()
                .map(|run| run.status)
        }
    };
    // A new task is enabled.
    assert!(task.enabled && task.is_due(&monday));
    assert!(task.next(&monday).is_some());

    // In one clone its run is in progress, and in the other one waits. Behind them waits
    // a run that someone asked for, with a prompt of its own.
    let mut queued = queue_all(db, &task).await;
    let in_progress = start(db, queued.remove(0), "p").await;
    let waiting = queued.remove(0);
    let only_src = agent_task_runs::Params {
        prompt: "Fix the flaky test.".to_string(),
        repos: Some(src.as_str().into()),
    };
    let with_prompt = agent_tasks::Model::run(db, task.id, &only_src).await;
    let with_prompt = with_prompt.unwrap().unwrap().remove(0);
    assert_eq!(status(&with_prompt).await.as_deref(), Some("queued"));

    // Off: its time comes and goes. The runs that waited are dropped, whoever asked for
    // them, and the one in progress goes on.
    let (off, repos) = agent_tasks::Model::switch(db, task.id, false)
        .await
        .unwrap();
    assert!(!off.enabled && !off.is_due(&monday));
    assert_eq!(off.next(&monday), None);
    assert_eq!(repos.len(), 2);
    assert_eq!(status(&waiting).await, None);
    assert_eq!(status(&with_prompt).await, None);
    assert_eq!(status(&in_progress).await.as_deref(), Some("running"));

    // "Run" is still yours to press. Its runs wait, also when the task is saved again
    // as it is, which is off.
    let asked_for = queue_all(db, &off).await;
    let renamed = Changes {
        name: Some("mornings".to_string()),
        ..Changes::default()
    };
    let (still_off, _) = agent_tasks::Model::change(db, off.id, renamed)
        .await
        .unwrap()
        .unwrap();
    assert!(!still_off.enabled);
    for run in &asked_for {
        assert_eq!(status(run).await.as_deref(), Some("queued"));
    }

    // On again, and off with another change: that's checked like any change, and drops the
    // runs that wait too.
    let on = Changes {
        enabled: Some(true),
        ..Changes::default()
    };
    let (on, _) = agent_tasks::Model::change(db, off.id, on)
        .await
        .unwrap()
        .unwrap();
    assert!(on.is_due(&monday));
    let other = support::agent_that_runs(db, "cat").await;
    let off_with_another = Changes {
        enabled: Some(false),
        agent_id: Some(other.id),
        ..Changes::default()
    };
    let (off, _) = agent_tasks::Model::change(db, on.id, off_with_another)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((off.enabled, off.agent_id), (false, other.id));
    for run in &asked_for {
        assert_eq!(status(run).await, None);
    }

    // A task that can't be saved as it is can still be turned off, and on: here, its
    // prompt doesn't compile.
    let mut broken = off.into_active_model();
    broken.prompt = Set("{{ gone }}".to_string());
    let broken = broken.update(db).await.unwrap();
    let renamed = Changes {
        name: Some("evenings".to_string()),
        ..Changes::default()
    };
    let refused = agent_tasks::Model::change(db, broken.id, renamed).await;
    assert!(refused
        .unwrap()
        .unwrap_err()
        .starts_with("The prompt doesn't compile."));
    for enabled in [true, false] {
        let switch = Changes {
            enabled: Some(enabled),
            ..Changes::default()
        };
        let (switched, _) = agent_tasks::Model::change(db, broken.id, switch)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(switched.enabled, enabled);
    }
}

#[tokio::test]
#[serial]
async fn a_task_with_no_times_runs_only_when_asked() {
    let boot = boot_test::<App>().await.unwrap();
    // A task that names no agent gets the default one.
    support::agent(&boot.app_context.db).await;
    let db = &boot.app_context.db;
    let here = repo_here(db).await;
    // Blank lines say no time.
    let made = agent_tasks::Model::create(db, &params("deploy", &here, " \r\n\n")).await;
    let (task, repos) = made.unwrap().unwrap();
    assert_eq!(task.schedule, "");
    assert_eq!(task.times().count(), 0);
    // It's on, and its time never comes.
    let monday = chicago(16, 6, 30, 0);
    assert!(task.enabled && !task.is_due(&monday));
    assert_eq!(task.next(&monday), None);
    // Someone asks, and its run waits like any other. As a rule, whoever asks such a task
    // says what to do this time: that's a run of its own.
    let asked_for = agent_task_runs::Model::queue(db, &task, &repos, "")
        .await
        .unwrap();
    assert_eq!(asked_for[0].status, "queued");
    let this_time = agent_task_runs::Params {
        prompt: "Deploy the docs.".to_string(),
        repos: None,
    };
    let with_prompt = agent_tasks::Model::run(db, task.id, &this_time).await;
    let with_prompt = with_prompt.unwrap().unwrap();
    assert_eq!(with_prompt.len(), 1);
    assert_ne!(with_prompt[0].id, asked_for[0].id);
    assert_eq!(
        (
            with_prompt[0].status.as_str(),
            with_prompt[0].prompt.as_str()
        ),
        ("queued", "Deploy the docs.")
    );

    // It can get times, and lose them again. The run that was asked for waits all along.
    let timed = Changes {
        schedule: Some("30 6 * * 1-5".into()),
        ..Changes::default()
    };
    let (timed, _) = agent_tasks::Model::change(db, task.id, timed)
        .await
        .unwrap()
        .unwrap();
    assert!(timed.is_due(&monday));
    let untimed = Changes {
        schedule: Some("".into()),
        ..Changes::default()
    };
    let (untimed, _) = agent_tasks::Model::change(db, task.id, untimed)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(untimed.schedule, "");
    assert!(!untimed.is_due(&monday));
    for run in [&asked_for[0], &with_prompt[0]] {
        let waits = agent_task_runs::Model::find(db, run.id).await.unwrap();
        assert_eq!(waits.status, "queued");
    }
}

#[tokio::test]
#[serial]
async fn the_tasks_with_no_times_come_first_in_the_list() {
    let boot = boot_test::<App>().await.unwrap();
    // A task that names no agent gets the default one.
    support::agent(&boot.app_context.db).await;
    let db = &boot.app_context.db;
    let here = repo_here(db).await;
    for (name, when) in [
        ("triage", "every weekday at 6:00"),
        ("investigate", ""),
        ("backup", "every day at 3:00"),
        ("ad hoc", ""),
    ] {
        let made = agent_tasks::Model::create(db, &params(name, &here, when)).await;
        made.unwrap().unwrap();
    }
    let names = || async move {
        let listed = agent_tasks::Model::list(db).await.unwrap();
        let names = listed.into_iter().map(|(task, _)| task.name);
        names.collect::<Vec<_>>()
    };
    // Someone must ask for their runs, so they're the ones to find. Then the rest, by name.
    assert_eq!(names().await, ["ad hoc", "investigate", "backup", "triage"]);

    // On or off makes no difference: that's about a task's times, and where it stands is
    // about whether it has any.
    let (backup, _) = agent_tasks::Model::list(db).await.unwrap().remove(2);
    agent_tasks::Model::switch(db, backup.id, false)
        .await
        .unwrap();
    assert_eq!(names().await, ["ad hoc", "investigate", "backup", "triage"]);
    let untimed = Changes {
        schedule: Some("".into()),
        ..Changes::default()
    };
    let (triage, _) = agent_tasks::Model::list(db).await.unwrap().remove(3);
    let changed = agent_tasks::Model::change(db, triage.id, untimed).await;
    changed.unwrap().unwrap();
    assert_eq!(names().await, ["ad hoc", "investigate", "triage", "backup"]);
}

#[tokio::test]
#[serial]
async fn a_task_that_is_removed_takes_its_runs_with_it_once_none_is_in_progress() {
    let boot = boot_test::<App>().await.unwrap();
    // A task that names no agent gets the default one.
    support::agent(&boot.app_context.db).await;
    let db = &boot.app_context.db;
    let (src, tests) = (format!("{}/src", here()), format!("{}/tests", here()));
    for path in [&src, &tests] {
        support::repo(db, path, "").await;
    }
    let asked = params("triage", &format!("{src}\n{tests}"), "every day at 9:00");
    let (task, _) = agent_tasks::Model::create(db, &asked)
        .await
        .unwrap()
        .unwrap();
    // A run of it is over, one is in progress, and one waits in each clone.
    let mut queued = queue_all(db, &task).await;
    let over = start(db, queued.remove(0), "p").await.into_active_model();
    let over = over.finished(db, Status::Done, "fine".to_string(), String::new());
    let over = over.await.unwrap();
    let in_progress = start(db, queued.remove(0), "p").await;
    let waiting = queue_all(db, &task).await;
    assert_eq!(waiting.len(), 2);
    // Another task's run waits too.
    let other = support::queue(db, "review", &src, "cat").await;

    // With a run in progress it stays, and so do all its runs.
    let refused = agent_tasks::Model::remove(db, task.id).await.unwrap();
    assert_eq!(
        refused.unwrap_err(),
        "A run of \"triage\" is in progress. Remove the task when the run is over."
    );
    for run in &waiting {
        assert!(agent_task_runs::Model::find(db, run.id).await.is_ok());
    }
    let ended = in_progress.clone().into_active_model();
    let ended = ended.finished(db, Status::Failed, String::new(), "it broke".to_string());
    ended.await.unwrap();

    agent_tasks::Model::remove(db, task.id)
        .await
        .unwrap()
        .unwrap();

    // Its runs are gone with it: the ones that waited, so no tick starts one of them, and
    // its history. The other task's is as it was.
    for run in waiting.iter().chain([&over, &in_progress]) {
        let gone = agent_task_runs::Model::find(db, run.id).await;
        assert!(matches!(gone, Err(ModelError::EntityNotFound)));
    }
    let next: Vec<i64> = agent_task_runs::Model::next_batch(db)
        .await
        .unwrap()
        .iter()
        .map(|run| run.id)
        .collect();
    assert_eq!(next, [other.id]);
    // The run that failed raised an error of the task, which went with the task.
    assert!(errors::Model::open(db).await.unwrap().is_empty());
}

#[tokio::test]
#[serial]
async fn a_task_can_name_a_time_zone_of_its_own() {
    let boot = boot_test::<App>().await.unwrap();
    // A task that names no agent gets the default one.
    support::agent(&boot.app_context.db).await;
    let here = repo_here(&boot.app_context.db).await;
    let asked = params("triage", &here, "every day at 09:00 in America/New_York");
    let (task, _) = agent_tasks::Model::create(&boot.app_context.db, &asked)
        .await
        .unwrap()
        .unwrap();

    // 09:00 in New York is 08:00 in Chicago.
    assert!(task.is_due(&chicago(16, 8, 0, 5)));
    assert!(!task.is_due(&chicago(16, 9, 0, 0)));
    // The next time reads on the server's clock.
    assert_eq!(task.next(&chicago(16, 8, 1, 0)), Some(chicago(17, 8, 0, 0)));
}

#[tokio::test]
#[serial]
async fn a_task_runs_at_each_of_its_times() {
    let boot = boot_test::<App>().await.unwrap();
    // A task that names no agent gets the default one.
    support::agent(&boot.app_context.db).await;
    let db = &boot.app_context.db;
    let here = repo_here(db).await;
    // One to a line, as a form sends them: a browser ends a line with a return too. A line can
    // be cron, and one that says the same as another counts once.
    let asked = params(
        "triage",
        &here,
        "every weekday at 6:00, 15:30\r\n\r\n 0 12 * * 6 \r\nEvery weekday at 06:00, 15:30",
    );
    let (task, _) = agent_tasks::Model::create(db, &asked)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        task.times().collect::<Vec<_>>(),
        ["every weekday at 06:00, 15:30", "every saturday at 12:00"]
    );
    assert_eq!(
        task.schedule,
        "every weekday at 06:00, 15:30\nevery saturday at 12:00"
    );

    // 2026-11-16 is a Monday, and the 14th is the Saturday before it.
    assert!(task.is_due(&chicago(16, 6, 0, 30)));
    assert!(task.is_due(&chicago(16, 15, 30, 0)));
    assert!(!task.is_due(&chicago(16, 12, 0, 0)));
    assert!(task.is_due(&chicago(14, 12, 0, 0)));
    assert!(!task.is_due(&chicago(14, 6, 0, 0)));
    // The next time is the first that any of them has.
    assert_eq!(
        task.next(&chicago(14, 6, 0, 0)),
        Some(chicago(14, 12, 0, 0))
    );
    assert_eq!(
        task.next(&chicago(14, 12, 0, 0)),
        Some(chicago(16, 6, 0, 0))
    );
    assert_eq!(
        task.next(&chicago(16, 6, 0, 0)),
        Some(chicago(16, 15, 30, 0))
    );

    // One line that m8r can't read keeps the task from being saved, and hron says which.
    let bad = params("evenings", &here, "every day at 9:00\nevery day at 6am");
    let problem = agent_tasks::Model::create(db, &bad).await.unwrap();
    assert_eq!(
        problem.unwrap_err(),
        "error: unknown keyword 'am'\n  every day at 6am\n                ^^"
    );
}

#[tokio::test]
#[serial]
async fn a_task_keeps_each_of_its_repos_once() {
    let boot = boot_test::<App>().await.unwrap();
    // A task that names no agent gets the default one.
    support::agent(&boot.app_context.db).await;
    let db = &boot.app_context.db;
    let here = here();
    let (src, tests) = (format!("{here}/src"), format!("{here}/tests"));
    for path in [&tests, &src] {
        support::repo(db, path, "").await;
    }
    // Two repos, and the first one again, written another way.
    let asked = params(
        "triage",
        &format!(" {src} \r\n\r\n{tests}\r\n{src}/"),
        "every day at 9:00",
    );
    let (task, repos) = agent_tasks::Model::create(db, &asked)
        .await
        .unwrap()
        .unwrap();
    let paths = |repos: Vec<m8r::models::repos::Model>| -> Vec<String> {
        repos.into_iter().map(|repo| repo.path).collect()
    };
    assert_eq!(paths(repos), [src.as_str(), tests.as_str()]);
    assert_eq!(
        paths(task.repos(db).await.unwrap()),
        [src.as_str(), tests.as_str()]
    );
    // The list has them too.
    let listed = agent_tasks::Model::list(db).await.unwrap();
    assert_eq!(paths(listed[0].1.clone()), [src.as_str(), tests.as_str()]);

    // Each one must be a repo of m8r's.
    let asked = params(
        "review",
        &format!("{src}\n{here}/migration"),
        "every day at 9:00",
    );
    let problem = agent_tasks::Model::create(db, &asked).await.unwrap();
    assert_eq!(
        problem.unwrap_err(),
        format!("\"{here}/migration\" isn't one of m8r's repos. Add it to the repos first.")
    );
}

#[tokio::test]
#[serial]
async fn a_repo_that_leaves_a_task_leaves_nothing_behind() {
    let boot = boot_test::<App>().await.unwrap();
    // A task that names no agent gets the default one.
    support::agent(&boot.app_context.db).await;
    let db = &boot.app_context.db;
    let (src, tests) = (format!("{}/src", here()), format!("{}/tests", here()));
    for path in [&src, &tests] {
        support::repo(db, path, "").await;
    }
    let asked = params("triage", &format!("{src}\n{tests}"), "every day at 9:00");
    let (task, _) = agent_tasks::Model::create(db, &asked)
        .await
        .unwrap()
        .unwrap();
    let open = || async move {
        let open = errors::Model::open(db).await.unwrap();
        open.into_iter()
            .map(|error| error.subject)
            .collect::<Vec<_>>()
    };
    let fail = |run: agent_task_runs::Model| async move {
        let run = run.into_active_model();
        run.finished(db, Status::Failed, String::new(), "it broke".to_string())
            .await
            .unwrap()
    };
    let (in_src, in_tests) = (
        format!("task {} in {src}", task.id),
        format!("task {} in {tests}", task.id),
    );

    // A run failed in each clone: each has an error of its own.
    for run in queue_all(db, &task).await {
        fail(start(db, run, "p").await).await;
    }
    assert_eq!(open().await, [in_src.as_str(), in_tests.as_str()]);
    // In the second clone, one run is in progress and the next one waits. In the first, one
    // waits.
    let mut queued = queue_all(db, &task).await;
    let in_progress = start(db, queued.remove(1), "p").await;
    let queued = queue_all(db, &task).await;
    let (waits_in_src, waits_in_tests) = (&queued[0], &queued[1]);
    assert_ne!(waits_in_tests.id, in_progress.id);

    // The task drops the second clone.
    let only_src = Changes {
        repos: Some(src.as_str().into()),
        ..Changes::default()
    };
    let (task, _) = agent_tasks::Model::change(db, task.id, only_src)
        .await
        .unwrap()
        .unwrap();

    // Nothing waits to start there, and its error is over. The first clone's are as they were.
    assert!(agent_task_runs::Model::find(db, waits_in_tests.id)
        .await
        .is_err());
    let kept = agent_task_runs::Model::find(db, waits_in_src.id)
        .await
        .unwrap();
    assert_eq!(kept.status, "queued");
    assert_eq!(open().await, [in_src.as_str()]);
    // The run that was in progress there fails: no later run could clear an error, so it
    // raises none.
    let failed = fail(in_progress).await;
    assert_eq!(failed.status, "failed");
    assert_eq!(open().await, [in_src.as_str()]);

    // The first clone's next run goes well, and its error is over too.
    let run = start(db, kept, "p").await.into_active_model();
    run.finished(db, Status::Done, String::new(), String::new())
        .await
        .unwrap();
    assert!(open().await.is_empty());

    // A task that's removed takes its errors with it.
    for run in queue_all(db, &task).await {
        fail(start(db, run, "p").await).await;
    }
    assert_eq!(open().await, [in_src.as_str()]);
    agent_tasks::Model::remove(db, task.id)
        .await
        .unwrap()
        .unwrap();
    assert!(open().await.is_empty());
    // The list keeps them all.
    assert_eq!(errors::Model::list(db, 10).await.unwrap().len(), 3);
}
