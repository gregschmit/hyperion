//! What m8r listens and talks with: two speech models, each in a container of its own beside
//! m8r's (see "Speech" in the router's README). They speak OpenAI's API over plain HTTP, and
//! ask for no key: only the router and its containers reach them. m8r names them here, and
//! says here how its voice sounds.

use std::time::Duration;

use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    body::Bytes,
    client::conn::http1,
    header::{CONNECTION, CONTENT_TYPE, HOST},
    Request, StatusCode,
};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use tokio::net::TcpStream;

/// The voice that speaks. Kokoro, the model that runs now, has voices with names, and mixes
/// the ones that a plus sign joins. It reads no description.
pub const VOICE: &str = "af_heart+af_bella";

/// How the voice is to sound, in words. A model that makes a voice from a description reads
/// this, and one that has voices with names takes `VOICE`.
pub const INSTRUCTIONS: &str =
    "A kind female voice, clear, an engineer. The voice is a mix of green and pink.";

/// How long a model's answer can be, in bytes: minutes of sound.
const LIMIT: usize = 32 * 1024 * 1024;

/// How long a model gets to answer.
const TIME_LIMIT: Duration = Duration::from_secs(120);

/// What parts a recording from the text around it, where a model reads it as a form.
const BOUNDARY: &str = "m8r-voice-Zt4uQ8nXw2Lr6Jc0";

/// Where the two models listen, each as `host:port`. A test puts its own here.
#[derive(Clone, Debug)]
pub struct Services {
    /// Speech to text.
    pub stt: String,
    /// Text to speech.
    pub tts: String,
}

impl Services {
    /// The containers on hyperion, by the names that the router's DNS gives them.
    #[must_use]
    pub fn hyperion() -> Self {
        Self {
            stt: "stt:8000".to_string(),
            tts: "tts:8000".to_string(),
        }
    }
}

/// Speech, as a model made it: its bytes, and what kind of sound they are.
pub struct Sound {
    pub kind: String,
    pub bytes: Bytes,
}

/// The words in a recording (a WAV file), or why m8r has none.
pub async fn transcribe(services: &Services, wav: &[u8]) -> Result<String, String> {
    let mut form = Vec::with_capacity(wav.len() + 256);
    form.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\n\
             Content-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\n\
             Content-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    form.extend_from_slice(wav);
    form.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    let kind = format!("multipart/form-data; boundary={BOUNDARY}");
    let to = &services.stt;
    let (_, answer) = post(to, "/v1/audio/transcriptions", &kind, form.into()).await?;
    let answer: Value = serde_json::from_slice(&answer)
        .map_err(|err| format!("{to} answered with what isn't JSON: {err}."))?;
    match answer["text"].as_str() {
        Some(text) => Ok(text.trim().to_string()),
        None => Err(format!("{to} answered with no text.")),
    }
}

/// `text` as speech, or why m8r has none.
pub async fn speak(services: &Services, text: &str) -> Result<Sound, String> {
    let asked = json!({
        "input": text,
        "voice": VOICE,
        "instructions": INSTRUCTIONS,
        "response_format": "mp3",
    });
    let to = &services.tts;
    let body = asked.to_string().into();
    let (kind, bytes) = post(to, "/v1/audio/speech", "application/json", body).await?;
    if bytes.is_empty() {
        return Err(format!("{to} answered with no sound."));
    }
    Ok(Sound { kind, bytes })
}

/// Send `body` to `path` at `to`, and give the kind of its answer and the answer. An answer
/// that isn't 200 is an error, with what the model said.
async fn post(to: &str, path: &str, kind: &str, body: Bytes) -> Result<(String, Bytes), String> {
    let exchange = async {
        let tcp = TcpStream::connect(to).await;
        let tcp = tcp.map_err(|err| format!("m8r couldn't connect to {to}: {err}."))?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(tcp))
            .await
            .map_err(|err| format!("{to} didn't answer as a web server: {err}."))?;
        // The connection makes progress only while something runs it.
        tokio::spawn(connection);
        let request = Request::post(path)
            .header(HOST, to)
            .header(CONTENT_TYPE, kind)
            .header(CONNECTION, "close")
            .body(Full::new(body))
            .map_err(|err| format!("m8r couldn't ask {to}: {err}."))?;
        let answer = sender.send_request(request).await;
        let answer = answer.map_err(|err| format!("{to} didn't answer: {err}."))?;
        let status = answer.status();
        let kind = answer.headers().get(CONTENT_TYPE);
        let kind = kind.and_then(|kind| kind.to_str().ok()).unwrap_or_default();
        let kind = kind.to_string();
        let body = Limited::new(answer.into_body(), LIMIT).collect().await;
        let body = body.map_err(|err| format!("{to} answered with more than m8r reads: {err}."))?;
        let body = body.to_bytes();
        if status != StatusCode::OK {
            let said: String = String::from_utf8_lossy(&body).chars().take(300).collect();
            return Err(format!("{to} answered {status}: {}", said.trim()));
        }
        Ok((kind, body))
    };
    match tokio::time::timeout(TIME_LIMIT, exchange).await {
        Ok(answer) => answer,
        Err(_) => Err(format!(
            "{to} didn't answer in {} seconds.",
            TIME_LIMIT.as_secs()
        )),
    }
}
