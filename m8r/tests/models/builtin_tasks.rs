//! The builtin tasks, which m8r keeps by their names: its own, whose run updates the tools,
//! and the ones that the dotfiles repo's `m8r.toml` declares.

use loco_rs::prelude::*;
use m8r::{
    app::App,
    models::{
        errors, runs,
        tasks::{self, Changes, Declared, Params},
    },
};
use serial_test::serial;

use crate::support;

const BUILTIN: &str = "is a builtin task: m8r keeps it by its name. Only its schedule, and \
                       whether it's enabled, change here.";

fn here() -> String {
    let dir = std::env::current_dir().unwrap();
    dir.to_string_lossy().into_owned()
}

/// A task of someone's, in `repo`.
fn params(name: &str, repo: &str, schedule: &str) -> Params {
    Params {
        name: name.to_string(),
        repos: repo.into(),
        schedule: schedule.into(),
        command: "claude -p".to_string(),
        ..Params::default()
    }
}

/// A task as the file declares it: its name, and a command to run in `repo`.
fn declared(name: &str, repo: &str) -> Declared {
    Declared {
        name: name.to_string(),
        repos: Some(vec![repo.to_string()]),
        command: Some("claude -p".to_string()),
        ..Declared::default()
    }
}

async fn named(db: &DatabaseConnection, name: &str) -> tasks::Model {
    let named = tasks::Entity::find().filter(tasks::Column::Name.eq(name));
    named.one(db).await.unwrap().unwrap()
}

#[tokio::test]
#[serial]
async fn m8r_keeps_its_own_task_by_its_name() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;

    // No page makes it: a tick does, and then it's the same one each time.
    assert_eq!(tasks::Model::own(db).await.unwrap(), None);
    let own = tasks::Model::keep_own(db).await.unwrap();
    assert_eq!(tasks::Model::keep_own(db).await.unwrap(), own);
    assert_eq!(tasks::Model::own(db).await.unwrap(), Some(own.clone()));
    assert_eq!(
        (own.name.as_str(), own.schedule.as_str(), own.enabled),
        ("update tools", "every day at 04:00", true)
    );
    assert!(own.builtin && own.is_own());
    assert_eq!((own.command.as_str(), own.prompt.as_str()), ("", ""));
    let (_, repos) = tasks::Model::find(db, own.id).await.unwrap();
    assert_eq!(repos, []);
    // It's no work for an agent, so m8r still has no task of yours.
    errors::Model::check_setup(db).await.unwrap();
    let missing = errors::Model::open_of(db, errors::TASKS).await.unwrap();
    assert_eq!(
        missing.unwrap().message,
        "There's no task of yours, so no agent runs. Add one."
    );

    // Its schedule, and whether it's enabled, are yours to change.
    let change = |changes: Changes| async { tasks::Model::change(db, own.id, changes).await };
    let changed = change(Changes {
        schedule: Some("0 3 * * 0\nevery day at 05:00".into()),
        ..Changes::default()
    });
    let (changed, _) = changed.await.unwrap().unwrap();
    assert_eq!(
        changed.schedule,
        "every sunday at 03:00\nevery day at 05:00"
    );
    assert!(changed.builtin);
    let off = change(Changes {
        enabled: Some(false),
        ..Changes::default()
    });
    assert!(!off.await.unwrap().unwrap().0.enabled);
    // A schedule that m8r can't read is refused, as any task's.
    let unreadable = change(Changes {
        schedule: Some("whenever".into()),
        ..Changes::default()
    });
    assert!(unreadable.await.unwrap().is_err());
    // Nothing else is: not its name, and not what it runs.
    let refused = format!("\"update tools\" {BUILTIN}");
    for changes in [
        Changes {
            name: Some("nightly update".to_string()),
            ..Changes::default()
        },
        Changes {
            command: Some("apt upgrade".to_string()),
            ..Changes::default()
        },
        Changes {
            prompt: Some("Do more.".to_string()),
            schedule: Some("every day at 06:00".into()),
            ..Changes::default()
        },
    ] {
        assert_eq!(change(changes).await.unwrap(), Err(refused.clone()));
    }
    // And it stays.
    assert_eq!(
        tasks::Model::remove(db, own.id).await.unwrap(),
        Err(
            "\"update tools\" is a builtin task, and m8r keeps it. Turn it off to stop it."
                .to_string()
        )
    );
    let kept = named(db, "update tools").await;
    assert_eq!(kept.schedule, "every sunday at 03:00\nevery day at 05:00");
    assert!(!kept.enabled);
    // Nobody else's task takes its name.
    let repo = support::repo(db, &here(), "").await.path;
    let taken = tasks::Model::create(db, &params("update tools", &repo, "")).await;
    assert_eq!(
        taken.unwrap(),
        Err("There's already a task \"update tools\".".to_string())
    );

    // "Run" asks for one update, however often: a run in no repo, with no prompt.
    let asked = runs::Params::default();
    let queued = tasks::Model::run(db, own.id, &asked)
        .await
        .unwrap()
        .unwrap();
    let again = tasks::Model::run(db, own.id, &asked)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((queued.len(), queued[0].id), (1, again[0].id));
    assert_eq!(
        (
            queued[0].repo.as_str(),
            queued[0].repo_id,
            queued[0].status.as_str()
        ),
        ("", None, "queued")
    );
    // No tick starts it as it starts an agent's run: the update of the tools takes it.
    assert_eq!(runs::Model::next_batch(db).await.unwrap(), []);
    assert_eq!(
        runs::Model::waiting_of(db, own.id)
            .await
            .unwrap()
            .map(|run| run.id),
        Some(queued[0].id)
    );
}

#[tokio::test]
#[serial]
async fn a_task_of_yours_that_has_the_name_becomes_m8rs_own() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let repo = support::repo(db, &here(), "").await.path;
    // Before m8r knew the name, someone had a task with it.
    let yours = params("update tools", &repo, "every saturday at 02:00");
    let (yours, _) = tasks::Model::create(db, &yours).await.unwrap().unwrap();
    assert!(!yours.builtin);
    let waits = support::queue_all(db, &yours).await;
    assert_eq!(waits.len(), 1);

    // It keeps its id and its schedule, and it's m8r's own: no repo, no command, and none
    // of its runs waits to start a command that it no longer has.
    let own = tasks::Model::keep_own(db).await.unwrap();
    assert_eq!(own.id, yours.id);
    assert!(own.is_own());
    assert_eq!(
        (own.schedule.as_str(), own.command.as_str(), own.enabled),
        ("every saturday at 02:00", "", true)
    );
    let (_, repos) = tasks::Model::find(db, own.id).await.unwrap();
    assert_eq!(repos, []);
    assert!(runs::Model::find(db, waits[0].id).await.is_err());
}

#[tokio::test]
#[serial]
async fn the_files_tasks_are_builtin_and_the_file_wins_where_it_speaks() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let repo = support::repo(db, &here(), "").await.path;
    let declare = |file: Vec<Declared>| async move { tasks::Model::declare(db, &file).await };

    // A task that the file declares is a new one, enabled, with what the file says. It
    // says no schedule, so the task has none yet.
    let nightly = declared("nightly", &repo);
    assert_eq!(declare(vec![nightly.clone()]).await.unwrap(), [""; 0]);
    let task = named(db, "nightly").await;
    assert!(task.builtin && !task.is_own());
    assert_eq!(
        (task.schedule.as_str(), task.enabled, task.command.as_str()),
        ("", true, "claude -p")
    );
    let (_, repos) = tasks::Model::find(db, task.id).await.unwrap();
    assert_eq!(repos.len(), 1);
    // The file says nothing of m8r's own task, so nothing made that one here.
    assert_eq!(tasks::Model::own(db).await.unwrap(), None);

    // What the file leaves out is yours to say, and stays when m8r reads the file again.
    let yours = Changes {
        schedule: Some("every weekday at 06:00".into()),
        enabled: Some(false),
        ..Changes::default()
    };
    tasks::Model::change(db, task.id, yours)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(declare(vec![nightly.clone()]).await.unwrap(), [""; 0]);
    let kept = named(db, "nightly").await;
    assert_eq!(
        (kept.id, kept.schedule.as_str(), kept.enabled),
        (task.id, "every weekday at 06:00", false)
    );
    // The rest is the file's: the pages change none of it, and the task stays.
    let refused = format!("\"nightly\" {BUILTIN}");
    let command = Changes {
        command: Some("codex exec -".to_string()),
        ..Changes::default()
    };
    assert_eq!(
        tasks::Model::change(db, task.id, command).await.unwrap(),
        Err(refused)
    );
    let stays = tasks::Model::remove(db, task.id)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(
        stays,
        "\"nightly\" is a builtin task, and m8r keeps it. Take it out of m8r.toml first, or \
         turn it off to stop it."
    );

    // Where the file says the schedule, or whether the task is enabled, the file wins:
    // what a page saved lasts until m8r reads the file again.
    let stated = Declared {
        schedule: Some("every day at 22:00".into()),
        enabled: Some(true),
        max_items: Some(3),
        category: Some("issues".to_string()),
        prompt: Some("{{ watchlist }}".to_string()),
        ..nightly.clone()
    };
    assert_eq!(declare(vec![stated.clone()]).await.unwrap(), [""; 0]);
    let task = named(db, "nightly").await;
    assert_eq!(
        (task.schedule.as_str(), task.enabled, task.max_items),
        ("every day at 22:00", true, 3)
    );
    assert_eq!(
        (task.category.as_str(), task.prompt.as_str()),
        ("issues", "{{ watchlist }}")
    );
    let yours = Changes {
        schedule: Some("every day at 09:00".into()),
        ..Changes::default()
    };
    tasks::Model::change(db, task.id, yours)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(declare(vec![stated.clone()]).await.unwrap(), [""; 0]);
    assert_eq!(named(db, "nightly").await.schedule, "every day at 22:00");

    // A task of yours that has a declared name becomes the file's, with its id.
    let (mine, _) = tasks::Model::create(db, &params("triage", &repo, "every day at 07:00"))
        .await
        .unwrap()
        .unwrap();
    let triage = Declared {
        command: Some("codex exec -".to_string()),
        ..declared("triage", &repo)
    };
    // m8r can't keep a task whose repo it doesn't have. That's a line for the error, and
    // the other tasks are kept all the same.
    let broken = declared("broken", "group/nothing");
    // And the file says when m8r's own task runs.
    let own = Declared {
        name: "update tools".to_string(),
        schedule: Some("every sunday at 03:00".into()),
        ..Declared::default()
    };
    let file = vec![stated.clone(), broken, triage, own];
    let problems = declare(file.clone()).await.unwrap();
    assert_eq!(
        problems,
        [
            "Task \"broken\": \"group/nothing\" isn't one of m8r's repos. Add it to the repos \
          first."
        ]
    );
    let triage = named(db, "triage").await;
    assert_eq!((triage.id, triage.builtin), (mine.id, true));
    // It keeps the schedule that it had: the file says none.
    assert_eq!(
        (triage.command.as_str(), triage.schedule.as_str()),
        ("codex exec -", "every day at 07:00")
    );
    let own = tasks::Model::own(db).await.unwrap().unwrap();
    assert_eq!(
        (own.schedule.as_str(), own.enabled),
        ("every sunday at 03:00", true)
    );
    let broken = tasks::Entity::find().filter(tasks::Column::Name.eq("broken"));
    assert_eq!(broken.one(db).await.unwrap(), None);
    // Reading the same file again changes nothing, and says the same.
    let before = tasks::Model::list(db).await.unwrap();
    assert_eq!(declare(file).await.unwrap(), problems);
    assert_eq!(tasks::Model::list(db).await.unwrap(), before);

    // A task that leaves the file stays, as a task of yours: you change it, and remove it.
    // m8r's own stays builtin, with the schedule that it has.
    assert_eq!(declare(vec![stated]).await.unwrap(), [""; 0]);
    let triage = named(db, "triage").await;
    assert!(!triage.builtin);
    assert!(named(db, "nightly").await.builtin);
    let own = tasks::Model::own(db).await.unwrap().unwrap();
    assert_eq!(own.schedule, "every sunday at 03:00");
    let renamed = Changes {
        name: Some("morning triage".to_string()),
        ..Changes::default()
    };
    tasks::Model::change(db, triage.id, renamed)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(tasks::Model::remove(db, triage.id).await.unwrap(), Ok(()));
    // With no file, or one that declares no task, none but m8r's own is builtin.
    assert_eq!(declare(Vec::new()).await.unwrap(), [""; 0]);
    let builtin = tasks::Entity::find().filter(tasks::Column::Builtin.eq(true));
    let builtin: Vec<String> = builtin
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|task| task.name)
        .collect();
    assert_eq!(builtin, ["update tools"]);
}
