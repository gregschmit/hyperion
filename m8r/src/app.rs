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
        artifacts, connections, dashboards, errors, oauth_clients, passkeys, repos, runs, sessions,
        settings as record, sign_in_codes, task_repos, tokens, tools, watchlist_items,
    },
    restart::Restart,
    tasks,
    terminals::Terminals,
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
        Ok(ctx)
    }

    async fn before_run(ctx: &AppContext) -> Result<()> {
        ctx.shared_store.insert(Restart::default());
        // After the migrations, and only in the pages' process: a tick never comes here.
        record::start(ctx).await
    }

    async fn serve(app: AxumRouter, ctx: &AppContext, params: &ServeParams) -> Result<()> {
        let restart = ctx.shared_store.get::<Restart>();
        let restart = restart.ok_or_else(|| Error::string("m8r has no way to restart"))?;
        restart.serve::<Self>(app, ctx, params).await
    }

    async fn after_routes(router: AxumRouter, ctx: &AppContext) -> Result<AxumRouter> {
        // Only a process that serves the pages keeps terminals (see `terminals`): a task has
        // none, and can open none.
        ctx.shared_store.insert(Terminals::default());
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
            .add_route(controllers::runs::routes())
            .add_route(controllers::watchlist::routes())
            .add_route(controllers::tasks::routes())
            .add_route(controllers::repos::routes())
            .add_route(controllers::terminals::routes())
            .add_route(controllers::settings::routes())
            .add_route(controllers::tools::routes())
            .add_route(controllers::errors::routes())
            .add_route(controllers::connections::routes())
            .add_route(controllers::oauth::routes())
            .add_route(controllers::api::watchlist_items::routes())
            .add_route(controllers::api::repos::routes())
            .add_route(controllers::api::tasks::routes())
            .add_route(controllers::api::runs::routes())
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
        tasks.register(tasks::update::Update);
        // tasks-inject (do not remove)
    }

    async fn truncate(ctx: &AppContext) -> Result<()> {
        truncate_table(&ctx.db, artifacts::Entity).await?;
        truncate_table(&ctx.db, dashboards::Entity).await?;
        // A passkey's sessions go before it.
        truncate_table(&ctx.db, sessions::Entity).await?;
        truncate_table(&ctx.db, passkeys::Entity).await?;
        truncate_table(&ctx.db, sign_in_codes::Entity).await?;
        truncate_table(&ctx.db, runs::Entity).await?;
        truncate_table(&ctx.db, watchlist_items::Entity).await?;
        truncate_table(&ctx.db, task_repos::Entity).await?;
        // By its path: `tasks` alone is Loco's command-line tasks here.
        truncate_table(&ctx.db, crate::models::tasks::Entity).await?;
        // Last of these: a repo that has items or tasks stays.
        truncate_table(&ctx.db, repos::Entity).await?;
        truncate_table(&ctx.db, tokens::Entity).await?;
        // A client's connections go before it.
        truncate_table(&ctx.db, connections::Entity).await?;
        truncate_table(&ctx.db, oauth_clients::Entity).await?;
        truncate_table(&ctx.db, errors::Entity).await?;
        truncate_table(&ctx.db, tools::Entity).await?;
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
    }
}
