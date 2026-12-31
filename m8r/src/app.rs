use async_trait::async_trait;
use axum::Router as AxumRouter;
use loco_rs::{
    app::{AppContext, Hooks, Initializer},
    bgworker::Queue,
    boot::{create_app, BootResult, ServeParams, StartMode},
    config::Config,
    controller::AppRoutes,
    db::truncate_table,
    environment::Environment,
    task::Tasks,
    Error, Result,
};
use migration::Migrator;
use std::path::Path;

use crate::{
    controllers, fetch, initializers,
    models::{
        agent_session_turns, agent_sessions, agent_task_repos, agent_task_runs, agents, artifacts,
        connections, dashboards, errors, git_items, oauth_clients, passkeys, repos, sessions,
        settings as record, sign_in_codes, tokens,
    },
    restart::Restart,
    tasks,
    terminals::Terminals,
    turns::Turns,
    voice,
};

pub struct App;
#[async_trait]
impl Hooks for App {
    fn app_name() -> &'static str {
        env!("CARGO_CRATE_NAME")
    }

    fn app_version() -> String {
        format!(
            "{} ({})",
            env!("CARGO_PKG_VERSION"),
            option_env!("BUILD_SHA")
                .or(option_env!("GITHUB_SHA"))
                .unwrap_or("dev")
        )
    }

    async fn boot(
        mode: StartMode,
        environment: &Environment,
        config: Config,
    ) -> Result<BootResult> {
        create_app::<Self, Migrator>(mode, environment, config).await
    }

    async fn after_context(ctx: AppContext) -> Result<AppContext> {
        // In development, the migrator keeps `migration/schema.sql`, for you to read.
        // Production runs from an image, where the file has no place, and a test leaves the
        // file to you.
        if ctx.environment == Environment::Development {
            migration::schema::keep();
        }
        // Where m8r may read an OAuth client's document. A test puts its own here.
        ctx.shared_store.insert(fetch::Policy::web());
        // Where the speech models listen. A test puts its own here too.
        ctx.shared_store.insert(voice::Services::hyperion());
        Ok(ctx)
    }

    async fn before_run(ctx: &AppContext) -> Result<()> {
        ctx.shared_store.insert(Restart::default());
        // After the migrations, and only in the pages' process: a tick never comes here.
        // This process keeps the turns of the sessions, so whatever answered one that's
        // marked as in progress is gone.
        agent_session_turns::Model::fail_running(&ctx.db).await?;
        record::start(ctx).await
    }

    async fn serve(app: AxumRouter, ctx: &AppContext, params: &ServeParams) -> Result<()> {
        let restart = ctx.shared_store.get::<Restart>();
        let restart = restart.ok_or_else(|| Error::string("m8r has no way to restart"))?;
        restart.serve::<Self>(app, ctx, params).await
    }

    async fn after_routes(router: AxumRouter, ctx: &AppContext) -> Result<AxumRouter> {
        // Only a process that serves the pages keeps terminals (see `terminals`): a task has
        // none, and can open none. The same goes for the turns of the sessions (see `turns`).
        ctx.shared_store.insert(Terminals::default());
        ctx.shared_store.insert(Turns::default());
        Ok(router)
    }

    async fn initializers(_ctx: &AppContext) -> Result<Vec<Box<dyn Initializer>>> {
        Ok(vec![
            Box::new(initializers::view_engine::ViewEngineInitializer),
            // Last so the guard covers every route, including static files.
            Box::new(initializers::access::AccessInitializer),
        ])
    }

    fn routes(ctx: &AppContext) -> AppRoutes {
        AppRoutes::empty() // controller routes below
            .add_route(controllers::artifacts::routes())
            .add_route(controllers::dashboards::routes())
            .add_route(controllers::passkeys::routes())
            .add_route(controllers::sessions::routes())
            .add_route(controllers::sign_in_codes::routes())
            .add_route(controllers::agents::routes())
            .add_route(controllers::agent_sessions::routes())
            .add_route(controllers::agent_tasks::routes())
            .add_route(controllers::agent_task_runs::routes())
            .add_route(controllers::git_items::routes())
            .add_route(controllers::repos::routes())
            .add_route(controllers::terminals::routes())
            .add_route(controllers::voice::routes())
            .add_route(controllers::settings::routes())
            .add_route(controllers::tools::routes())
            .add_route(controllers::errors::routes())
            .add_route(controllers::connections::routes())
            .add_route(controllers::oauth::routes())
            .add_route(controllers::api::git_items::routes())
            .add_route(controllers::api::repos::routes())
            .add_route(controllers::api::agents::routes())
            .add_route(controllers::api::agent_sessions::routes())
            .add_route(controllers::api::agent_tasks::routes())
            .add_route(controllers::api::agent_task_runs::routes())
            .add_route(controllers::api::settings::routes())
            .add_route(controllers::api::terminals::routes())
            .add_route(controllers::mcp::routes(ctx))
    }

    async fn connect_workers(_ctx: &AppContext, _queue: &Queue) -> Result<()> {
        Ok(())
    }

    #[allow(unused_variables)]
    fn register_tasks(tasks: &mut Tasks) {
        tasks.register(tasks::code::Code);
        tasks.register(tasks::tick::Tick);
        tasks.register(tasks::token::Token);
        tasks.register(tasks::tokens::Tokens);
        tasks.register(tasks::revoke::Revoke);
        tasks.register(tasks::runs::Runs);
        tasks.register(tasks::output::Output);
        // tasks-inject (do not remove)
    }

    async fn truncate(ctx: &AppContext) -> Result<()> {
        truncate_table(&ctx.db, artifacts::Entity).await?;
        truncate_table(&ctx.db, dashboards::Entity).await?;
        // A passkey's sessions go before it.
        truncate_table(&ctx.db, sessions::Entity).await?;
        truncate_table(&ctx.db, passkeys::Entity).await?;
        truncate_table(&ctx.db, sign_in_codes::Entity).await?;
        truncate_table(&ctx.db, agent_task_runs::Entity).await?;
        truncate_table(&ctx.db, git_items::Entity).await?;
        truncate_table(&ctx.db, agent_task_repos::Entity).await?;
        truncate_table(&ctx.db, crate::models::agent_tasks::Entity).await?;
        // After the tasks that use them, and a session's turns go before it.
        truncate_table(&ctx.db, agent_session_turns::Entity).await?;
        truncate_table(&ctx.db, agent_sessions::Entity).await?;
        truncate_table(&ctx.db, agents::Entity).await?;
        // Last of these: a repo that has items or tasks stays.
        truncate_table(&ctx.db, repos::Entity).await?;
        truncate_table(&ctx.db, tokens::Entity).await?;
        // A client's connections go before it.
        truncate_table(&ctx.db, connections::Entity).await?;
        truncate_table(&ctx.db, oauth_clients::Entity).await?;
        truncate_table(&ctx.db, errors::Entity).await?;
        // The settings record is one row, which is always there.
        record::Model::reset(&ctx.db).await?;
        Ok(())
    }

    async fn seed(_ctx: &AppContext, _base: &Path) -> Result<()> {
        Ok(())
    }

    async fn on_shutdown(ctx: &AppContext) {
        // The terminals end with the pages, each as one that someone closed. Without this,
        // a shell's jobs would go on with no terminal.
        if let Ok(terminals) = Terminals::of(ctx) {
            terminals.close_all().await;
        }
        // An agent that answers in a session ends with the pages too, and its turn says so.
        if let Ok(turns) = Turns::of(ctx) {
            turns.stop_all().await;
        }
    }
}
