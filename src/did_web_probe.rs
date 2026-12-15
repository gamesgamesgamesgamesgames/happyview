//! Whether one of the instance's domains reaches this instance: the check a
//! did:web host passes before the service identity names it.
//!
//! The probe asks `https://<host>/.well-known/happyview-probe/<nonce>` for
//! the answer this process issued with the nonce. Only this process knows
//! the answer, so a host that routes elsewhere can't give it, even though
//! the nonce is in the URL it was sent.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rand::Rng;

/// How long an issued nonce is answered.
const NONCE_TTL: Duration = Duration::from_secs(60);

/// Why a host that answered isn't this instance.
const SERVED_ELSEWHERE: &str = "it is served by something else: its DNS may point at another server or through a proxy such as Cloudflare's";

/// How long the probe waits for the host.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

fn issued() -> &'static Mutex<HashMap<String, (String, Instant)>> {
    static ISSUED: OnceLock<Mutex<HashMap<String, (String, Instant)>>> = OnceLock::new();
    ISSUED.get_or_init(Default::default)
}

fn random_hex() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// A new nonce and the answer to it.
fn issue() -> (String, String) {
    let (nonce, answer) = (random_hex(), random_hex());
    let mut issued = issued().lock().unwrap_or_else(|e| e.into_inner());
    issued.retain(|_, (_, at)| at.elapsed() < NONCE_TTL);
    issued.insert(nonce.clone(), (answer.clone(), Instant::now()));
    (nonce, answer)
}

fn forget(nonce: &str) {
    issued()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(nonce);
}

/// GET /.well-known/happyview-probe/{nonce}: the answer to a nonce this
/// process issued in the last minute, or 404.
pub async fn answer(Path(nonce): Path<String>) -> Response {
    let issued = issued().lock().unwrap_or_else(|e| e.into_inner());
    match issued.get(&nonce) {
        Some((answer, at)) if at.elapsed() < NONCE_TTL => answer.clone().into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Whether `base_url` (a domain's URL, with any base path) reaches this
/// instance; the reason when it doesn't, in a sentence for the operator.
pub async fn reaches_this_instance(
    base_url: &str,
    host: &str,
    user_agent: &str,
) -> Result<(), String> {
    let (nonce, expected) = issue();
    let url = format!(
        "{}/.well-known/happyview-probe/{nonce}",
        base_url.trim_end_matches('/')
    );
    let result = probe(&url, &expected, user_agent).await;
    forget(&nonce);
    result.map_err(|why| format!("{host} doesn't reach this instance yet ({why})."))
}

async fn probe(url: &str, expected: &str, user_agent: &str) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(user_agent)
        .timeout(PROBE_TIMEOUT)
        .build()
        .map_err(|e| format!("could not build a client: {e}"))?;
    let response = client.get(url).send().await.map_err(|e| {
        if e.is_timeout() {
            "no answer within 5 seconds".to_string()
        } else if e.is_connect() {
            "could not connect: check that its DNS points straight at this instance's server, not through a proxy such as Cloudflare's, and that its certificate is issued".to_string()
        } else {
            "the request failed".to_string()
        }
    })?;
    if !response.status().is_success() {
        return Err(format!(
            "it answered {}; a proxy in front of it, such as Cloudflare's, can do that",
            response.status().as_u16()
        ));
    }
    // An answer is 32 hex characters; anything much longer isn't one.
    let body = crate::http_retry::read_limited(response, 256)
        .await
        .map_err(|_| SERVED_ELSEWHERE.to_string())?;
    if String::from_utf8_lossy(&body).trim() != expected {
        return Err(SERVED_ELSEWHERE.to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_an_issued_nonce_is_answered_and_only_until_forgotten() {
        let (nonce, expected) = issue();
        let response = answer(Path(nonce.clone())).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(body, expected.as_bytes());
        forget(&nonce);
        assert_eq!(answer(Path(nonce)).await.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            answer(Path("unknown".into())).await.status(),
            StatusCode::NOT_FOUND
        );
    }
}
