#![allow(clippy::missing_errors_doc)]
use std::{sync::Arc, time::Duration};

use axum::{
    body::Bytes,
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    http::HeaderMap,
};
use futures_util::{SinkExt, StreamExt};
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::json;
use tokio::time::{interval_at, Instant};

use crate::{
    initializers::access,
    terminals::{Output, Size, Terminal, Terminals},
};

/// What a caller must cover to have a terminal (see `tokens::covers`).
const RESOURCE: &str = "terminals";

/// How often m8r sends a ping. A terminal can say nothing for hours, and a proxy ends a
/// connection that says nothing for long enough: nginx after a minute, where its site
/// gives it no other time.
const KEEPALIVE: Duration = Duration::from_secs(20);

/// How often m8r asks again whether a page that says nothing may still have the terminal.
pub const RECHECK: Duration = Duration::from_secs(5);

/// The most that a page sends in one message, in bytes. The page's script sends what
/// someone typed or pasted in parts.
pub const MESSAGE: usize = 64 * 1024;

/// What a page says in a text message.
#[derive(Deserialize)]
#[serde(untagged)]
enum Said {
    /// How big the page shows the terminal.
    Size(Size),
    /// What the page's terminal answered to something that a program asked of it, and the
    /// question's place in what the terminal printed (see `Terminal::answer`).
    Answer { answer: String, at: u64 },
}

/// A terminal's WebSocket, which the terminal's page opens. Each page that shows the
/// terminal has one.
///
/// m8r sends what the terminal prints as binary messages, each the next part of it, and
/// two events as text, each as JSON:
///
/// - `{"event": "start", "at": 0}`: what came before no longer holds, and what follows
///   starts anew, at the start of the scrollback. `at` is how many bytes the terminal had
///   printed before that start. The first message. It comes again to a page that fell
///   behind by more than the scrollback.
/// - `{"event": "ended", "exit_status": 0}`: the terminal's process has ended. The status is
///   null if a signal killed it. The last message.
///
/// The page sends what someone typed as binary messages, and two things as text: its size,
/// `{"rows": 24, "cols": 80}`, and what its terminal answered by itself to something that a
/// program asked of it, `{"answer": "…", "at": 12}`. This `at` is the question's place: how
/// many bytes the terminal had printed before the last ESC byte of the question, counted
/// on from the `at` of `start`. So each page gives a question the same place. m8r takes the
/// first answer to a question (see `Terminal::answer`), so a program gets one answer
/// whatever the number of pages.
///
/// The guard let the page in. What it went by can end while the socket is open: a session
/// does, and a token can be revoked. So m8r asks the guard again before it takes anything
/// from the page, and every `RECHECK` at least, and ends the socket when the answer is no.
/// It also asks at once when a session ends, so a sign-out ends that session's sockets with
/// no wait (see `access::until_refused`).
///
/// What someone types is a use of the session that opened the socket, as a request is. A
/// socket that's only open is none: a page that nobody types in doesn't keep its session.
#[debug_handler]
pub async fn socket(
    State(ctx): State<AppContext>,
    Path(id): Path<String>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response> {
    let terminal = Terminals::of(&ctx)?.find(&id).ok_or(Error::NotFound)?;
    let upgrade = upgrade.max_message_size(MESSAGE).max_frame_size(MESSAGE);
    let page = Page { ctx, headers };
    Ok(upgrade.on_upgrade(move |socket| attached(socket, terminal, page)))
}

/// Whoever opened a socket: what the guard went by to let them in.
struct Page {
    ctx: AppContext,
    headers: HeaderMap,
}

impl Page {
    /// Whether the guard would let them in now.
    async fn allowed(&self) -> bool {
        access::covers_now(&self.ctx, &self.headers, RESOURCE).await
    }

    /// The same, for what someone typed: on a session, that's a use of it.
    async fn typed(&self) -> bool {
        access::uses_now(&self.ctx, &self.headers, RESOURCE).await
    }
}

/// Serve one page that shows the terminal, until either side ends, or until whoever opened
/// the socket may no longer have it. What the terminal prints and what the page sends go on
/// by themselves: a terminal that reads nothing still shows what it prints.
async fn attached(socket: WebSocket, terminal: Arc<Terminal>, page: Page) {
    let (mut sink, mut stream) = socket.split();
    let mut attachment = terminal.attach();
    let number = attachment.page();
    let printed = async {
        let mut keepalive = interval_at(Instant::now() + KEEPALIVE, KEEPALIVE);
        loop {
            let message = tokio::select! {
                output = attachment.next() => match output {
                    Some(output) => message(output),
                    None => break,
                },
                _ = keepalive.tick() => Message::Ping(Bytes::new()),
            };
            if sink.send(message).await.is_err() {
                break;
            }
        }
    };
    let typed = async {
        while let Some(Ok(message)) = stream.next().await {
            let said = match message {
                Message::Close(_) => break,
                Message::Ping(_) | Message::Pong(_) => continue,
                said => said,
            };
            let allowed = match &said {
                Message::Binary(_) => page.typed().await,
                _ => page.allowed().await,
            };
            if !allowed {
                break;
            }
            match said {
                // A terminal that has ended takes nothing. The socket stays all the same:
                // the page still gets the last of what the terminal printed, and its end.
                Message::Binary(bytes) => {
                    terminal.write(bytes.into()).await;
                }
                Message::Text(text) => match serde_json::from_str(&text) {
                    Ok(Said::Size(size)) => terminal.resize(size),
                    Ok(Said::Answer { answer, at }) => {
                        terminal.answer(number, at, answer.into()).await;
                    }
                    Err(_) => {}
                },
                _ => {}
            }
        }
    };
    let refused = access::until_refused(&page.ctx, &page.headers, RESOURCE, RECHECK);
    tokio::select! {
        () = printed => {}
        () = typed => {}
        () = refused => {}
    }
    let _ = sink.close().await;
}

/// The message that tells a page what an attachment gave.
fn message(output: Output) -> Message {
    let event = |event: serde_json::Value| Message::Text(event.to_string().into());
    match output {
        Output::Start(at) => event(json!({ "event": "start", "at": at })),
        Output::Printed(bytes) => Message::Binary(bytes.into()),
        Output::Ended(exit_status) => {
            event(json!({ "event": "ended", "exit_status": exit_status }))
        }
    }
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/api/terminals")
        .add("/{id}/socket", get(socket))
}
