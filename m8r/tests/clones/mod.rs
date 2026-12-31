//! The clones that m8r makes by itself. Where it manages its account, a repo needs no clone
//! to be added: a tick clones it from its project, over SSH, with nobody there.
//!
//! No test reaches a forge. The sandbox's `git` reads `git@git.example.com:` as a directory
//! of the sandbox, and its `ssh` connects to nothing.

mod pages;

use std::{
    fs,
    time::{Duration, Instant, SystemTime},
};

use loco_rs::{boot::run_task, prelude::*};
use m8r::{
    app::App,
    models::{
        agent_task_runs, errors,
        repos::{self, clone_address, clone_by_hand, Params},
    },
    settings::Settings,
};
use serde_json::json;
use serial_test::serial;

use crate::{
    dotfiles::{read, settle, Origin},
    support::{queue, repo, signed_in, Sandbox},
};

/// The host of the forge that a sandbox stands in for.
const FORGE: &str = "git.example.com";

/// The sandbox's `git`: the real one, which reads an address on `FORGE` as a path under the
/// sandbox's `forge` directory. It notes the environment that a clone got. `first` is what
/// a clone does before that.
fn git(sandbox: &Sandbox, first: &str) {
    let (forge, marks) = (sandbox.path("forge"), sandbox.path("marks"));
    sandbox.tool(
        "git",
        &format!(
            "if [ \"$1\" = clone ]; then\n  env | grep '^GIT_' > {marks}/git.env\n  {first}\nfi\n\
             GIT_CONFIG_COUNT=1\nGIT_CONFIG_KEY_0='url.{forge}/.insteadOf'\n\
             GIT_CONFIG_VALUE_0='git@{FORGE}:'\n\
             export GIT_CONFIG_COUNT GIT_CONFIG_KEY_0 GIT_CONFIG_VALUE_0\n\
             exec /usr/bin/git \"$@\"",
            marks = marks.display(),
            forge = forge.display(),
        ),
    );
}

/// Put the project `name` on the sandbox's forge: a bare repo with a README.
fn project(sandbox: &Sandbox, origin: &Origin, name: &str) {
    let bare = sandbox.path("forge").join(format!("{name}.git"));
    fs::create_dir_all(bare.parent().unwrap()).unwrap();
    let (from, to) = (origin.bare.to_string_lossy(), bare.to_string_lossy());
    origin.git(&sandbox.dir, &["clone", "--quiet", "--bare", &from, &to]);
}

/// Give `sandbox` a forge, with the project `group/project`. Its `ssh` notes what it was
/// asked and connects to nothing, as the real one does with no key that a host takes. So a
/// clone from another host than `FORGE` fails, and reaches nothing.
fn forge(sandbox: &Sandbox) -> Origin {
    let origin = Origin::new(sandbox);
    origin.commit(&[("README", "a repo\n")]);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    git(sandbox, ":");
    sandbox.tool(
        "ssh",
        &format!(
            "echo \"$@\" >> {}/ssh.args\n\
             echo 'git@other.example.com: Permission denied (publickey).' >&2\nexit 255",
            marks.display()
        ),
    );
    project(sandbox, &origin, "group/project");
    origin
}

/// The context of a sandbox whose account is m8r's own, with the repos dir in the sandbox.
async fn managed(boot: &AppContext, sandbox: &Sandbox) -> AppContext {
    let mut ctx = sandbox.context(boot, "cat");
    ctx.config.settings.as_mut().unwrap()["managed"] = json!(true);
    settle(&ctx.db, "", &sandbox.path("git")).await;
    ctx
}

async fn tick(ctx: &AppContext) {
    let vars = loco_rs::task::Vars::default();
    let ticked = run_task::<App>(ctx, Some(&"tick".to_string()), &vars).await;
    ticked.unwrap();
}

fn params(path: &str, url: &str) -> Params {
    Params {
        path: path.to_string(),
        url: url.to_string(),
    }
}

/// What's wrong with the repo at `path`: its open error, or nothing.
async fn wrong(db: &DatabaseConnection, path: &str) -> String {
    let subject = errors::repo(path);
    let open = errors::Model::open_of(db, &subject).await.unwrap();
    open.map(|open| open.message).unwrap_or_default()
}

/// How many times git asked `ssh` for a project.
fn asked(sandbox: &Sandbox) -> usize {
    let args = read(sandbox, "marks/ssh.args");
    args.lines()
        .filter(|line| line.contains("git-upload-pack"))
        .count()
}

#[test]
fn m8r_clones_a_project_from_its_address_over_ssh() {
    for (url, address) in [
        (
            "https://github.com/group/project",
            Some("git@github.com:group/project.git"),
        ),
        (
            "https://git.example.com/group/sub/project",
            Some("git@git.example.com:group/sub/project.git"),
        ),
        // A port in a project's URL is the browser's. SSH has its own.
        (
            "https://git.example.com:8443/group/project",
            Some("git@git.example.com:group/project.git"),
        ),
        ("https://git.example.com", None),
        ("group/project", None),
        ("", None),
    ] {
        assert_eq!(clone_address(url).as_deref(), address, "{url}");
    }
}

#[tokio::test]
#[serial]
async fn a_tick_clones_a_repo_that_has_no_clone_and_its_run_starts_in_it() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("clones-tick");
    let origin = forge(&sandbox);
    let ctx = managed(&boot.app_context, &sandbox).await;
    let (db, settings) = (&ctx.db, Settings::from_context(&ctx).unwrap());
    let dir = sandbox.path("git/group/project");

    // The repo is added by its project alone, and the path is the project's.
    let project = format!("https://{FORGE}/group/project");
    let added = repos::Model::create(db, &settings, &params("", &project)).await;
    assert_eq!(added.unwrap().unwrap().path, "group/project");
    // A run waits for it. Its command prints a file of the clone.
    let command = "cat > /dev/null; cat README";
    let run = queue(db, "review", "group/project", command).await;

    tick(&ctx).await;
    assert!(dir.join(".git").is_dir());
    assert!(!sandbox.path("git/group/project.cloning").exists());
    // A clone that isn't there yet was no error, and the run started in it at that tick.
    let errors = errors::Model::list(db, 100).await.unwrap();
    let of_repo = errors::repo("group/project");
    assert!(!errors.iter().any(|error| error.subject == of_repo));
    let run = agent_task_runs::Model::find(db, run.id).await.unwrap();
    assert_eq!(
        (run.status.as_str(), run.output.as_str()),
        ("done", "a repo\n"),
        "{}",
        run.error
    );
    // The clone is from the project's address over SSH, and git had nobody to ask.
    assert_eq!(
        origin.git(&dir, &["remote", "get-url", "origin"]),
        format!("git@{FORGE}:group/project.git\n")
    );
    let env = read(&sandbox, "marks/git.env");
    let ssh = "GIT_SSH_COMMAND=ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new";
    for line in ["GIT_TERMINAL_PROMPT=0", ssh] {
        assert!(env.lines().any(|said| said == line), "no {line} in {env}");
    }
}

#[tokio::test]
#[serial]
async fn m8r_clones_nothing_where_it_doesnt_manage_its_account() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("clones-not-managed");
    let _origin = forge(&sandbox);
    let ctx = sandbox.context(&boot.app_context, "cat");
    let repos_dir = sandbox.path("git");
    settle(&ctx.db, "", &repos_dir).await;
    let (db, settings) = (&ctx.db, Settings::from_context(&ctx).unwrap());
    let dir = repos_dir.join("group/project");
    let project = format!("https://{FORGE}/group/project");

    // No repo without its clone.
    let added = repos::Model::create(db, &settings, &params("", &project)).await;
    assert_eq!(
        added.unwrap().unwrap_err(),
        format!(
            "A repo is a clone that's there, and {} isn't a directory. A path such as \
             group/project is from the repos dir, {}. One that starts with / or ~ says its \
             whole place.",
            dir.display(),
            repos_dir.display()
        )
    );
    // A repo that lost its clone has its error, and gets no clone.
    let lost = repo(db, "group/project", &project).await;
    tick(&ctx).await;
    assert_eq!(
        wrong(db, "group/project").await,
        format!(
            "The clone isn't there: {} isn't a directory. A run there fails, until you clone \
             the repo there or change its path.",
            dir.display()
        )
    );
    assert!(!dir.exists());
    assert_eq!(read(&sandbox, "marks/git.env"), "");

    // With its clone, a repo needs no path where it has its project's URL.
    fs::create_dir_all(&dir).unwrap();
    assert!(lost.removed(db).await.unwrap().is_ok());
    let added = repos::Model::create(db, &settings, &params("", &project)).await;
    assert_eq!(added.unwrap().unwrap().path, "group/project");
}

#[tokio::test]
#[serial]
async fn a_repo_needs_no_clone_where_m8r_clones() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("clones-model");
    let ctx = managed(&boot.app_context, &sandbox).await;
    let (db, settings) = (&ctx.db, Settings::from_context(&ctx).unwrap());
    let repos_dir = sandbox.path("git");
    let project = format!("https://{FORGE}/group/project");
    let create = |path: &str, url: &str| {
        let params = params(path, url);
        let settings = &settings;
        async move { repos::Model::create(db, settings, &params).await.unwrap() }
    };

    // With no project, there's nothing to clone from.
    assert_eq!(
        create("group/project", "").await.unwrap_err(),
        format!(
            "{} isn't there, and m8r clones a repo from its project: give the project's URL, \
             such as https://git.example.com/group/project. A path such as group/project is \
             from the repos dir, {}.",
            repos_dir.join("group/project").display(),
            repos_dir.display()
        )
    );
    assert_eq!(
        create("group/project", "nonsense").await.unwrap_err(),
        "That isn't the URL of a project on GitHub or GitLab, such as \
         https://git.example.com/group/project."
    );
    let neither = create("", "").await.unwrap_err();
    assert!(
        neither.ends_with("With the URL of its project and no path, the path is the project's."),
        "{neither}"
    );
    // What's at the place and is no directory stays: m8r clones to a place with nothing.
    fs::create_dir_all(repos_dir.join("group")).unwrap();
    fs::write(repos_dir.join("group/file"), "").unwrap();
    let taken = create("group/file", &project).await.unwrap_err();
    assert!(
        taken.starts_with("A repo is a clone that's there, and "),
        "{taken}"
    );
    assert!(repos::Model::list(db).await.unwrap().is_empty());

    // The project is enough, as a remote writes it too. The path can be the repo's own.
    let added = create("", &format!("git@{FORGE}:group/project.git")).await;
    let added = added.unwrap();
    assert_eq!(
        (added.path.as_str(), added.url.as_str()),
        ("group/project", project.as_str())
    );
    let elsewhere = sandbox.path("elsewhere/other");
    let other = format!("https://{FORGE}/group/other");
    let own = create(&elsewhere.to_string_lossy(), &other).await.unwrap();
    assert_eq!(own.path, elsewhere.to_string_lossy());
    // It can change while it has no clone, but it keeps a project to clone from.
    let moved = params("group/moved", &other);
    let own = own.revised(db, &settings, &moved).await.unwrap().unwrap();
    assert_eq!(own.path, "group/moved");
    let no_project = params("group/moved", "");
    let refused = own.revised(db, &settings, &no_project).await.unwrap();
    assert!(
        refused
            .unwrap_err()
            .contains("m8r clones a repo from its project"),
        "a repo with no clone lost its project"
    );

    // A look at the repos, as a tick's: a clone that m8r makes is no error. One that it
    // can't make is.
    let lost = repo(db, "group/lost", "").await;
    repos::Model::check(db, &settings).await.unwrap();
    for path in ["group/project", "group/moved"] {
        assert_eq!(wrong(db, path).await, "", "{path}");
    }
    assert_eq!(
        wrong(db, &lost.path).await,
        format!(
            "The clone isn't there: {} isn't a directory, and the repo has no URL to clone it \
             from. A run there fails, until you give the repo its project's URL, clone it \
             there yourself, or change its path.",
            repos_dir.join("group/lost").display()
        )
    );
}

#[tokio::test]
#[serial]
async fn a_clone_that_fails_is_the_repos_error_until_one_goes_well() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("clones-fail");
    let _origin = forge(&sandbox);
    let ctx = managed(&boot.app_context, &sandbox).await;
    let (db, settings) = (&ctx.db, Settings::from_context(&ctx).unwrap());
    let dir = sandbox.path("git/group/project");
    let part = sandbox.path("git/group/project.cloning");

    // A project on a host that takes no key of the account.
    let other = "https://other.example.com/group/project";
    let added = repos::Model::create(db, &settings, &params("", other)).await;
    let repo = added.unwrap().unwrap();
    let mark = sandbox.path("data/clones").join(repo.id.to_string());
    tick(&ctx).await;
    let said = wrong(db, "group/project").await;
    let start = "m8r couldn't clone it from git@other.example.com:group/project.git: git exited \
                 with status 128: ";
    let end = " m8r tries again in 10 minutes. To clone it yourself, from any address, choose \
               the repo's Clone on the Repos page.";
    assert!(said.starts_with(start), "{said}");
    assert!(
        said.contains("git@other.example.com: Permission denied (publickey)."),
        "{said}"
    );
    assert!(said.ends_with(end), "{said}");
    // ssh was told to ask nothing, and git left nothing behind.
    let args = read(&sandbox, "marks/ssh.args");
    assert!(
        args.starts_with("-o BatchMode=yes -o StrictHostKeyChecking=accept-new "),
        "{args}"
    );
    assert!(
        args.contains("git@other.example.com git-upload-pack"),
        "{args}"
    );
    assert!(!dir.exists() && !part.exists());

    // m8r waits before it tries that clone again.
    let age = |ago: u64| {
        let file = fs::File::options().write(true).open(&mark).unwrap();
        let at = SystemTime::now() - Duration::from_secs(ago * 60);
        file.set_modified(at).unwrap();
    };
    tick(&ctx).await;
    age(9);
    tick(&ctx).await;
    assert_eq!(asked(&sandbox), 1);
    assert_eq!(wrong(db, "group/project").await, said);
    age(11);
    tick(&ctx).await;
    assert_eq!(asked(&sandbox), 2);
    assert_eq!(wrong(db, "group/project").await, said);

    // A repo that changed is another clone: m8r tries it at once. This one goes well, and
    // takes the error back.
    let project = format!("https://{FORGE}/group/project");
    let changed = params("group/project", &project);
    let revised = repo.revised(db, &settings, &changed).await;
    revised.unwrap().unwrap();
    tick(&ctx).await;
    assert_eq!(asked(&sandbox), 2);
    assert!(dir.join("README").exists());
    assert_eq!(wrong(db, "group/project").await, "");
    assert!(!mark.exists());
}

#[tokio::test]
#[serial]
async fn what_a_clone_that_was_cut_off_left_goes_but_not_under_a_terminals_clone() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("clones-cut-off");
    let _origin = forge(&sandbox);
    let ctx = managed(&boot.app_context, &sandbox).await;
    let (db, settings) = (&ctx.db, Settings::from_context(&ctx).unwrap());
    let dir = sandbox.path("git/group/project");
    let part = sandbox.path("git/group/project.cloning");
    let project = format!("https://{FORGE}/group/project");
    let added = repos::Model::create(db, &settings, &params("", &project)).await;
    added.unwrap().unwrap();
    // Half a clone is where git clones to first.
    fs::create_dir_all(part.join(".git")).unwrap();
    fs::write(part.join("half"), "").unwrap();

    // A terminal has a clone in progress: that could be it, so the tick clones nothing.
    let by_hand = clone_by_hand(&settings).unwrap().unwrap();
    tick(&ctx).await;
    assert!(part.join("half").exists() && !dir.exists());
    assert_eq!(wrong(db, "group/project").await, "");
    assert_eq!(read(&sandbox, "marks/git.env"), "");

    // No terminal clones now, so a clone that was cut off left it. It goes, and the clone
    // is whole.
    drop(by_hand);
    tick(&ctx).await;
    assert!(dir.join("README").exists());
    assert!(!dir.join("half").exists() && !part.exists());
}

#[tokio::test]
#[serial]
async fn a_terminal_clones_nothing_while_m8r_clones() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("clones-alone");
    let _origin = forge(&sandbox);
    let ctx = managed(&boot.app_context, &sandbox).await;
    let (db, settings) = (&ctx.db, Settings::from_context(&ctx).unwrap());
    let marks = sandbox.path("marks");
    let project = format!("https://{FORGE}/group/project");
    let added = repos::Model::create(db, &settings, &params("", &project)).await;
    added.unwrap().unwrap();
    // git is slow: it waits for a file, though not for ever.
    let wait = format!(
        "touch {at}/cloning; n=0\n  \
         until test -e {at}/go || [ $n -ge 600 ]; do sleep 0.1; n=$((n+1)); done",
        at = marks.display()
    );
    git(&sandbox, &wait);

    let during = async {
        let started = Instant::now();
        while !marks.join("cloning").exists() && started.elapsed() < Duration::from_secs(60) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // What a terminal's Clone asks for before it starts.
        let by_hand = clone_by_hand(&settings).unwrap();
        fs::write(marks.join("go"), "").unwrap();
        by_hand
    };
    let ((), by_hand) = tokio::join!(tick(&ctx), during);
    assert!(
        by_hand.is_none(),
        "a terminal could clone under m8r's clone"
    );
    assert!(sandbox.path("git/group/project/README").exists());
    // m8r's clone is over, and a terminal clones again.
    assert!(clone_by_hand(&settings).unwrap().is_some());
}

#[tokio::test]
#[serial]
async fn the_repos_page_says_that_a_clone_isnt_there() {
    signed_in(|request, ctx| async move {
        let settings = Settings::from_context(&ctx).unwrap();
        repo(&ctx.db, "/no/such/clone", "https://git.example.com/g/p").await;
        let page = request.get("/repos").await.text();
        assert!(
            page.contains("<small>Its clone isn't there.</small>"),
            "{page}"
        );
        // m8r clones nothing here, so a new repo needs the path of its clone.
        assert!(
            page.contains(r#"placeholder="group/project" aria-label="Path" required>"#),
            "{page}"
        );
        assert!(!page.contains("m8r clones it at the next tick"), "{page}");

        // What a tick says of it is there too.
        repos::Model::check(&ctx.db, &settings).await.unwrap();
        let page = request.get("/repos").await.text();
        assert!(
            page.contains(
                "<small>The clone isn&#39;t there: /no/such/clone isn&#39;t a directory. A run \
                 there fails, until you clone the repo there or change its path.</small>"
            ),
            "{page}"
        );
    })
    .await;
}
