#![allow(clippy::missing_errors_doc)]
use std::{convert::Infallible, future, time::Duration};

use axum::{
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
    Extension,
};
use futures_util::{stream, StreamExt};
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::{
    follow::{Change, Watch},
    initializers::access::{self, Caller},
    models::agent_task_runs::Model,
    views::{api, markdown},
};

/// How many runs a list holds, unless it asks for fewer.
pub const RUNS: u64 = 50;

/// What a caller covers to read a run.
const RESOURCE: &str = "agent_task_runs";

/// How often m8r asks the guard again whether a stream's caller may still have it.
pub const RECHECK: Duration = Duration::from_secs(5);

#[derive(Debug, Deserialize)]
pub struct Filter {
    pub limit: Option<u64>,
}

/// The latest runs, newest first: the queue and the history.
#[debug_handler]
pub async fn list(State(ctx): State<AppContext>, Query(filter): Query<Filter>) -> Result<Response> {
    let limit = filter.limit.unwrap_or(RUNS).min(RUNS);
    let runs = Model::recent(&ctx.db, limit).await?;
    format::json(runs.iter().map(api::run).collect::<Vec<_>>())
}

/// One run, with its own prompt, its input and what it printed.
#[debug_handler]
pub async fn show(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    format::json(api::run_whole(&Model::find(&ctx.db, id).await?))
}

/// What a run prints, as it comes: a stream of events (`text/event-stream`) that lasts until
/// the run is over. The run's page shows them. Each event has a name, and JSON for its data:
///
/// - `start`: what came before no longer holds, and all of it comes anew. The first event.
/// - `raw`: `text`, which is more of the text as it was written.
/// - `step`: a step that's new, or that changed. Its `id`, the step as `html`, whether it's
///   a `tool` that the agent used, and whether it's still `open`: the agent is writing it.
/// - `started`: the run is in progress. Once: when a run that waited starts, or after the
///   first events of a run that had started before.
/// - `over`: the run is over. The last event.
///
/// The guard let the caller in when the stream started. What it went by can end while the
/// stream is open: a session does, and a token can be revoked. The stream then ends too,
/// with no `over` (see `access::until_refused`). A guest's stream is the one that its link
/// was for, and lasts as long as its run.
#[debug_handler]
pub async fn output(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Extension(caller): Extension<Caller>,
    headers: HeaderMap,
) -> Result<Response> {
    let run = Model::find(&ctx.db, id).await?;
    let watch = Watch::new(&ctx, &run)?;
    let events = stream::unfold(watch, |mut watch| async move {
        let change = watch.next().await?;
        Some((Ok::<_, Infallible>(event(change)), watch))
    });
    let refused = {
        let ctx = ctx.clone();
        async move {
            if caller.is_guest() {
                return future::pending().await;
            }
            access::until_refused(&ctx, &headers, RESOURCE, RECHECK).await;
        }
    };
    let events = events.take_until(refused);
    // nginx holds an answer back until it has a lot of it, unless the answer says not to.
    let headers = [("x-accel-buffering", "no")];
    let events = Sse::new(events).keep_alive(KeepAlive::default());
    Ok((headers, events).into_response())
}

/// The event that tells a page of a change.
pub(super) fn event(change: Change) -> Event {
    let (name, data) = match change {
        Change::Start => ("start", json!({})),
        Change::Raw(text) => ("raw", json!({ "text": text })),
        Change::Step {
            id,
            source,
            tool,
            open,
        } => {
            let html = markdown::render(&source);
            let step = json!({ "id": id, "html": html, "tool": tool, "open": open });
            ("step", step)
        }
        Change::Started => ("started", json!({})),
        Change::Over => ("over", json!({})),
    };
    Event::default().event(name).data(data.to_string())
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/api/agent_task_runs")
        .add("/", get(list))
        .add("/{id}", get(show))
        .add("/{id}/output", get(output))
}
