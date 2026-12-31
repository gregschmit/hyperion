//! "Restart m8r", on the Settings page: the pages' process ends cleanly, and what keeps m8r
//! up starts it again. In the container that's the whole container, whose entrypoint then
//! gives the account the name that the settings record has.
//!
//! A clean end is exit status 0. So what keeps m8r up must start it again after any end, and
//! not only after a failure.
//!
//! A start applies some of the settings record: the username, the FQDN and the memory limit.
//! A save that changes one of them asks for the restart too.

use std::{
    fs,
    future::Future,
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::Router as AxumRouter;
use loco_rs::{
    app::Hooks,
    boot::{shutdown_signal, ServeParams},
    prelude::*,
};
use tokio::sync::watch;

use crate::{
    models::{agent_session_turns, agent_task_runs, settings::Saved, Checked},
    settings::Settings,
    tasks::tick,
};

/// How long the connections that are open get to end, once the pages are told to stop or a
/// restart is asked for. One that stays open, such as a page that waits for a run's output,
/// must not keep m8r up.
const GRACE: Duration = Duration::from_secs(5);

/// Whether the pages' process has a restart before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pending {
    /// None.
    No,
    /// A restart that's asked for: the process ends when the answers are out.
    Now,
    /// A change of the settings record that needs a restart, which a run in progress held.
    Waits,
}

impl Pending {
    /// The API's word for it: blank, `now` or `waits`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::No => "",
            Self::Now => "now",
            Self::Waits => "waits",
        }
    }
}

/// The way to ask the pages' process to end. It's in the app's shared store, where the
/// Settings page finds it.
#[derive(Clone)]
pub struct Restart {
    asked: watch::Sender<bool>,
    /// Whether this process has the run lock. One caller at a time takes it.
    kept: Arc<Mutex<bool>>,
    /// A change of the settings record waits for a restart. It does until the process ends:
    /// every start applies the record.
    waits: Arc<AtomicBool>,
    grace: Duration,
}

impl Default for Restart {
    fn default() -> Self {
        Self::new(GRACE)
    }
}

impl Restart {
    /// One that gives open connections `grace` to end.
    #[must_use]
    pub fn new(grace: Duration) -> Self {
        Self {
            asked: watch::Sender::new(false),
            kept: Arc::default(),
            waits: Arc::default(),
            grace,
        }
    }

    /// Whether a restart was asked for.
    #[must_use]
    pub fn is_asked(&self) -> bool {
        *self.asked.borrow()
    }

    /// Ask the pages' process to end, or say why it stays up. It stays up where nothing
    /// would start it again, while an agent answers in a session, and while a tick has a
    /// run in progress, or what comes before a run (see `tasks::tick`), which a restart
    /// would end.
    ///
    /// # Errors
    /// When the query fails, or the run lock can't be taken.
    pub async fn ask(&self, db: &DatabaseConnection, settings: &Settings) -> Result<Checked<()>> {
        if !settings.managed {
            return Ok(Err(
                "m8r restarts itself only where it manages its account (M8R_MANAGED). Here, \
                 nothing would start it again."
                    .to_string(),
            ));
        }
        // This process has the agents that answer in the sessions, and it ends them when it
        // ends.
        if let Some(turn) = agent_session_turns::Model::running(db).await?.first() {
            return Ok(Err(format!(
                "An agent is answering in session {}, and a restart would end that. Restart \
                 m8r when nothing is in progress.",
                turn.agent_session_id
            )));
        }
        if self.take_lock(settings)? {
            return Ok(Ok(()));
        }
        // The lock is what's true, and the rows only name the runs.
        let running = agent_task_runs::Model::running(db).await?;
        let runs: Vec<String> = running
            .iter()
            .map(|run| format!("{} ({})", run.id, run.name))
            .collect();
        let why = match runs.as_slice() {
            [] => "m8r sets its account up, clones a repo or updates the account's \
                   environment, and a restart would end that."
                .to_string(),
            [run] => format!("Run {run} is in progress, and a restart would end it."),
            runs => format!(
                "Runs {} are in progress, and a restart would end them.",
                runs.join(", ")
            ),
        };
        Ok(Err(format!(
            "{why} Restart m8r when nothing is in progress."
        )))
    }

    /// What restart the process has before it: one that's asked for, or one that a change
    /// of the settings record waits for.
    #[must_use]
    pub fn pending(&self) -> Pending {
        if self.is_asked() {
            return Pending::Now;
        }
        if self.waits.load(Ordering::Relaxed) {
            return Pending::Waits;
        }
        Pending::No
    }

    /// After a save of the settings record: where the save changed what a start applies,
    /// ask for the restart. A run in progress keeps m8r up, and the change then waits for
    /// the developer to restart m8r.
    ///
    /// A save that changed nothing of that asks for nothing, even while another change
    /// waits. Nor does one where m8r manages no account: nothing reads those fields there.
    ///
    /// # Errors
    /// As `ask`.
    pub async fn after_save(&self, ctx: &AppContext, saved: &Saved) -> Result<Pending> {
        let settings = Settings::from_context(ctx)?;
        if !saved.needs_restart || !settings.managed {
            return Ok(self.pending());
        }
        if self.ask(&ctx.db, &settings).await?.is_err() {
            self.waits.store(true, Ordering::Relaxed);
        }
        Ok(self.pending())
    }

    /// Take the run lock, and say that a restart is asked for. False when a tick holds the
    /// lock: it does for as long as its runs take.
    fn take_lock(&self, settings: &Settings) -> Result<bool> {
        if !self.keep_lock(settings)? {
            return Ok(false);
        }
        self.asked.send_replace(true);
        Ok(true)
    }

    /// Take the run lock for the rest of the process's life, or say that a tick holds it.
    /// One caller at a time, so that two that ask together both hear that the process has
    /// it.
    ///
    /// The process has the lock from then until it's gone: no tick starts a run that the
    /// end of the process would end.
    fn keep_lock(&self, settings: &Settings) -> Result<bool> {
        let mut kept = self.kept.lock().map_err(|_| Error::InternalServerError)?;
        if *kept {
            return Ok(true);
        }
        fs::create_dir_all(&settings.data)?;
        let Some(lock) = tick::lock(&settings.lock_file())? else {
            return Ok(false);
        };
        // Never closed, so the lock goes with the process and no sooner. This value goes
        // first, with the app's context. A tick that a scheduler in this process started
        // would then take a free lock and start its runs, and the process waits for them.
        std::mem::forget(lock);
        *kept = true;
        Ok(true)
    }

    /// The process is told to stop, and nobody asked m8r first. A scheduler in this process
    /// starts no tick from now on: Loco ends it at the same signal. A tick that it started
    /// a moment ago is a process of its own, and can still come to the run lock while the
    /// open connections get their grace. So the lock is taken now: that tick starts no run
    /// that the end of this process would end.
    ///
    /// A tick that has runs in progress keeps the lock, and the stop goes on.
    fn told(&self, ctx: &AppContext) {
        let kept = Settings::from_context(ctx).and_then(|settings| self.keep_lock(&settings));
        match kept {
            Ok(true) => {}
            Ok(false) => tracing::info!("a tick has runs in progress, and keeps the run lock"),
            Err(err) => tracing::warn!(err = err.to_string(), "m8r stops without the run lock"),
        }
    }

    /// Resolves when a restart is asked for.
    async fn asked(&self) {
        let mut asked = self.asked.subscribe();
        // This holds the sender, so the wait can't fail.
        let _ = asked.wait_for(|asked| *asked).await;
    }

    /// Serve the app as Loco does, until the process is told to stop, or a restart is asked
    /// for. From then on no tick starts a run. The requests in progress get their answers,
    /// and a connection that's still open when the grace is over is cut.
    ///
    /// It gives `Ok` after a restart too, and the process then ends with exit status 0.
    ///
    /// # Errors
    /// When the address can't be bound, or the server fails.
    pub async fn serve<H: Hooks>(
        self,
        app: AxumRouter,
        ctx: &AppContext,
        params: &ServeParams,
    ) -> Result<()> {
        self.serve_until::<H>(app, ctx, params, shutdown_signal())
            .await
    }

    /// Serve the app until `told` resolves, which is the process being told to stop, or
    /// until a restart is asked for. A test gives a `told` of its own.
    ///
    /// # Errors
    /// When the address can't be bound, or the server fails.
    pub async fn serve_until<H: Hooks>(
        self,
        app: AxumRouter,
        ctx: &AppContext,
        params: &ServeParams,
        told: impl Future<Output = ()> + Send + 'static,
    ) -> Result<()> {
        let address = format!("{}:{}", params.binding, params.port);
        let listener = tokio::net::TcpListener::bind(&address).await?;
        let (ctx, restart) = (ctx.clone(), self.clone());
        // The grace starts when the pages stop, whichever of the two stops them.
        let stopping = watch::Sender::new(false);
        let stops = stopping.clone();
        let served = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            // Whoever asked for a restart has the run lock. A stop takes it here, before the
            // grace starts.
            tokio::select! {
                () = told => restart.told(&ctx),
                () = restart.asked() => {}
            }
            tracing::info!("shutting down...");
            stops.send_replace(true);
            H::on_shutdown(&ctx).await;
        });
        let late = async {
            let mut stopping = stopping.subscribe();
            // This holds the sender, so the wait can't fail.
            let _ = stopping.wait_for(|stopping| *stopping).await;
            tokio::time::sleep(self.grace).await;
        };
        tokio::select! {
            served = async { served.await } => Ok(served?),
            () = late => Ok(()),
        }
    }
}
