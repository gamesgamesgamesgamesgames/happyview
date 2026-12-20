use std::sync::OnceLock;
use std::time::Duration;

use atrium_xrpc::HttpClient;

static SHARED_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// How long to wait for TCP + TLS to a stranger's PDS before giving up.
/// A host that hasn't completed a handshake by now is not about to serve us.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Inactivity timeout applied to each read, deliberately *not* a total-request
/// timeout: the shared client also streams blobs, which can legitimately take
/// far longer than any fixed budget. This kills a connection that stops
/// producing bytes without capping how long an honest transfer may run.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Build the shared outbound HTTP client.
///
/// `reqwest::Client::new()` has *no* connect timeout and *no* read timeout, so a
/// host that black-holes packets (rather than refusing them) holds its caller
/// until the OS TCP timeout — roughly two minutes on Linux. Backfill resolves
/// up to 100 DIDs concurrently against domains that have often expired, so
/// without these the pipeline stalls on hosts that will never answer.
pub fn build_http_client(user_agent: &str) -> reqwest::Client {
    client_with_timeouts(CONNECT_TIMEOUT, READ_TIMEOUT, user_agent)
}

/// Initialise the process-wide outbound client. Call once, from `main`.
///
/// Returns the client so the caller can use it directly rather than going
/// back through `shared_client()`.
pub fn init_shared_client(user_agent: &str) -> reqwest::Client {
    let client = build_http_client(user_agent);
    let _ = SHARED_CLIENT.set(client.clone());
    client
}

/// The process-wide outbound client.
///
/// Falls back to a default-User-Agent client when `init_shared_client` was
/// never called — which happens in tests. The fallback exists so that no call
/// site can ever silently obtain a client with no timeouts: getting the
/// configured one must be the path of least resistance.
pub fn shared_client() -> &'static reqwest::Client {
    SHARED_CLIENT.get_or_init(|| build_http_client(&crate::version::user_agent()))
}

/// The shared client's settings with redirects disabled, for callers that
/// vet a host before sending and must not let a redirect carry the request
/// past that check.
pub fn build_no_redirect_client(user_agent: &str) -> reqwest::Client {
    client_builder_with_timeouts(CONNECT_TIMEOUT, READ_TIMEOUT, user_agent)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("failed to build HTTP client")
}

/// The shared client's settings, screened by the policy installed for
/// plugins' own requests (`crate::outbound::Source::Plugins`), which may
/// exempt hosts nothing else is allowed to reach. Only the requests a plugin
/// or script names itself go through this; `follow_redirects` picks between
/// the shared client's redirect handling and none.
pub fn build_plugin_client(user_agent: &str, follow_redirects: bool) -> reqwest::Client {
    let builder = crate::outbound::screened(
        base_builder(CONNECT_TIMEOUT, READ_TIMEOUT, user_agent),
        crate::outbound::Source::Plugins,
        follow_redirects.then_some(10),
    );
    let builder = if follow_redirects {
        builder
    } else {
        builder.redirect(reqwest::redirect::Policy::none())
    };
    builder.build().expect("failed to build HTTP client")
}

fn client_with_timeouts(connect: Duration, read: Duration, user_agent: &str) -> reqwest::Client {
    client_builder_with_timeouts(connect, read, user_agent)
        .build()
        // Only fails if the TLS backend can't initialise, in which case no
        // outbound request would work anyway.
        .expect("failed to build HTTP client")
}

fn client_builder_with_timeouts(
    connect: Duration,
    read: Duration,
    user_agent: &str,
) -> reqwest::ClientBuilder {
    // Every outbound client screens the addresses it connects to; see
    // `crate::outbound`. Ten redirects is reqwest's own default.
    crate::outbound::screened(
        base_builder(connect, read, user_agent),
        crate::outbound::Source::Installed,
        Some(10),
    )
}

fn base_builder(connect: Duration, read: Duration, user_agent: &str) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(connect)
        .read_timeout(read)
        .user_agent(user_agent)
}

/// Wraps our shared, UA-and-timeout-configured `reqwest::Client` so it can
/// serve as the `atrium_xrpc::HttpClient` atrium-oauth needs. We no longer
/// enable atrium-oauth's `default-client` feature (see `Cargo.toml`), whose
/// own client type always built an unconfigured `reqwest::Client::new()` with
/// no seam to set headers or timeouts — this is what every `OAuthClient` and
/// resolver in the crate uses instead.
pub struct HappyViewHttpClient(reqwest::Client);

impl HappyViewHttpClient {
    pub fn new(client: reqwest::Client) -> Self {
        Self(client)
    }
}

impl Default for HappyViewHttpClient {
    fn default() -> Self {
        Self::new(shared_client().clone())
    }
}

impl HttpClient for HappyViewHttpClient {
    async fn send_http(
        &self,
        mut request: atrium_xrpc::http::Request<Vec<u8>>,
    ) -> core::result::Result<
        atrium_xrpc::http::Response<Vec<u8>>,
        Box<dyn std::error::Error + Send + Sync + 'static>,
    > {
        let _ = HEADER_EXCHANGE.try_with(|exchange| {
            for (name, value) in &exchange.send {
                request.headers_mut().insert(name.clone(), value.clone());
            }
        });
        let response = self.0.execute(request.try_into()?).await?;
        let _ = HEADER_EXCHANGE.try_with(|exchange| {
            // Every response overwrites the last, so the headers kept are the
            // final response's: the request's own, after any token refresh or
            // nonce retry the session made on the way.
            *exchange.received.lock().expect("not poisoned") = response.headers().clone();
        });
        let mut builder = atrium_xrpc::http::Response::builder().status(response.status());
        for (k, v) in response.headers() {
            builder = builder.header(k, v);
        }
        let body = read_body(response).await?.to_vec();
        builder.body(body).map_err(Into::into)
    }
}

tokio::task_local! {
    static BODY_LIMIT: BodyLimit;
}

struct BodyLimit {
    limit: usize,
    tripped: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Run `fut` with every response body read through [`HappyViewHttpClient`]
/// or [`read_body`] limited to `limit` bytes: a larger one fails the request
/// rather than being read into memory. For reads of content a remote host
/// chooses the size of, such as a blob.
pub async fn with_body_limit<F: std::future::Future>(limit: usize, fut: F) -> F::Output {
    body_limited(limit, fut).await.0
}

/// [`with_body_limit`], also answering whether a body was refused for its
/// size, however the error that refusal caused was wrapped on its way out.
pub async fn body_limited<F: std::future::Future>(limit: usize, fut: F) -> (F::Output, bool) {
    let tripped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let scope = BodyLimit {
        limit,
        tripped: tripped.clone(),
    };
    let output = BODY_LIMIT.scope(scope, fut).await;
    (output, tripped.load(std::sync::atomic::Ordering::Relaxed))
}

/// A response's body, held to the limit of an enclosing [`with_body_limit`]
/// when there is one.
pub async fn read_body(response: reqwest::Response) -> Result<bytes::Bytes, BodyReadError> {
    let scoped = BODY_LIMIT
        .try_with(|scope| (scope.limit, scope.tripped.clone()))
        .ok();
    let Some((limit, tripped)) = scoped else {
        return response
            .bytes()
            .await
            .map_err(|e| BodyReadError::Failed(e.to_string()));
    };
    let read = read_limited(response, limit).await;
    if matches!(read, Err(BodyReadError::TooLarge(_))) {
        tripped.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    read
}

/// A response's body, refused once it passes `limit` bytes: by its declared
/// length before reading any of it, or as it arrives.
pub async fn read_limited(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<bytes::Bytes, BodyReadError> {
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err(BodyReadError::TooLarge(limit));
    }
    let mut body = bytes::BytesMut::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| BodyReadError::Failed(e.to_string()))?
    {
        if body.len() + chunk.len() > limit {
            return Err(BodyReadError::TooLarge(limit));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

/// Why [`read_limited`] read no body.
#[derive(Debug)]
pub enum BodyReadError {
    /// The body is over this many bytes.
    TooLarge(usize),
    /// The body failed to arrive.
    Failed(String),
}

impl std::fmt::Display for BodyReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge(limit) => write!(f, "the response body is over {limit} bytes"),
            Self::Failed(e) => write!(f, "the response body failed to arrive: {e}"),
        }
    }
}

impl std::error::Error for BodyReadError {}

use atrium_xrpc::http::{HeaderName, HeaderValue};

struct HeaderExchange {
    send: Vec<(HeaderName, HeaderValue)>,
    received: std::sync::Mutex<atrium_xrpc::http::HeaderMap>,
}

tokio::task_local! {
    static HEADER_EXCHANGE: HeaderExchange;
}

/// Run `fut` with a header added to every request it makes through
/// [`HappyViewHttpClient`], returning the named header from the last response.
///
/// This is how a request sent through an OAuth session can carry a protocol
/// header and read one back: atrium's `send_xrpc` takes neither. The header is
/// added beneath the DPoP layer, which signs only the method and URL, so the
/// proof is unaffected.
pub async fn with_header_exchange<F: std::future::Future>(
    send: (HeaderName, HeaderValue),
    receive: HeaderName,
    fut: F,
) -> (F::Output, Option<HeaderValue>) {
    let (output, mut received) = with_headers(vec![send], fut).await;
    (output, received.remove(&receive))
}

/// Run `fut` with headers added to every request it makes through
/// [`HappyViewHttpClient`], returning the last response's headers (empty when
/// no request was made).
pub async fn with_headers<F: std::future::Future>(
    send: Vec<(HeaderName, HeaderValue)>,
    fut: F,
) -> (F::Output, atrium_xrpc::http::HeaderMap) {
    let exchange = HeaderExchange {
        send,
        received: std::sync::Mutex::new(atrium_xrpc::http::HeaderMap::new()),
    };
    HEADER_EXCHANGE
        .scope(exchange, async {
            let output = fut.await;
            let received = HEADER_EXCHANGE.with(|exchange| {
                std::mem::take(&mut *exchange.received.lock().expect("not poisoned"))
            });
            (output, received)
        })
        .await
}

pub use happyview_provider::http::parse_retry_after;

#[cfg(test)]
mod tests {
    async fn serving(len: usize) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(vec![7u8; len]))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn a_body_within_the_limit_is_read() {
        let server = serving(10).await;
        let resp = reqwest::get(server.uri()).await.unwrap();
        assert_eq!(super::read_limited(resp, 10).await.unwrap().len(), 10);
    }

    #[tokio::test]
    async fn a_body_over_the_limit_is_refused() {
        let server = serving(11).await;
        let resp = reqwest::get(server.uri()).await.unwrap();
        assert!(matches!(
            super::read_limited(resp, 10).await,
            Err(super::BodyReadError::TooLarge(10))
        ));
    }

    #[tokio::test]
    async fn an_atrium_read_honours_the_body_limit() {
        use atrium_xrpc::HttpClient;
        let server = serving(11).await;
        let client = HappyViewHttpClient::default();
        let request = || {
            atrium_xrpc::http::Request::get(server.uri())
                .body(Vec::new())
                .unwrap()
        };
        assert!(
            super::with_body_limit(10, client.send_http(request()))
                .await
                .is_err()
        );
        assert_eq!(client.send_http(request()).await.unwrap().body().len(), 11);
    }

    /// A plain response read inside a limit, as a DPoP write's is, is held to
    /// it, and the scope learns the limit was hit however the refusal was
    /// wrapped on its way out.
    #[tokio::test]
    async fn a_plain_read_inside_a_body_limit_is_held_to_it() {
        let server = serving(11).await;
        let read = || async { super::read_body(reqwest::get(server.uri()).await.unwrap()).await };

        let (refused, tripped) = super::body_limited(10, read()).await;
        assert!(matches!(refused, Err(super::BodyReadError::TooLarge(10))));
        assert!(tripped);

        let (within, tripped) = super::body_limited(11, read()).await;
        assert_eq!(within.unwrap().len(), 11);
        assert!(!tripped);

        assert_eq!(read().await.unwrap().len(), 11);
    }

    use super::*;

    #[test]
    fn build_http_client_succeeds() {
        let _ = build_http_client("HappyView/test");
    }

    /// A server answering each of `answers` in turn, one connection each,
    /// keeping what each request carried.
    async fn answering(
        answers: Vec<&'static str>,
    ) -> (String, std::sync::Arc<tokio::sync::Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let received = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&received);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            for answer in answers {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    sink.lock()
                        .await
                        .push(String::from_utf8_lossy(&buf[..n]).to_lowercase());
                    let _ = sock.write_all(answer.as_bytes()).await;
                }
            }
        });
        (format!("http://{addr}/"), received)
    }

    #[tokio::test]
    async fn headers_are_sent_on_every_request_and_the_last_answer_kept() {
        let (url, received) = answering(vec![
            "HTTP/1.1 401 Unauthorized\r\nx-answer: first\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nx-answer: a\r\nx-answer: b\r\nx-other: c\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        ])
        .await;
        let client = HappyViewHttpClient::default();
        let send = || {
            client.send_http(
                atrium_xrpc::http::Request::get(url.clone())
                    .body(Vec::new())
                    .unwrap(),
            )
        };
        // Two requests in one exchange, as a session's retry makes.
        let (_, headers) = with_headers(
            vec![
                (
                    HeaderName::from_static("x-one"),
                    HeaderValue::from_static("1"),
                ),
                (
                    HeaderName::from_static("x-two"),
                    HeaderValue::from_static("2"),
                ),
            ],
            async {
                let _ = send().await;
                send().await
            },
        )
        .await;

        let received = received.lock().await;
        assert_eq!(received.len(), 2);
        for request in received.iter() {
            assert!(
                request.contains("x-one: 1") && request.contains("x-two: 2"),
                "{request}"
            );
        }
        let answers: Vec<_> = headers.get_all("x-answer").iter().collect();
        assert_eq!(answers, ["a", "b"], "the last response's, every line");
        assert_eq!(headers.get("x-other").unwrap(), "c");
    }

    #[tokio::test]
    async fn a_header_exchange_sends_one_header_and_reads_another_back() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let received = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
        let sink = std::sync::Arc::clone(&received);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                *sink.lock().await = String::from_utf8_lossy(&buf[..n]).to_string();
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nx-answer: yes\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
        });

        let client = HappyViewHttpClient::default();
        let request = atrium_xrpc::http::Request::get(format!("http://{addr}/"))
            .body(Vec::new())
            .unwrap();
        let (response, answer) = with_header_exchange(
            (
                HeaderName::from_static("x-question"),
                HeaderValue::from_static("why"),
            ),
            HeaderName::from_static("x-answer"),
            client.send_http(request),
        )
        .await;

        assert!(response.is_ok());
        assert_eq!(answer, Some(HeaderValue::from_static("yes")));
        assert!(
            received
                .lock()
                .await
                .to_lowercase()
                .contains("x-question: why")
        );
    }

    #[tokio::test]
    async fn requests_outside_an_exchange_are_left_alone() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let received = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
        let sink = std::sync::Arc::clone(&received);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                *sink.lock().await = String::from_utf8_lossy(&buf[..n]).to_string();
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
        });

        let request = atrium_xrpc::http::Request::get(format!("http://{addr}/"))
            .body(Vec::new())
            .unwrap();
        HappyViewHttpClient::default()
            .send_http(request)
            .await
            .unwrap();
        assert!(!received.lock().await.to_lowercase().contains("x-question"));
    }

    #[tokio::test]
    async fn shared_client_falls_back_to_default_ua_when_uninitialised() {
        // `init_shared_client` is only ever called from `main`, never from a
        // test, so within this test binary `shared_client()` always hits its
        // `get_or_init` fallback on first use — regardless of which test
        // happens to call it first, every caller converges on the same
        // fallback client. That makes this assertion safe despite
        // `SHARED_CLIENT` being a process-wide `OnceLock`.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let received = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
        let sink = std::sync::Arc::clone(&received);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                *sink.lock().await = String::from_utf8_lossy(&buf[..n]).to_string();
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
        });

        let _ = shared_client().get(format!("http://{addr}/")).send().await;

        let expected_ua = crate::version::user_agent();
        let request = received.lock().await.clone();
        assert!(
            request
                .to_lowercase()
                .contains(&format!("user-agent: {}", expected_ua.to_lowercase())),
            "expected fallback UA {expected_ua:?} in request:\n{request}"
        );
    }

    #[tokio::test]
    async fn read_timeout_aborts_a_host_that_never_responds() {
        // A host that completes the TCP handshake and then goes silent is the
        // case the default client cannot escape: no read timeout means the
        // request hangs until the OS gives up.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            // Accept and hold the connection open, writing nothing.
            let mut held = Vec::new();
            while let Ok((sock, _)) = listener.accept().await {
                held.push(sock);
            }
        });

        let client = client_with_timeouts(
            Duration::from_secs(5),
            Duration::from_millis(300),
            "HappyView/test",
        );
        let started = std::time::Instant::now();
        let result = client.get(format!("http://{addr}/")).send().await;

        assert!(result.is_err(), "expected the silent host to time out");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "read timeout did not fire; waited {:?}",
            started.elapsed()
        );
    }

    /// Drive one request from `client_with_timeouts` at a throwaway socket and
    /// hand back the raw request bytes, so header-level assertions are made
    /// against the wire and not against the builder that produced it.
    async fn capture_request(user_agent: &str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let received = std::sync::Arc::new(tokio::sync::Mutex::new(String::new()));
        let sink = std::sync::Arc::clone(&received);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                *sink.lock().await = String::from_utf8_lossy(&buf[..n]).to_string();
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
        });

        let client =
            client_with_timeouts(Duration::from_secs(5), Duration::from_secs(5), user_agent);
        let _ = client.get(format!("http://{addr}/")).send().await;

        received.lock().await.clone()
    }

    #[tokio::test]
    async fn client_sends_the_configured_user_agent() {
        let request = capture_request("HappyView/9.9.9 (+https://example.test)").await;
        assert!(
            request.contains("user-agent: HappyView/9.9.9 (+https://example.test)")
                || request.contains("User-Agent: HappyView/9.9.9 (+https://example.test)"),
            "UA header missing from request:\n{request}"
        );
    }

    #[tokio::test]
    async fn client_negotiates_gzip() {
        // `reqwest`'s gzip feature is what puts this header on the wire, and it
        // has already been lost once to a transitive feature-unification change
        // in an unrelated dependency — with no compile error and no log line.
        // `listRecords` is the highest-volume path in the product; this asserts
        // against the raw bytes so the next time it disappears, it is a red
        // test rather than a silent bandwidth regression.
        let request = capture_request("HappyView/test").await.to_lowercase();
        let line = request
            .lines()
            .find(|l| l.starts_with("accept-encoding:"))
            .unwrap_or_else(|| panic!("no accept-encoding header in request:\n{request}"));
        assert!(
            line.contains("gzip"),
            "accept-encoding does not offer gzip: {line}"
        );
    }
}
