//! Voice, for a session's page: what you said as text, and an answer as speech. The page's
//! script records and plays (`assets/static/voice.js`), and the models are the router's own
//! (see `voice`).

#![allow(clippy::missing_errors_doc)]
use axum::{
    body::Bytes,
    extract::DefaultBodyLimit,
    http::{header, StatusCode},
};
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::voice::{self, Services};

/// How long a recording can be, in bytes: nginx passes no more. A minute of what the page
/// sends is 2 MB.
const MAX_BYTES: usize = 8 * 1024 * 1024;

/// How much text one request turns into speech, in characters. The page sends an answer a
/// few sentences at a time.
const MAX_CHARS: usize = 4000;

/// What the page sends to hear.
#[derive(Debug, Deserialize)]
struct Said {
    text: String,
}

/// Why there's no answer, for the page to show.
fn problem(status: StatusCode, why: &str) -> Result<Response> {
    Ok((status, Json(json!({ "error": why }))).into_response())
}

/// The words in a recording: the body is a WAV file.
#[debug_handler(state = AppContext)]
async fn transcriptions(
    SharedStore(services): SharedStore<Services>,
    recording: Bytes,
) -> Result<Response> {
    if recording.is_empty() {
        return problem(StatusCode::UNPROCESSABLE_ENTITY, "There's no recording.");
    }
    match voice::transcribe(&services, &recording).await {
        Ok(text) => format::json(json!({ "text": text })),
        Err(why) => problem(StatusCode::BAD_GATEWAY, &why),
    }
}

/// Text as speech: the answer is the sound.
#[debug_handler(state = AppContext)]
async fn speech(
    SharedStore(services): SharedStore<Services>,
    Json(said): Json<Said>,
) -> Result<Response> {
    let text = said.text.trim();
    if text.is_empty() {
        return problem(StatusCode::UNPROCESSABLE_ENTITY, "There's no text to say.");
    }
    if text.chars().count() > MAX_CHARS {
        let why = format!("That's more than {MAX_CHARS} characters to say at a time.");
        return problem(StatusCode::UNPROCESSABLE_ENTITY, &why);
    }
    match voice::speak(&services, text).await {
        Ok(sound) => {
            let headers = [
                (header::CONTENT_TYPE, sound.kind),
                (header::CACHE_CONTROL, "no-store".to_string()),
            ];
            Ok((headers, sound.bytes).into_response())
        }
        Err(why) => problem(StatusCode::BAD_GATEWAY, &why),
    }
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/voice")
        .add(
            "/transcriptions",
            post(transcriptions).layer(DefaultBodyLimit::max(MAX_BYTES)),
        )
        .add("/speech", post(speech))
}
