//! The PDS a space is handed to: the calls this instance makes to it.
//!
//! Every call goes through a client that never follows a redirect, so a
//! request carrying the account's password or a service-auth token can't be
//! bounced to another host. Outbound addresses are screened as for every
//! other client (`crate::outbound`). The target's own DID is never taken on
//! its word: it must be `did:web` for the host the operator named.

use serde::Deserialize;
use zeroize::Zeroizing;

use crate::error::AppError;

/// A target PDS, opened and its identity checked.
#[derive(Clone)]
pub struct Target {
    pub url: String,
    pub did: String,
    /// The first handle domain the PDS offers, without its leading dot.
    pub handle_domain: String,
    pub invite_required: bool,
    http: reqwest::Client,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target")
            .field("url", &self.url)
            .field("did", &self.did)
            .finish_non_exhaustive()
    }
}

/// A session as the space's account on the target. Never logged.
pub struct Session {
    pub access: Zeroizing<String>,
    pub refresh: Zeroizing<String>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Session(..)")
    }
}

/// A call the target refused or failed, with the error it named. Carries
/// nothing that was sent.
pub fn refused(method: &str, status: reqwest::StatusCode, body: &str) -> AppError {
    let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let error = parsed["error"].as_str().unwrap_or("").to_string();
    let message = parsed["message"].as_str().unwrap_or("").to_string();
    AppError::XrpcError {
        status: axum::http::StatusCode::BAD_GATEWAY,
        code: "TargetRefused",
        message: format!("the target PDS answered {method} with {status}: {error} {message}")
            .trim_end()
            .to_string(),
    }
}

fn unreachable(method: &str, e: reqwest::Error) -> AppError {
    AppError::XrpcError {
        status: axum::http::StatusCode::BAD_GATEWAY,
        code: "TargetUnreachable",
        message: format!(
            "the target PDS couldn't be reached for {method}: {}",
            e.without_url()
        ),
    }
}

/// The URL an operator named, normalized: `https`, or `http` only for a
/// loopback host (a local test stack), with no path, query or credentials.
/// A password for a space's account: 32 random bytes, base64url.
pub fn random_password() -> zeroize::Zeroizing<String> {
    use base64::Engine;
    use rand::Rng;
    let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
    rand::rng().fill_bytes(bytes.as_mut());
    zeroize::Zeroizing::new(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes.as_ref()))
}

/// The methods only a host from before the Oct 29 text offers.
const LEGACY_SPACE_METHODS: &[&str] = &[
    "com.atproto.simplespace.createSpace",
    "com.atproto.simplespace.putMember",
];

pub fn normalize_url(raw: &str) -> Result<url::Url, AppError> {
    let bad = |why: &str| AppError::BadRequest(format!("targetPds {why}"));
    let url = url::Url::parse(raw.trim()).map_err(|_| bad("isn't a URL"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad("can't carry credentials"));
    }
    if url.query().is_some()
        || url.fragment().is_some()
        || !url.path().trim_end_matches('/').is_empty()
    {
        return Err(bad("must be just the PDS's origin"));
    }
    let loopback = matches!(url.host(), Some(url::Host::Domain("localhost")))
        || matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
        || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback());
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        _ => return Err(bad("must use https")),
    }
    let mut origin =
        url::Url::parse(&url.origin().ascii_serialization()).map_err(|_| bad("isn't a URL"))?;
    origin.set_path("");
    Ok(origin)
}

/// Whether `did` is the `did:web` of `url`'s host, with or without its port.
pub fn did_matches_url(did: &str, url: &url::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let Some(named) = did.strip_prefix("did:web:") else {
        return false;
    };
    let named = named.to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    named == host
        || url
            .port()
            .is_some_and(|port| named == format!("{host}%3a{port}"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DescribeServer {
    did: String,
    #[serde(default)]
    available_user_domains: Vec<String>,
    #[serde(default)]
    invite_code_required: bool,
}

impl Target {
    /// Open the PDS at `raw_url`: describe it, and check it is who its URL
    /// says.
    pub async fn open(raw_url: &str, user_agent: &str) -> Result<Self, AppError> {
        let url = normalize_url(raw_url)?;
        let http = crate::http_retry::build_no_redirect_client(user_agent);
        let base = url.as_str().trim_end_matches('/').to_string();
        let method = "com.atproto.server.describeServer";
        let resp = http
            .get(format!("{base}/xrpc/{method}"))
            .send()
            .await
            .map_err(|e| unreachable(method, e))?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(refused(method, status, &body));
        }
        let described: DescribeServer = serde_json::from_str(&body)
            .map_err(|_| AppError::BadRequest("targetPds didn't describe itself".into()))?;
        if !did_matches_url(&described.did, &url) {
            return Err(AppError::BadRequest(format!(
                "targetPds names itself {}, which isn't the did:web of {}",
                described.did,
                url.host_str().unwrap_or_default()
            )));
        }
        let handle_domain = described
            .available_user_domains
            .first()
            .map(|d| d.trim_start_matches('.').to_string())
            .filter(|d| !d.is_empty())
            .ok_or_else(|| AppError::BadRequest("targetPds offers no handle domain".into()))?;
        Ok(Self {
            url: base,
            did: described.did,
            handle_domain,
            invite_required: described.invite_code_required,
            http,
        })
    }

    async fn send(
        &self,
        method: &str,
        request: reqwest::RequestBuilder,
    ) -> Result<serde_json::Value, AppError> {
        let resp = request.send().await.map_err(|e| unreachable(method, e))?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(refused(method, status, &body));
        }
        if body.trim().is_empty() {
            return Ok(serde_json::Value::Null);
        }
        serde_json::from_str(&body).map_err(|_| AppError::XrpcError {
            status: axum::http::StatusCode::BAD_GATEWAY,
            code: "TargetRefused",
            message: format!("the target PDS answered {method} with something that isn't JSON"),
        })
    }

    fn xrpc(&self, method: &str) -> String {
        format!("{}/xrpc/{method}", self.url)
    }

    async fn get(
        &self,
        method: &str,
        bearer: &str,
        query: &[(&str, &str)],
    ) -> Result<serde_json::Value, AppError> {
        self.send(
            method,
            self.http
                .get(self.xrpc(method))
                .bearer_auth(bearer)
                .query(query),
        )
        .await
    }

    async fn post(
        &self,
        method: &str,
        bearer: Option<&str>,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, AppError> {
        // A procedure with no input takes no body at all.
        let mut request = self.http.post(self.xrpc(method));
        if !body.is_null() {
            request = request.json(body);
        }
        if let Some(bearer) = bearer {
            request = request.bearer_auth(bearer);
        }
        self.send(method, request).await
    }

    /// `createAccount` with the space's existing DID, authorized by
    /// `service_auth` signed with the DID's `#atproto` key. The account
    /// starts deactivated.
    pub async fn create_account(
        &self,
        service_auth: &str,
        did: &str,
        handle: &str,
        password: &str,
        email: Option<&str>,
        invite_code: Option<&str>,
    ) -> Result<(), AppError> {
        let mut body = serde_json::json!({ "did": did, "handle": handle, "password": password });
        if let Some(email) = email {
            body["email"] = email.into();
        }
        if let Some(code) = invite_code {
            body["inviteCode"] = code.into();
        }
        self.post(
            "com.atproto.server.createAccount",
            Some(service_auth),
            &body,
        )
        .await
        .map(|_| ())
    }

    pub async fn create_session(&self, did: &str, password: &str) -> Result<Session, AppError> {
        let answer = self
            .post(
                "com.atproto.server.createSession",
                None,
                &serde_json::json!({ "identifier": did, "password": password }),
            )
            .await?;
        session_of(&answer)
    }

    /// Whether the PDS takes a space's meta archive: asked without
    /// credentials, a PDS that has `importSpaceMeta` asks for them, and one
    /// that doesn't says it has no such method.
    pub async fn takes_spaces(&self) -> Result<bool, AppError> {
        self.serves("com.atproto.space.importSpaceMeta").await
    }

    /// Whether the PDS still serves the spaces methods from before the
    /// Oct 29 text (`com.atproto.simplespace.*`), whose syncers find a space
    /// by its `#atproto_space` key and `#atproto_space_host` endpoint.
    pub async fn serves_legacy_spaces(&self) -> Result<bool, AppError> {
        for method in LEGACY_SPACE_METHODS {
            if self.serves(method).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the PDS has the procedure `method`: asked without
    /// credentials, one that has it asks for them, and one that doesn't says
    /// it has no such method.
    async fn serves(&self, method: &str) -> Result<bool, AppError> {
        let resp = self
            .http
            .post(self.xrpc(method))
            .header("content-type", crate::spaces::star_repo::MEDIA_TYPE)
            .send()
            .await
            .map_err(|e| unreachable(method, e))?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        Ok(!(status == reqwest::StatusCode::NOT_FOUND
            || status == reqwest::StatusCode::NOT_IMPLEMENTED
            || body.contains("No service configured")
            || body.contains("MethodNotImplemented")))
    }

    pub async fn import_space_meta(
        &self,
        session: &Session,
        archive: Vec<u8>,
    ) -> Result<(), AppError> {
        let method = "com.atproto.space.importSpaceMeta";
        self.send(
            method,
            self.http
                .post(self.xrpc(method))
                .bearer_auth(session.access.as_str())
                .header("content-type", crate::spaces::star_repo::MEDIA_TYPE)
                .body(archive),
        )
        .await
        .map(|_| ())
    }

    /// The space's policy on the target, or `None` when it has no such space.
    pub async fn get_space(
        &self,
        session: &Session,
        space: &str,
    ) -> Result<Option<serde_json::Value>, AppError> {
        match self
            .get(
                "com.atproto.space.getSpace",
                session.access.as_str(),
                &[("space", space)],
            )
            .await
        {
            Ok(answer) => Ok(Some(answer["policy"].clone())),
            Err(AppError::XrpcError { message, .. }) if message.contains("SpaceNotFound") => {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    pub async fn update_space(
        &self,
        session: &Session,
        space: &str,
        policy: &serde_json::Value,
    ) -> Result<(), AppError> {
        self.post(
            "com.atproto.space.updateSpace",
            Some(session.access.as_str()),
            &serde_json::json!({ "space": space, "policy": policy }),
        )
        .await
        .map(|_| ())
    }

    pub async fn remove_writer(
        &self,
        session: &Session,
        space: &str,
        repo: &str,
    ) -> Result<(), AppError> {
        self.post(
            "com.atproto.space.removeWriter",
            Some(session.access.as_str()),
            &serde_json::json!({ "space": space, "repo": repo }),
        )
        .await
        .map(|_| ())
    }

    pub async fn recommended_credentials(
        &self,
        session: &Session,
    ) -> Result<serde_json::Value, AppError> {
        self.get(
            "com.atproto.identity.getRecommendedDidCredentials",
            session.access.as_str(),
            &[],
        )
        .await
    }

    pub async fn activate(&self, session: &Session) -> Result<(), AppError> {
        self.post(
            "com.atproto.server.activateAccount",
            Some(session.access.as_str()),
            &serde_json::Value::Null,
        )
        .await
        .map(|_| ())
    }

    pub async fn deactivate(&self, session: &Session) -> Result<(), AppError> {
        self.post(
            "com.atproto.server.deactivateAccount",
            Some(session.access.as_str()),
            &serde_json::json!({}),
        )
        .await
        .map(|_| ())
    }

    pub async fn delegation_token(
        &self,
        session: &Session,
        space: &str,
    ) -> Result<String, AppError> {
        let answer = self
            .get(
                "com.atproto.space.getDelegationToken",
                session.access.as_str(),
                &[("space", space)],
            )
            .await?;
        answer["token"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| AppError::XrpcError {
                status: axum::http::StatusCode::BAD_GATEWAY,
                code: "TargetRefused",
                message: "the target PDS gave no delegation token".into(),
            })
    }

    /// `authorizeSpaceSync`, as an application: with a client attestation,
    /// a delegation token, or both. Answers the credential and its expiry.
    pub async fn authorize_space_sync(
        &self,
        space: &str,
        credential_key: &str,
        delegation_token: Option<&str>,
        client_attestation: Option<&str>,
    ) -> Result<(String, Option<String>), AppError> {
        let mut body = serde_json::json!({ "space": space, "credentialKey": credential_key });
        if let Some(token) = delegation_token {
            body["delegationToken"] = token.into();
        }
        if let Some(attestation) = client_attestation {
            body["clientAttestation"] = attestation.into();
        }
        let answer = self
            .post("com.atproto.space.authorizeSpaceSync", None, &body)
            .await?;
        let credential = answer["credential"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| AppError::XrpcError {
                status: axum::http::StatusCode::BAD_GATEWAY,
                code: "TargetRefused",
                message: "the target PDS gave no space credential".into(),
            })?;
        Ok((credential, answer["expiresAt"].as_str().map(str::to_owned)))
    }
}

fn session_of(answer: &serde_json::Value) -> Result<Session, AppError> {
    let field = |name: &str| {
        answer[name]
            .as_str()
            .map(|s| Zeroizing::new(s.to_owned()))
            .ok_or_else(|| AppError::XrpcError {
                status: axum::http::StatusCode::BAD_GATEWAY,
                code: "TargetRefused",
                message: "the target PDS gave no session".into(),
            })
    };
    Ok(Session {
        access: field("accessJwt")?,
        refresh: field("refreshJwt")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_url_is_an_https_origin_or_a_local_one() {
        for ok in [
            "https://pds.example",
            "https://pds.example/",
            "http://127.0.0.1:2599",
            "http://localhost:2599",
        ] {
            assert!(normalize_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://pds.example",
            "https://user:pw@pds.example",
            "https://pds.example/xrpc",
            "https://pds.example?x=1",
            "ftp://pds.example",
            "not a url",
        ] {
            assert!(normalize_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_target_must_be_the_did_web_of_its_own_host() {
        let url = normalize_url("https://pds.example").unwrap();
        assert!(did_matches_url("did:web:pds.example", &url));
        assert!(!did_matches_url("did:web:other.example", &url));
        assert!(!did_matches_url("did:plc:abc", &url));
        let local = normalize_url("http://localhost:2599").unwrap();
        assert!(did_matches_url("did:web:localhost", &local));
        assert!(did_matches_url("did:web:localhost%3A2599", &local));
    }

    /// A PDS from before space migration says it has no importSpaceMeta;
    /// one with it asks for credentials.
    #[tokio::test]
    async fn a_target_without_import_is_told_apart() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        for (status, body, takes) in [
            (401, serde_json::json!({ "error": "AuthMissing" }), true),
            (
                400,
                serde_json::json!({
                    "error": "InvalidRequest",
                    "message": "No service configured for com.atproto.space.importSpaceMeta",
                }),
                false,
            ),
            (
                501,
                serde_json::json!({ "error": "MethodNotImplemented" }),
                false,
            ),
        ] {
            let server = MockServer::start().await;
            let port = url::Url::parse(&server.uri()).unwrap().port().unwrap();
            Mock::given(method("GET"))
                .and(path("/xrpc/com.atproto.server.describeServer"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "did": format!("did:web:127.0.0.1%3a{port}"),
                    "availableUserDomains": [".test"],
                })))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/xrpc/com.atproto.space.importSpaceMeta"))
                .respond_with(ResponseTemplate::new(status).set_body_json(body))
                .mount(&server)
                .await;
            let target = Target::open(&server.uri(), "hv").await.unwrap();
            assert_eq!(target.takes_spaces().await.unwrap(), takes, "{status}");
        }
    }

    #[tokio::test]
    async fn a_target_naming_another_did_or_redirecting_is_refused() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.server.describeServer"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "did": "did:web:someone-else.example",
                "availableUserDomains": [".test"],
            })))
            .mount(&server)
            .await;
        assert!(matches!(
            Target::open(&server.uri(), "hv").await.unwrap_err(),
            AppError::BadRequest(_)
        ));

        let redirecting = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(307).insert_header("location", "https://evil.example/"),
            )
            .mount(&redirecting)
            .await;
        let err = Target::open(&redirecting.uri(), "hv").await.unwrap_err();
        assert!(
            matches!(&err, AppError::XrpcError { code, .. } if *code == "TargetRefused"),
            "{err:?}"
        );
    }

    #[test]
    fn a_refusal_names_the_targets_error_and_nothing_sent() {
        let err = refused(
            "com.atproto.server.createAccount",
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":"InvalidRequest","message":"Email is required"}"#,
        );
        let AppError::XrpcError { message, .. } = err else {
            panic!()
        };
        assert!(message.contains("Email is required"), "{message}");
    }
}
