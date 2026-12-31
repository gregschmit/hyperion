#![allow(clippy::missing_errors_doc)]
use std::convert::Infallible;

use axum::{
    http::HeaderMap,
    response::sse::{KeepAlive, Sse},
};
use futures_util::{stream, StreamExt};
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::json;

use super::{agent_task_runs::RECHECK, saved};
use crate::{
    controllers::agent_sessions::{answer, begin, halt},
    follow::Watch,
    initializers::access,
    models::{
        agent_session_turns as turns,
        agent_sessions::{Model, Params, Reply},
    },
    views::api,
};

/// How many sessions a list holds, unless it asks for fewer.
pub const SESSIONS: u64 = 50;

/// What a caller covers to read a session.
const RESOURCE: &str = "agent_sessions";

#[derive(Debug, Deserialize)]
pub struct Filter {
    pub agent_id: i64,
    pub limit: Option<u64>,
}

/// The latest sessions of the agent `agent_id`, newest first.
#[debug_handler]
pub async fn list(State(ctx): State<AppContext>, Query(filter): Query<Filter>) -> Result<Response> {
    let limit = filter.limit.unwrap_or(SESSIONS).min(SESSIONS);
    let sessions = Model::of_agent(&ctx.db, filter.agent_id, limit).await?;
    format::json(sessions.iter().map(api::session).collect::<Vec<_>>())
}

/// One session, with its turns.
async fn whole(ctx: &AppContext, id: i64) -> Result<Response> {
    let session = Model::find(&ctx.db, id).await?;
    let turns = turns::Model::of_session(&ctx.db, id).await?;
    format::json(api::session_whole(&session, &turns))
}

#[debug_handler]
pub async fn show(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    whole(&ctx, id).await
}

/// Start a session: with the agent `agent_id`, or with the default one, in the clone of the
/// repo `repo_id`, or in the directory of the clones. Its agent starts at once, and the
/// answer is the session with its first turn, which is in progress.
#[debug_handler]
pub async fn create(State(ctx): State<AppContext>, Json(params): Json<Params>) -> Result<Response> {
    match begin(&ctx, &params).await? {
        Ok(session) => whole(&ctx, session.id).await,
        Err(problem) => bad_request(problem),
    }
}

/// Reply in the session. Its agent starts at once, and the answer is the new turn, which
/// is in progress.
#[debug_handler]
pub async fn reply(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(reply): Json<Reply>,
) -> Result<Response> {
    saved(answer(&ctx, id, &reply.prompt).await?, api::turn)
}

/// Stop the session's agent, if it's answering. The answer is the session as it is then.
#[debug_handler]
pub async fn stop(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    Model::find(&ctx.db, id).await?;
    halt(&ctx, id).await?;
    whole(&ctx, id).await
}

#[debug_handler]
pub async fn remove(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    saved(Model::remove(&ctx.db, id).await?, |()| json!({}))
}

/// What the agent of a turn says and does, as it comes: a stream of events that lasts until
/// the turn is over, as a run's does (see `agent_task_runs::output`). The session's page
/// shows them.
#[debug_handler]
pub async fn output(
    State(ctx): State<AppContext>,
    Path((id, turn_id)): Path<(i64, i64)>,
    headers: HeaderMap,
) -> Result<Response> {
    let turn = turns::Model::find(&ctx.db, turn_id).await?;
    if turn.agent_session_id != id {
        return not_found();
    }
    let watch = Watch::of_turn(&ctx, &turn)?;
    let events = stream::unfold(watch, |mut watch| async move {
        let change = watch.next().await?;
        Some((
            Ok::<_, Infallible>(super::agent_task_runs::event(change)),
            watch,
        ))
    });
    let refused = {
        let ctx = ctx.clone();
        async move { access::until_refused(&ctx, &headers, RESOURCE, RECHECK).await }
    };
    let events = events.take_until(refused);
    // nginx holds an answer back until it has a lot of it, unless the answer says not to.
    let headers = [("x-accel-buffering", "no")];
    let events = Sse::new(events).keep_alive(KeepAlive::default());
    Ok((headers, events).into_response())
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/api/agent_sessions")
        .add("/", get(list))
        .add("/", post(create))
        .add("/{id}", get(show))
        .add("/{id}", delete(remove))
        .add("/{id}/turns", post(reply))
        .add("/{id}/stop", post(stop))
        .add("/{id}/turns/{turn_id}/output", get(output))
}
