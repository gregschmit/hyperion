//! Shared by the tests: a session and tokens for request tests, and stand-ins for the tools.

pub mod site;

use std::{
    fs,
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use loco_rs::{app::AppContext, prelude::*, TestServer};
use m8r::{
    initializers::access,
    models::{
        agent_task_repos, agent_task_runs, agent_tasks, agents,
        git_items::{self, Forge},
        passkeys, repos, sessions, sign_in_codes, tokens,
    },
    settings::Settings,
};
use serde_json::{json, Value};

/// The categories: an item's URL says which one it's in.
pub const ISSUES: &str = "issues";
pub const REQUESTS: &str = "pull/merge requests";

/// Sign in with a new sign-in code, so the server's later requests carry a session. The
/// server must save cookies (`RequestConfigBuilder::save_cookies`).
pub async fn sign_in(request: &TestServer, ctx: &AppContext) {
    let res = use_code(request, &code(ctx).await).await;
    assert_eq!(res.status_code(), 303, "{}", res.text());
}

/// Give each session that has no passkey one, as if its browser had added it: a session
/// that has a passkey makes sign-in codes. Nothing made this passkey, so it signs nobody in.
pub async fn with_passkey(ctx: &AppContext) -> passkeys::Model {
    let mut row = passkeys::ActiveModel::new();
    row.name = Set("Laptop".into());
    row.credential_id = Set("laptop".into());
    row.credential = Set("{}".into());
    let passkey = row.insert(&ctx.db).await.unwrap();
    sessions::Entity::update_many()
        .filter(sessions::Column::PasskeyId.is_null())
        .col_expr(sessions::Column::PasskeyId, Expr::value(passkey.id))
        .exec(&ctx.db)
        .await
        .unwrap();
    passkey
}

/// A new sign-in code, as it's shown.
pub async fn code(ctx: &AppContext) -> String {
    let secret = &ctx.config.get_jwt_config().unwrap().secret;
    let made = sign_in_codes::Model::create(&ctx.db, secret, None).await;
    made.unwrap()
}

/// Send a sign-in code as the sign-in page's form does.
pub async fn use_code(request: &TestServer, code: &str) -> axum_test::TestResponse {
    request
        .post("/sign_in_codes/use")
        .add_header("sec-fetch-site", "same-origin")
        .form(&[("code", code)])
        .await
}

/// The path and query of a new share link for run `run_id`.
pub fn share_path(ctx: &AppContext, run_id: i64, seconds: u64) -> String {
    let url = Settings::from_context(ctx).unwrap().url;
    let (link, _) = access::share_link(ctx, run_id, seconds).unwrap();
    link.strip_prefix(&url).unwrap().to_string()
}

/// The path and query copied by the Share button on a run page.
pub fn share_from_page<'a>(ctx: &AppContext, page: &'a str) -> &'a str {
    let url = Settings::from_context(ctx).unwrap().url;
    let value = page.split_once(&format!(r#"value="{url}"#)).unwrap().1;
    value.split_once('"').unwrap().0
}

/// A token for the API and the MCP endpoint that covers `scope`.
pub async fn token(ctx: &AppContext, name: &str, scope: &str) -> String {
    let made = tokens::Model::create(&ctx.db, name, scope).await;
    made.unwrap().unwrap()
}

/// The repo whose clone is at `path`, with the project at `url` (blank: none). It skips its
/// form's checks, so the clone needn't be there. One that's there already stays as it is.
pub async fn repo(db: &DatabaseConnection, path: &str, url: &str) -> repos::Model {
    let found = repos::Entity::find()
        .filter(repos::Column::Path.eq(path))
        .one(db)
        .await
        .unwrap();
    if let Some(repo) = found {
        return repo;
    }
    let mut repo = repos::ActiveModel::new();
    repo.path = Set(path.to_string());
    repo.url = Set(url.to_string());
    repo.insert(db).await.unwrap()
}

/// Put what's at `url` on the git items. If m8r has no repo for its project, it gets one
/// first, whose clone isn't there: `/clones/<host>/<project>`.
pub async fn watch(ctx: &AppContext, url: &str) -> git_items::Model {
    let project = Forge::parse(url).unwrap().project;
    let known = repos::Model::of_project(&ctx.db, &project).await.unwrap();
    if known.is_none() {
        let path = project.replace("https://", "/clones/");
        repo(&ctx.db, &path, &project).await;
    }
    let params = git_items::Params {
        url: url.to_string(),
        ..git_items::Params::default()
    };
    let listed = git_items::Model::create(&ctx.db, &params).await;
    listed.unwrap().unwrap().0
}

/// What a task needs, for a test to change: one called `triage` in the clone at `repo`, on
/// weekdays. It names no agent, so it gets the default one (see `task`), and it takes no
/// items.
pub fn task_params(repo: &Path, prompt: &str) -> agent_tasks::Params {
    agent_tasks::Params {
        name: "triage".to_string(),
        repos: (&*repo.to_string_lossy()).into(),
        schedule: "every weekday at 06:00".into(),
        prompt: prompt.to_string(),
        ..agent_tasks::Params::default()
    }
}

/// The agent that a test's tasks get when they name none: `claude`, with the tool's own
/// model and effort, and no prompt. It's the default one. A sandbox's stand-in for
/// `claude` runs the sandbox's own command for it (see `Sandbox::context`).
pub async fn agent(db: &DatabaseConnection) -> agents::Model {
    if let Some(agent) = agents::Model::default(db).await.unwrap() {
        return agent;
    }
    let params = agents::Params {
        name: "claude".to_string(),
        tool: "claude".to_string(),
        ..agents::Params::default()
    };
    agents::Model::create(db, &params).await.unwrap().unwrap()
}

/// An agent that runs `command`: `claude` with the command for its model, which a sandbox's
/// stand-in for `claude` runs in the model's place. It skips its form's checks, which take
/// no model of several words.
pub async fn agent_that_runs(db: &DatabaseConnection, command: &str) -> agents::Model {
    // The default one is there first, so this one isn't it.
    agent(db).await;
    let found = agents::Entity::find()
        .filter(agents::Column::Model.eq(command))
        .one(db)
        .await
        .unwrap();
    if let Some(agent) = found {
        return agent;
    }
    let mut agent = agents::ActiveModel::new();
    agent.name = Set(format!("runs {command}"));
    agent.tool = Set("claude".to_string());
    agent.model = Set(command.to_string());
    agent.insert(db).await.unwrap()
}

/// The line that m8r starts an agent with that runs `command` (see `agent_that_runs`).
pub fn line_of(command: &str) -> String {
    agents::Tool::Claude.line(command, "", None)
}

/// Text as a page shows it: a template escapes what could be HTML.
pub fn shown(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Make the task. Each of its repos that m8r doesn't have yet gets a row first, with no
/// project. A task that names no agent gets the default one.
pub async fn task(ctx: &AppContext, params: &agent_tasks::Params) -> agent_tasks::Model {
    for path in params.repos.iter() {
        if repos::Model::at(&ctx.db, path).await.unwrap().is_none() {
            repo(&ctx.db, path, "").await;
        }
    }
    agent(&ctx.db).await;
    let made = agent_tasks::Model::create(&ctx.db, params).await;
    made.unwrap().unwrap().0
}

/// Queue a run of a task that's made for it: `name` in `repo`, with `command`. The
/// task skips its form's checks, so the repo's clone needn't be there.
pub async fn queue(
    db: &DatabaseConnection,
    name: &str,
    repo: &str,
    command: &str,
) -> agent_task_runs::Model {
    let task = unchecked(db, name, repo, command).await;
    queue_one(db, &task).await
}

/// A task that skips its form's checks: `name` in `repos`, the paths of their clones, one
/// to a line, with an agent that runs `command` (see `agent_that_runs`).
pub async fn unchecked(
    db: &DatabaseConnection,
    name: &str,
    repos: &str,
    command: &str,
) -> agent_tasks::Model {
    let mut task = agent_tasks::ActiveModel::new();
    task.name = Set(name.to_string());
    task.schedule = Set("every day at 06:00".to_string());
    task.agent_id = Set(agent_that_runs(db, command).await.id);
    let task = task.insert(db).await.unwrap();
    for path in repos.lines() {
        let row = agent_task_repos::ActiveModel {
            agent_task_id: Set(task.id),
            repo_id: Set(repo(db, path, "").await.id),
        };
        row.insert(db).await.unwrap();
    }
    task
}

/// Queue the runs of a task, as its time does: one for each of its repos, with no prompt of
/// their own.
pub async fn queue_all(
    db: &DatabaseConnection,
    task: &agent_tasks::Model,
) -> Vec<agent_task_runs::Model> {
    let repos = task.repos(db).await.unwrap();
    agent_task_runs::Model::queue(db, task, &repos, "")
        .await
        .unwrap()
}

/// Ask for a run of a task that has one repo, with `prompt` for the run's own, as "Run" does.
pub async fn ask(
    db: &DatabaseConnection,
    task: &agent_tasks::Model,
    prompt: &str,
) -> agent_task_runs::Model {
    let params = agent_task_runs::Params {
        prompt: prompt.to_string(),
        repos: None,
    };
    let mut queued = agent_tasks::Model::run(db, task.id, &params)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(queued.len(), 1);
    queued.remove(0)
}

/// Queue the run of a task that has one repo.
pub async fn queue_one(
    db: &DatabaseConnection,
    task: &agent_tasks::Model,
) -> agent_task_runs::Model {
    let mut queued = queue_all(db, task).await;
    assert_eq!(queued.len(), 1);
    queued.remove(0)
}

/// Start `run` with `input` for its agent, as a tick does.
pub async fn start(
    db: &DatabaseConnection,
    run: agent_task_runs::Model,
    input: &str,
) -> agent_task_runs::Model {
    let (task, _) = agent_tasks::Model::find(db, run.agent_task_id)
        .await
        .unwrap();
    let repo = repos::Model::find(db, run.repo_id.unwrap()).await.unwrap();
    let agent = agents::Model::find(db, task.agent_id).await.unwrap();
    let line = agent.line(None).unwrap();
    let run = run.into_active_model();
    run.started(db, &task, &repo, &line, input.to_string())
        .await
        .unwrap()
}

/// A directory of stand-in tools, and a shell that finds only them. So a test doesn't depend
/// on the developer's own `gh`, `glab` or login shell.
pub struct Sandbox {
    pub dir: PathBuf,
    /// Stands in for the pages: a tick looks whether a run could reach them.
    pages: TcpListener,
}

impl Sandbox {
    /// A fresh sandbox under `target/`.
    pub fn new(name: &str) -> Self {
        let dir = std::env::current_dir()
            .unwrap()
            .join("target/test-data")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::create_dir_all(dir.join("repo")).unwrap();
        let pages = TcpListener::bind("127.0.0.1:0").unwrap();
        let sandbox = Self { dir, pages };
        // m8r starts every tool as `<shell> -lc <script> <args>`. This one is no login shell,
        // and its PATH holds the stand-ins and the system's basics.
        let bin = sandbox.dir.join("bin");
        sandbox.tool(
            "shell",
            &format!(
                "PATH=\"{}:/usr/bin:/bin\"\nexport PATH\n[ \"$1\" = -lc ] && shift\n\
                 exec /bin/sh -c \"$@\"",
                bin.display()
            ),
        );
        // Nothing of a test goes further than this machine, so no command gets an
        // installer from the network. A test that needs an answer brings its own stand-in.
        sandbox.tool(
            "curl",
            "case \"$*\" in\n*//127.0.0.1[:/]*|*//localhost[:/]*) exec /usr/bin/curl \"$@\" ;;\n\
             esac\necho 'curl: a test reaches no other machine' >&2\nexit 7",
        );
        // No test reaches a host over SSH. m8r clones a repo that has no clone from its
        // forge, where it manages its account, and this `ssh` connects to nothing.
        sandbox.tool("ssh", "echo 'ssh: a test reaches no host' >&2\nexit 255");
        sandbox
    }

    /// Put a stand-in tool on the sandbox's PATH: a shell script.
    pub fn tool(&self, name: &str, script: &str) {
        let path = self.dir.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    pub fn remove_tool(&self, name: &str) {
        fs::remove_file(self.dir.join("bin").join(name)).unwrap();
    }

    pub fn shell(&self) -> String {
        self.dir.join("bin/shell").to_string_lossy().into_owned()
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// A clone for a task to run in: an empty directory.
    pub fn repo(&self) -> PathBuf {
        self.dir.join("repo")
    }

    /// One more clone, for a task that has several.
    pub fn another_repo(&self, name: &str) -> PathBuf {
        let dir = self.dir.join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Serve the app itself where the stand-in for the pages listens, so that a run's agent
    /// can use the API.
    pub fn serve(&self, router: axum::Router) {
        let listener = self.pages.try_clone().unwrap();
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
    }

    /// A port on this host where nothing listens.
    pub fn closed_port(&self) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    }

    /// The app's context, with settings that use this sandbox. Its stand-in for `claude`
    /// runs `agent`, a line for the shell, in place of the tool: so an agent's run is that
    /// command with the run's input on stdin. An agent that has a model runs the model as
    /// its command (see `agent_that_runs`).
    pub fn context(&self, ctx: &AppContext, agent: &str) -> AppContext {
        self.stand_in(agent);
        let mut ctx = ctx.clone();
        ctx.config.settings = Some(self.settings());
        ctx.config.server.binding = "127.0.0.1".to_string();
        ctx.config.server.port = self.pages.local_addr().unwrap().port().into();
        ctx
    }

    /// The stand-in for `claude` that runs `agent` (see `context`).
    pub fn stand_in(&self, agent: &str) {
        self.tool(
            "claude",
            &format!(
                "line={}\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in --model) line=$2; shift ;; esac\n  \
                 shift\ndone\neval \"$line\"",
                m8r::tools::quote(agent)
            ),
        );
    }

    /// The app, booted with settings that use this sandbox, and served where the sandbox's
    /// stand-in for the pages listens. The pages' process starts a session's agent, so a
    /// test of a session needs the app itself with the sandbox's shell, and its agent can
    /// use the API. The stand-in for `claude` is as `context` makes it. The server keeps
    /// cookies.
    pub async fn served(&self, agent: &str) -> (TestServer, AppContext) {
        use loco_rs::{app::Hooks, boot::StartMode, environment::Environment};
        self.stand_in(agent);
        let mut config = m8r::app::App::load_config(&Environment::Test)
            .await
            .unwrap();
        config.settings = Some(self.settings());
        config.server.binding = "127.0.0.1".to_string();
        config.server.port = self.pages.local_addr().unwrap().port().into();
        let boot = m8r::app::App::boot(StartMode::ServerOnly, &Environment::Test, config)
            .await
            .unwrap();
        let router = boot.router.clone().unwrap();
        self.serve(router.clone());
        let server = TestServer::builder().save_cookies().build(router).unwrap();
        (server, boot.app_context.clone())
    }

    fn settings(&self) -> Value {
        json!({
            "url": "http://localhost:5150",
            "shell": self.shell(),
            "run_limit": 1,
            "data": self.path("data"),
            "managed": false,
        })
    }
}

/// A `gh` that knows three issues: 1 is open, 2 is closed, and 3 doesn't exist. While the file
/// `logged-out` is beside it, it refuses like a `gh` with no login.
pub const GH: &str = r#"
if [ -e "$(dirname "$0")/logged-out" ]; then
  echo "gh: To get started with GitHub CLI, please run: gh auth login" >&2
  exit 4
fi
case "$4" in
  repos/o/r/issues/1) echo '{"number": 1, "title": "An open one", "state": "open"}' ;;
  repos/o/r/issues/2) echo '{"number": 2, "title": "A closed one", "state": "closed"}' ;;
  *) echo "gh: Not Found (HTTP 404)" >&2; exit 1 ;;
esac
"#;

/// A `glab` that knows one merged MR and one open issue on any host.
pub const GLAB: &str = r#"
case "$4" in
  projects/g%2Fs%2Fp/merge_requests/7) echo '{"iid": 7, "title": "A merged one", "state": "merged"}' ;;
  projects/g%2Fs%2Fp/issues/8) echo '{"iid": 8, "title": "An opened one", "state": "opened"}' ;;
  *) echo '{"message": "404 Not Found"}' >&2; exit 1 ;;
esac
"#;

/// Run a request test with a session: the server keeps the cookie that a sign-in code gave.
/// Its requests come from m8r's own pages, as a browser says of a form on one of them.
pub async fn signed_in<F, Fut>(callback: F)
where
    F: FnOnce(TestServer, AppContext) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    use loco_rs::testing::request::{request_with_config, RequestConfigBuilder};
    let config = RequestConfigBuilder::new().save_cookies(true).build();
    request_with_config::<m8r::app::App, _, _>(config, |mut request, ctx| async move {
        sign_in(&request, &ctx).await;
        request.add_header("sec-fetch-site", "same-origin");
        callback(request, ctx).await;
    })
    .await;
}

/// Where a redirect goes.
pub fn location(response: &axum_test::TestResponse) -> String {
    response.header("location").to_str().unwrap().to_string()
}
