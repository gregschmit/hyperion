//! Voice: m8r gives a recording to one speech model and gets its words, and gives text to
//! the other and gets speech. A server on this host stands in for both models.

use std::sync::{Arc, Mutex};

use axum::{
    body::Bytes,
    extract::State,
    http::{header::CONTENT_TYPE, HeaderMap, StatusCode},
    routing::post,
    Json, Router,
};
use m8r::voice::{Services, INSTRUCTIONS, VOICE};
use serde_json::{json, Value};
use serial_test::serial;

use crate::support::{signed_in, Sandbox};

/// What the models were asked: for each request its path, its kind and its body.
type Asked = Arc<Mutex<Vec<(&'static str, String, Bytes)>>>;

fn kind(headers: &HeaderMap) -> String {
    headers[CONTENT_TYPE].to_str().unwrap().to_string()
}

/// Start the stand-in, and say where it listens. `well`: whether the models answer, or
/// fail.
async fn models(asked: Asked, well: bool) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap().to_string();
    let hears = move |State(asked): State<Asked>, headers: HeaderMap, body: Bytes| async move {
        asked
            .lock()
            .unwrap()
            .push(("/v1/audio/transcriptions", kind(&headers), body));
        if well {
            Ok(Json(json!({ "text": " Hello there. " })))
        } else {
            Err((StatusCode::INTERNAL_SERVER_ERROR, "the model fell over"))
        }
    };
    let speaks = |State(asked): State<Asked>, headers: HeaderMap, body: Bytes| async move {
        asked
            .lock()
            .unwrap()
            .push(("/v1/audio/speech", kind(&headers), body));
        (
            [(CONTENT_TYPE, "audio/mpeg")],
            Bytes::from_static(b"a sound"),
        )
    };
    let router = Router::new()
        .route("/v1/audio/transcriptions", post(hears))
        .route("/v1/audio/speech", post(speaks))
        .with_state(asked);
    tokio::spawn(async move { axum::serve(listener, router).await });
    at
}

#[tokio::test]
#[serial]
async fn a_recording_comes_back_as_its_words() {
    signed_in(|request, ctx| async move {
        let asked = Asked::default();
        let at = models(asked.clone(), true).await;
        ctx.shared_store.insert(Services {
            stt: at.clone(),
            tts: at,
        });

        let res = request
            .post("/voice/transcriptions")
            .content_type("audio/wav")
            .bytes(Bytes::from_static(b"RIFF a recording"))
            .await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        assert_eq!(res.json::<Value>(), json!({ "text": "Hello there." }));

        // The model got the recording as a file of a form, as OpenAI's API has it.
        let asked = asked.lock().unwrap();
        let (path, kind, body) = &asked[0];
        assert_eq!(*path, "/v1/audio/transcriptions");
        let boundary = kind.strip_prefix("multipart/form-data; boundary=").unwrap();
        let body = String::from_utf8_lossy(body);
        assert_eq!(
            body,
            format!(
                "--{boundary}\r\n\
                 Content-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\n\
                 Content-Type: audio/wav\r\n\r\n\
                 RIFF a recording\r\n--{boundary}--\r\n"
            )
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn text_comes_back_as_speech_in_the_voice_that_m8r_names() {
    signed_in(|request, ctx| async move {
        let asked = Asked::default();
        let at = models(asked.clone(), true).await;
        ctx.shared_store.insert(Services {
            stt: at.clone(),
            tts: at,
        });

        let res = request
            .post("/voice/speech")
            .json(&json!({ "text": "  The build passed.\n" }))
            .await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        assert_eq!(res.headers()[CONTENT_TYPE], "audio/mpeg");
        assert_eq!(res.headers()["cache-control"], "no-store");
        assert_eq!(res.as_bytes().as_ref(), b"a sound");

        // The model got the text, the voice by its name, and the voice in words.
        let asked = asked.lock().unwrap();
        let (path, kind, body) = &asked[0];
        assert_eq!(
            (*path, kind.as_str()),
            ("/v1/audio/speech", "application/json")
        );
        assert_eq!(
            serde_json::from_slice::<Value>(body).unwrap(),
            json!({
                "input": "The build passed.",
                "voice": VOICE,
                "instructions": INSTRUCTIONS,
                "response_format": "mp3",
            })
        );
        assert!(INSTRUCTIONS.contains("kind female voice"));
        assert!(INSTRUCTIONS.contains("green and pink"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn m8r_says_why_there_is_no_answer() {
    signed_in(|request, ctx| async move {
        let asked = Asked::default();
        let at = models(asked.clone(), false).await;
        let closed = format!("127.0.0.1:{}", Sandbox::new("voice").closed_port());
        ctx.shared_store.insert(Services {
            stt: at.clone(),
            tts: closed.clone(),
        });

        // Nothing to hear, and nothing to say: m8r asks no model.
        let res = request.post("/voice/transcriptions").await;
        assert_eq!(res.status_code(), 422);
        assert_eq!(res.json::<Value>()["error"], "There's no recording.");
        let res = request
            .post("/voice/speech")
            .json(&json!({ "text": " " }))
            .await;
        assert_eq!(res.status_code(), 422);
        assert_eq!(res.json::<Value>()["error"], "There's no text to say.");
        let long = "a".repeat(4001);
        let res = request
            .post("/voice/speech")
            .json(&json!({ "text": long }))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(asked.lock().unwrap().is_empty());

        // A model that fails, and one that isn't there.
        let res = request
            .post("/voice/transcriptions")
            .content_type("audio/wav")
            .bytes(Bytes::from_static(b"RIFF"))
            .await;
        assert_eq!(res.status_code(), 502);
        let why = res.json::<Value>()["error"].as_str().unwrap().to_string();
        assert!(
            why.contains(&at) && why.contains("500") && why.contains("the model fell over"),
            "{why}"
        );
        let res = request
            .post("/voice/speech")
            .json(&json!({ "text": "Hi." }))
            .await;
        assert_eq!(res.status_code(), 502);
        let why = res.json::<Value>()["error"].as_str().unwrap().to_string();
        assert!(
            why.starts_with(&format!("m8r couldn't connect to {closed}")),
            "{why}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_page_gets_the_script_for_voice() {
    signed_in(|request, _ctx| async move {
        let res = request.get("/static/voice.js").await;
        assert_eq!(res.status_code(), 200);
        let script = res.text();
        for part in ["/voice/transcriptions", "/voice/speech", "window.m8rVoice"] {
            assert!(script.contains(part), "{part}");
        }
    })
    .await;
}
