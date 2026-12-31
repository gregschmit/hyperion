//! The repos that m8r works in.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use loco_rs::prelude::*;
use m8r::{
    app::App,
    models::{
        agent_task_runs, errors,
        repos::{self, Changes, Params},
        settings as record,
    },
};
use serial_test::serial;

use crate::support::{self, Sandbox};

/// Say where the repos are, as the file of the dotfiles repo does: nothing else sets it.
/// It gives the record as it is then.
async fn keep_repos_in(db: &DatabaseConnection, repos_dir: &Path) -> Result<record::Model, String> {
    let repos_dir = repos_dir.to_string_lossy();
    let kept = record::Model::keep_repos_in(db, &repos_dir).await.unwrap();
    match kept {
        Ok(()) => Ok(record::Model::get(db).await.unwrap()),
        Err(why) => Err(why),
    }
}

fn params(path: &Path, url: &str) -> Params {
    Params {
        path: path.to_string_lossy().into_owned(),
        url: url.to_string(),
    }
}

/// A clone in the sandbox with this `origin`, or with none.
fn clone(sandbox: &Sandbox, name: &str, origin: Option<&str>) -> PathBuf {
    let dir = sandbox.another_repo(name);
    let git = |args: &[&str]| {
        let done = Command::new("git").arg("-C").arg(&dir).args(args).output();
        assert!(done.unwrap().status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    if let Some(origin) = origin {
        git(&["remote", "add", "origin", origin]);
    }
    dir
}

/// What the open errors are about, and what they say.
async fn open(db: &DatabaseConnection) -> Vec<(String, String)> {
    let open = errors::Model::open(db).await.unwrap();
    open.into_iter()
        .map(|error| (error.subject, error.message))
        .collect()
}

#[test]
fn reads_a_project_from_its_url_or_from_a_remote() {
    let project = Some("https://git.example.com/group/project".to_string());
    for text in [
        "https://git.example.com/group/project",
        " https://git.example.com/group/project/ ",
        "https://git.example.com/group/project.git",
        "http://Git.Example.com/group/project",
        "https://token@git.example.com/group/project.git",
        "git@git.example.com:group/project.git",
        "ssh://git@git.example.com/group/project.git",
        "ssh://git@git.example.com:2222/group/project.git",
        "git.example.com/group/project",
    ] {
        assert_eq!(repos::project_url(text), project, "{text}");
    }
    // A project can be in a group in a group, and a browser's port is part of the host.
    assert_eq!(
        repos::project_url("git@git.example.com:g/sub/p.git").unwrap(),
        "https://git.example.com/g/sub/p"
    );
    assert_eq!(
        repos::project_url("https://git.example.com:8443/g/p").unwrap(),
        "https://git.example.com:8443/g/p"
    );
    assert_eq!(
        repos::project_url("git@github.com:gregschmit/hyperion.git").unwrap(),
        "https://github.com/gregschmit/hyperion"
    );
    for text in [
        "",
        "project",
        "https://git.example.com",
        "https://git.example.com/project",
        "/home/m8r/git/project",
        "git@git.example.com:group/pro ject.git",
        "https://git.example.com/group/$(id)",
    ] {
        assert_eq!(repos::project_url(text), None, "{text}");
    }
}

#[tokio::test]
#[serial]
async fn a_repos_path_is_from_the_repos_dir() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("repos-dir");
    let shell = sandbox.shell();
    let clones = sandbox.another_repo("clones");
    let project = sandbox.another_repo("clones/group/project");
    let elsewhere = sandbox.another_repo("elsewhere");
    let settings = keep_repos_in(db, &clones).await;
    let settings = settings.unwrap();

    // A path with no place of its own is from the repos dir, and it's kept as it's written.
    let made = repos::Model::create(db, &shell, &params(Path::new("group/project"), "")).await;
    let made = made.unwrap().unwrap();
    assert_eq!(made.path, "group/project");
    assert_eq!(made.dir(&settings), project);
    // One that says its whole place is there, whatever the repos dir is.
    let apart = repos::Model::create(db, &shell, &params(&elsewhere, "")).await;
    let apart = apart.unwrap().unwrap();
    assert_eq!(apart.dir(&settings), elsewhere);

    // The clone is one repo, whichever way its path is written.
    for path in ["group/project", "group/project/", "group/../group/project"] {
        let at = repos::Model::at(db, path).await.unwrap();
        assert_eq!(at.map(|repo| repo.id), Some(made.id), "{path}");
    }
    let at = repos::Model::at(db, &project.to_string_lossy()).await;
    assert_eq!(at.unwrap().unwrap().id, made.id);
    let whole = repos::Model::create(db, &shell, &params(&project, "")).await;
    assert_eq!(
        whole.unwrap().unwrap_err(),
        "m8r already has that clone: group/project."
    );
    // What isn't in the repos dir is no repo, and the message says where m8r looked.
    let missing = repos::Model::create(db, &shell, &params(Path::new("group/other"), "")).await;
    assert_eq!(
        missing.unwrap().unwrap_err(),
        format!(
            "A repo is a clone that's there, and {} isn't a directory. A path such as \
             group/project is from the repos dir, {}. One that starts with / or ~ says its whole \
             place.",
            clones.join("group/other").display(),
            clones.display()
        )
    );

    // A change of the repos dir moves no clone. The repo whose path is from it isn't there
    // then, which is an error until its clone is.
    repos::Model::check(db, &shell).await.unwrap();
    assert!(open(db).await.is_empty());
    let moved = sandbox.another_repo("moved");
    let settings = keep_repos_in(db, &moved).await;
    let settings = settings.unwrap();
    assert_eq!(made.dir(&settings), moved.join("group/project"));
    assert_eq!(apart.dir(&settings), elsewhere);
    repos::Model::check(db, &shell).await.unwrap();
    assert_eq!(
        open(db).await,
        [(
            "repo group/project".to_string(),
            format!(
                "The clone isn't there: {} isn't a directory. A run there fails, until you \
                 clone the repo there or change its path.",
                moved.join("group/project").display()
            )
        )]
    );
    sandbox.another_repo("moved/group/project");
    repos::Model::check(db, &shell).await.unwrap();
    assert!(open(db).await.is_empty());

    // A repos dir that makes two repos one clone isn't saved: a task's runs go side by side,
    // and a clone takes one of them.
    let third = sandbox.another_repo("third/group/project");
    let whole = repos::Model::create(db, &shell, &params(&third, "")).await;
    whole.unwrap().unwrap();
    let same = keep_repos_in(db, &sandbox.path("third")).await;
    assert_eq!(
        same.unwrap_err(),
        format!(
            "With the repos dir {}, the repos {} and group/project are one clone, and a clone \
             is one repo. Change or remove one of them first.",
            sandbox.path("third").display(),
            third.display()
        )
    );
    let kept = record::Model::get(db).await.unwrap();
    assert_eq!(kept.repos_dir, moved.to_string_lossy());
    // The repos dir that it has can be saved again.
    let again = keep_repos_in(db, &moved).await;
    assert_eq!(again.unwrap().repos_dir, moved.to_string_lossy());
    // But not when two repos are one clone with it, as a save that came between could
    // leave them: m8r looks for each repos dir that it's given, and not only for a new one.
    let twice = moved.join("group/project");
    support::repo(db, &twice.to_string_lossy(), "").await;
    let same = keep_repos_in(db, &moved).await;
    assert_eq!(
        same.unwrap_err(),
        format!(
            "With the repos dir {}, the repos {} and group/project are one clone, and a clone \
             is one repo. Change or remove one of them first.",
            moved.display(),
            twice.display()
        )
    );
    // Another field has nothing to do with that.
    let dotfiles = record::Changes {
        dotfiles_repo: Some("git@git.example.com:you/dotfiles.git".to_string()),
        ..record::Changes::default()
    };
    let other = record::Model::change(db, None, dotfiles).await;
    assert_eq!(
        other.unwrap().unwrap().record.repos_dir,
        moved.to_string_lossy()
    );
}

#[tokio::test]
#[serial]
async fn saves_that_come_together_keep_a_clone_for_one_repo() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("repos-together");
    let shell = sandbox.shell();
    let (old, new) = (sandbox.another_repo("old"), sandbox.another_repo("new"));
    // Clones, so m8r asks git for the origin of each. This git takes its time, and names
    // none. The save of a repo looks at the settings and at the other repos before it, and
    // writes after it.
    sandbox.another_repo("old/project/.git");
    sandbox.another_repo("new/project/.git");
    sandbox.tool("git", "touch \"$(dirname \"$0\")/../asked\"; sleep 1");
    keep_repos_in(db, &old).await.unwrap();

    // The repos dir changes while git answers. `project` is another directory then, which
    // m8r never looked at: the repo isn't saved.
    let project = params(Path::new("project"), "");
    let (repo, settings) = tokio::join!(
        repos::Model::create(db, &shell, &project),
        keep_repos_in(db, &new),
    );
    assert_eq!(settings.unwrap().repos_dir, new.to_string_lossy());
    assert_eq!(
        repo.unwrap().unwrap_err(),
        format!(
            "The repos dir changed while m8r looked at {}. Save the repo again.",
            old.join("project").display()
        )
    );
    assert!(repos::Model::list(db).await.unwrap().is_empty());

    // Two saves of one clone, which is written in two ways: each looks before the other
    // writes, and only one of them stays.
    let whole = params(&new.join("project"), "");
    let (one, other) = tokio::join!(
        repos::Model::create(db, &shell, &project),
        repos::Model::create(db, &shell, &whole),
    );
    let (saved, problem) = match (one.unwrap(), other.unwrap()) {
        (Ok(saved), Err(problem)) | (Err(problem), Ok(saved)) => (saved, problem),
        (one, other) => panic!(
            "one of the two is saved, and not {} and {}",
            one.is_ok(),
            other.is_ok()
        ),
    };
    assert_eq!(
        problem,
        format!("m8r already has that clone: {}.", saved.path)
    );
    let repos = repos::Model::list(db).await.unwrap();
    assert_eq!(repos.len(), 1);

    // A change of the repo is a save too: the repos dir changes while git answers.
    let again = Changes {
        url: Some(String::new()),
        ..Changes::default()
    };
    // The change looks at the repos dir before it asks git, so the save waits for git.
    let asked = sandbox.path("asked");
    std::fs::remove_file(&asked).unwrap();
    let moved = async {
        while !asked.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        keep_repos_in(db, &old).await
    };
    let (repo, settings) = tokio::join!(repos::Model::change(db, &shell, saved.id, again), moved,);
    assert_eq!(settings.unwrap().repos_dir, old.to_string_lossy());
    // A path that says its whole place is the same directory with any repos dir.
    let stays = saved.path.starts_with('/');
    assert_eq!(repo.unwrap().is_ok(), stays, "{}", saved.path);
}

#[tokio::test]
#[serial]
async fn a_repo_is_a_clone_that_is_there_and_a_project_of_its_own() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("repos-create");
    let shell = sandbox.shell();
    let (one, two) = (sandbox.repo(), sandbox.another_repo("two"));
    let problem = |params: Params| {
        let shell = shell.clone();
        async move {
            let made = repos::Model::create(db, &shell, &params).await;
            made.unwrap().unwrap_err()
        }
    };

    let nowhere = problem(params(Path::new(" "), "")).await;
    assert!(nowhere.starts_with("Give the repo a path"), "{nowhere}");
    let missing = problem(params(&sandbox.path("no-such-clone"), "")).await;
    assert!(
        missing.starts_with("A repo is a clone that's there, and "),
        "{missing}"
    );
    assert!(
        missing.contains("no-such-clone isn't a directory."),
        "{missing}"
    );
    let no_project = problem(params(&one, "https://git.example.com/project")).await;
    assert!(
        no_project.starts_with("That isn't the URL of a project"),
        "{no_project}"
    );
    assert!(repos::Model::list(db).await.unwrap().is_empty());

    // The project is kept as m8r reads it, whatever way it's written.
    let made = repos::Model::create(db, &shell, &params(&one, "git@git.example.com:g/p.git")).await;
    let made = made.unwrap().unwrap();
    assert_eq!(made.url, "https://git.example.com/g/p");
    let settings = record::Model::get(db).await.unwrap();
    assert_eq!(made.dir(&settings), one);

    // A clone is one repo, however its path is written, and so is a project.
    let again = problem(params(&one.join("../repo"), "")).await;
    assert_eq!(again, format!("m8r already has that clone: {}.", made.path));
    let same = problem(params(&two, "https://Git.Example.com/G/P")).await;
    assert_eq!(
        same,
        format!(
            "https://git.example.com/G/P is the project of the repo {}, and a project has one \
             repo.",
            made.path
        )
    );

    // A clone with no project is a repo too: a task can run in it.
    let local = repos::Model::create(db, &shell, &params(&two, "")).await;
    let local = local.unwrap().unwrap();
    assert_eq!(local.url, "");
    let found = repos::Model::of_project(db, "https://git.example.com/g/p").await;
    assert_eq!(found.unwrap().unwrap().id, made.id);
    // No project is nobody's project.
    assert!(repos::Model::of_project(db, "").await.unwrap().is_none());
    let at = repos::Model::at(db, &format!("{}/", two.display())).await;
    assert_eq!(at.unwrap().unwrap().id, local.id);
}

#[tokio::test]
#[serial]
async fn the_clones_origin_says_the_project() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("repos-origin");
    let shell = sandbox.shell();
    let cloned = clone(
        &sandbox,
        "cloned",
        Some("git@git.example.com:group/project.git"),
    );
    let alone = clone(&sandbox, "alone", None);

    let repo = repos::Model::create(db, &shell, &params(&cloned, "")).await;
    let repo = repo.unwrap().unwrap();
    assert_eq!(repo.url, "https://git.example.com/group/project");
    // A clone with no origin has no project, and neither has a directory that's no clone.
    for dir in [alone, sandbox.repo()] {
        let repo = repos::Model::create(db, &shell, &params(&dir, "")).await;
        assert_eq!(repo.unwrap().unwrap().url, "");
    }

    // What you write wins: a fork's origin isn't the project that you follow.
    let upstream = Changes {
        url: Some("https://git.example.com/upstream/project".to_string()),
        ..Changes::default()
    };
    let changed = repos::Model::change(db, &shell, repo.id, upstream).await;
    let changed = changed.unwrap().unwrap();
    assert_eq!(
        (changed.path.as_str(), changed.url.as_str()),
        (
            repo.path.as_str(),
            "https://git.example.com/upstream/project"
        )
    );
    // And blank asks the clone again.
    let blank = Changes {
        url: Some(String::new()),
        ..Changes::default()
    };
    let read = repos::Model::change(db, &shell, repo.id, blank).await;
    assert_eq!(read.unwrap().unwrap().url, repo.url);
}

#[tokio::test]
#[serial]
async fn a_repo_that_is_in_use_stays() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let db = &ctx.db;
    let repo = support::repo(db, "/clones/r", "https://github.com/o/r").await;
    let item = support::watch(ctx, "https://github.com/o/r/issues/1").await;
    let task = support::unchecked(db, "triage", "/clones/r", "cat").await;
    let run = support::queue_one(db, &task).await;
    assert_eq!(repo.uses(db).await.unwrap(), (1, 1));

    let refused = repo.clone().removed(db).await.unwrap();
    assert_eq!(
        refused.unwrap_err(),
        "\"/clones/r\" is in use: by 1 git items and 1 tasks. Take them off it first."
    );
    item.delete(db).await.unwrap();
    assert!(repo.clone().removed(db).await.unwrap().is_err());

    // With nothing in it, it goes: here the task runs in it no more. Its runs stay in the
    // history, with the clone's path.
    let own = m8r::models::agent_task_repos::Entity::delete_many()
        .filter(m8r::models::agent_task_repos::Column::AgentTaskId.eq(task.id));
    own.exec(db).await.unwrap();
    repo.removed(db).await.unwrap().unwrap();
    assert!(repos::Model::list(db).await.unwrap().is_empty());
    let kept = agent_task_runs::Model::find(db, run.id).await.unwrap();
    assert_eq!((kept.repo.as_str(), kept.repo_id), ("/clones/r", None));
}

#[tokio::test]
#[serial]
async fn a_tick_looks_at_the_repos() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("repos-check");
    let shell = sandbox.shell();
    let origin = "https://git.example.com/group/project.git";
    let cloned = clone(&sandbox, "cloned", Some(origin));
    let gone = sandbox.path("gone");
    // Rows from before m8r had repos: nobody checked them, and nobody said their projects.
    let known = support::repo(db, &cloned.to_string_lossy(), "").await;
    let lost = support::repo(db, &gone.to_string_lossy(), "").await;

    repos::Model::check(db, &shell).await.unwrap();

    // The clone's origin says its project. A clone that isn't there is an error.
    let read = repos::Model::find(db, known.id).await.unwrap();
    assert_eq!(read.url, "https://git.example.com/group/project");
    let wrong = open(db).await;
    assert_eq!(wrong.len(), 1);
    assert_eq!(wrong[0].0, format!("repo {}", lost.path));
    assert!(
        wrong[0].1.starts_with("The clone isn't there:"),
        "{}",
        wrong[0].1
    );

    // Its clone comes, of the project that another repo has: a project has one repo.
    clone(&sandbox, "gone", Some(origin));
    repos::Model::check(db, &shell).await.unwrap();
    let wrong = open(db).await;
    assert_eq!(wrong.len(), 1);
    assert_eq!(
        wrong[0].1,
        format!(
            "Its origin is https://git.example.com/group/project, which is the project of the \
             repo {}. A project has one repo, so remove one of the two.",
            known.path
        )
    );
    assert_eq!(repos::Model::find(db, lost.id).await.unwrap().url, "");

    // The other repo goes, and the next look puts it right.
    repos::Model::find(db, known.id)
        .await
        .unwrap()
        .removed(db)
        .await
        .unwrap()
        .unwrap();
    repos::Model::check(db, &shell).await.unwrap();
    assert!(open(db).await.is_empty());
    let read = repos::Model::find(db, lost.id).await.unwrap();
    assert_eq!(read.url, "https://git.example.com/group/project");
}

#[tokio::test]
#[serial]
async fn a_repo_that_moves_takes_no_error_along() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("repos-move");
    let shell = sandbox.shell();
    let (old, new) = (sandbox.path("old"), sandbox.another_repo("new"));
    let repo = support::repo(db, &old.to_string_lossy(), "").await;
    repos::Model::check(db, &shell).await.unwrap();
    // A run failed there too, and an error is about another repo.
    let of_task = errors::task(3, &repo.path);
    errors::Model::raise(db, &of_task, "Run 1 (triage) failed.", None)
        .await
        .unwrap();
    errors::Model::raise(db, "repo /elsewhere", "The clone isn't there.", None)
        .await
        .unwrap();
    assert_eq!(open(db).await.len(), 3);

    // Its clone is somewhere else now. The errors named the path from before.
    let moved = Changes {
        path: Some(new.to_string_lossy().into_owned()),
        ..Changes::default()
    };
    let changed = repos::Model::change(db, &shell, repo.id, moved).await;
    let settings = record::Model::get(db).await.unwrap();
    assert_eq!(changed.unwrap().unwrap().dir(&settings), new);
    let left: Vec<String> = open(db).await.into_iter().map(|error| error.0).collect();
    assert_eq!(left, ["repo /elsewhere"]);
}
