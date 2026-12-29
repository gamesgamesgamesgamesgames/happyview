//! The dashboard, served under `/dashboard`: its files, from a directory on
//! disk or the copy compiled into the binary, and the two files it needs that
//! only the instance can write.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use axum::Router;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use base64::Engine;
use bytes::Bytes;
use regex::Regex;
use sha2::{Digest, Sha256};

use crate::config::Config;

/// Where the dashboard lives on an instance that serves it.
pub const MOUNT: &str = "/dashboard";

/// What the build writes in place of the base path. Each text file has it
/// replaced by the configured `BASE_PATH`, or removed, as it is served.
pub const BASE_PATH_SENTINEL: &str = "/__HAPPYVIEW_BP__";

const REWRITTEN_EXTENSIONS: &[&str] = &["html", "js", "css"];

/// The policy the dashboard's pages go out with. Every script is one of its
/// own files or an inline script of that very page, by hash; it connects to
/// any https origin, since it signs in with whichever PDS a user has.
const CSP: &[(&str, &[&str])] = &[
    ("default-src", &["'self'"]),
    ("script-src", &["'self'"]),
    ("style-src", &["'self'", "'unsafe-inline'"]),
    ("img-src", &["'self'", "data:", "blob:", "https:"]),
    ("font-src", &["'self'", "data:"]),
    ("connect-src", &["'self'", "https:"]),
    ("worker-src", &["'self'", "blob:"]),
    ("frame-src", &["'none'"]),
    ("object-src", &["'none'"]),
    ("base-uri", &["'self'"]),
    ("form-action", &["'self'"]),
    ("frame-ancestors", &["'none'"]),
];

/// An instance on a loopback address also reaches a PDS run beside it.
const LOOPBACK_CONNECT: &[&str] = &["http://127.0.0.1:*", "http://localhost:*"];

static INLINE_SCRIPT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<script([^>]*)>(.*?)</script>").unwrap());

/// Adds the `script-src` hash of each inline script in `html` to `hashes`, once each.
fn inline_script_hashes(html: &str, hashes: &mut Vec<String>) {
    for found in INLINE_SCRIPT.captures_iter(html) {
        let (attributes, body) = (&found[1], &found[2]);
        if body.is_empty() || attributes.contains(" src=") {
            continue;
        }
        let hash = format!(
            "'sha256-{}'",
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(body.as_bytes()))
        );
        if !hashes.contains(&hash) {
            hashes.push(hash);
        }
    }
}

/// A page's policy names the inline scripts of every page in the build, as
/// well as its own: the router moves between pages under the first one's.
fn csp_for(html: &[u8], every_page: &[String], loopback: bool) -> HeaderValue {
    let mut hashes = every_page.to_vec();
    if let Ok(text) = std::str::from_utf8(html) {
        inline_script_hashes(text, &mut hashes);
    }
    let policy = CSP
        .iter()
        .map(|(name, sources)| {
            let extra: Vec<&str> = match *name {
                "script-src" => hashes.iter().map(String::as_str).collect(),
                "connect-src" if loopback => LOOPBACK_CONNECT.to_vec(),
                _ => Vec::new(),
            };
            std::iter::once(*name)
                .chain(sources.iter().copied())
                .chain(extra)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("; ");
    HeaderValue::from_str(&policy).unwrap_or(HeaderValue::from_static("default-src 'self'"))
}

fn is_loopback(public_url: &str) -> bool {
    url::Url::parse(public_url).is_ok_and(|url| {
        url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
    })
}

pub enum Source {
    Dir(PathBuf),
    Embedded,
    None,
}

/// `STATIC_DIR` always wins, so the Docker image and a customised dashboard
/// keep working. Unset, a build with the dashboard serves its own copy, and a
/// headless build, or one compiled before the dashboard was fetched, serves none.
pub fn source(static_dir: Option<&str>) -> Source {
    source_with(static_dir, embedded::holds_dashboard())
}

fn source_with(static_dir: Option<&str>, embedded: bool) -> Source {
    match static_dir {
        Some(dir) => Source::Dir(PathBuf::from(dir)),
        None if embedded => Source::Embedded,
        None => Source::None,
    }
}

/// Whether this instance serves the dashboard itself.
pub fn serves_own(config: &Config) -> bool {
    !matches!(source(config.static_dir.as_deref()), Source::None)
}

/// Where the dashboard is: `DASHBOARD_URL`, else this instance's own copy,
/// else nowhere.
pub fn url(config: &Config) -> Option<String> {
    if let Some(url) = &config.dashboard_url {
        return Some(url.trim_end_matches('/').to_string());
    }
    serves_own(config).then(|| own_url(config))
}

/// A page of the dashboard, such as `/linked-repos`, where it has one.
pub fn page(config: &Config, path: &str) -> Option<String> {
    url(config).map(|dashboard| format!("{dashboard}{path}"))
}

fn own_url(config: &Config) -> String {
    format!(
        "{}{MOUNT}",
        config.effective_public_url().trim_end_matches('/')
    )
}

/// The dashboard's OAuth client id: the URL of the metadata document below.
pub fn client_id(config: &Config) -> String {
    format!("{}/client-metadata.json", own_url(config))
}

pub fn redirect_uri(config: &Config) -> String {
    format!("{}/callback", own_url(config))
}

/// `/dashboard.json`: what the dashboard reads before it signs anyone in.
fn dashboard_json(config: &Config) -> serde_json::Value {
    serde_json::json!({
        "instanceUrl": config.effective_public_url().trim_end_matches('/'),
        "clientKey": crate::auth::dashboard_client::CLIENT_KEY,
        "clientId": client_id(config),
    })
}

/// The public browser client the dashboard signs in as.
fn client_metadata(config: &Config) -> serde_json::Value {
    serde_json::json!({
        "client_id": client_id(config),
        "client_name": "HappyView",
        "client_uri": config.effective_public_url().trim_end_matches('/'),
        "redirect_uris": [redirect_uri(config)],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "scope": crate::auth::dashboard_client::SCOPES,
        "application_type": "web",
        "token_endpoint_auth_method": "none",
        "dpop_bound_access_tokens": true,
    })
}

pub fn attach<S: Clone + Send + Sync + 'static>(router: Router<S>, config: &Config) -> Router<S> {
    let assets: Arc<dyn Assets> = match source(config.static_dir.as_deref()) {
        Source::Dir(dir) => Arc::new(DirAssets(dir)),
        Source::Embedded => embedded::assets(),
        Source::None => {
            return match url(config) {
                Some(to) => legacy(router, to),
                None => router,
            };
        }
    };
    let dashboard = Arc::new(Dashboard::new(assets, config));
    let serve = move |uri: Uri| {
        let dashboard = dashboard.clone();
        async move {
            let rel = uri.path().strip_prefix(MOUNT).unwrap_or_default();
            dashboard.respond(rel)
        }
    };
    let to = config.dashboard_url.as_ref().map_or_else(
        || MOUNT.to_string(),
        |url| url.trim_end_matches('/').to_string(),
    );
    legacy(router, to)
        .route(MOUNT, get(serve.clone()))
        .route(&format!("{MOUNT}/"), get(serve.clone()))
        .route(&format!("{MOUNT}/{{*path}}"), get(serve))
}

/// The root, and the pages the dashboard used to have outside its mount, go
/// to the dashboard at `to`. An invite link sent before the move still works.
fn legacy<S: Clone + Send + Sync + 'static>(router: Router<S>, to: String) -> Router<S> {
    let page = |to: String, path: &'static str| {
        get(move || async move { Redirect::temporary(&format!("{to}{path}")) })
    };
    let link = to.clone();
    router
        .route("/", page(to.clone(), "/"))
        .route("/login", page(to.clone(), "/"))
        .route("/setup", page(to, "/setup"))
        .route(
            "/link/{*rest}",
            get(move |uri: Uri| async move {
                let rest = uri.path().strip_prefix("/link").unwrap_or_default();
                match uri.query() {
                    Some(query) => Redirect::temporary(&format!("{link}/link{rest}?{query}")),
                    None => Redirect::temporary(&format!("{link}/link{rest}")),
                }
            }),
        )
}

pub trait Assets: Send + Sync + 'static {
    fn get(&self, path: &str) -> Option<Cow<'static, [u8]>>;

    /// Every file's path, relative to the build.
    fn paths(&self) -> Vec<String>;
}

struct DirAssets(PathBuf);

fn walk(root: &std::path::Path, dir: &std::path::Path, found: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(root, &path, found);
        } else if let Ok(rel) = path.strip_prefix(root) {
            found.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

impl Assets for DirAssets {
    fn get(&self, path: &str) -> Option<Cow<'static, [u8]>> {
        std::fs::read(self.0.join(path)).ok().map(Cow::Owned)
    }

    fn paths(&self) -> Vec<String> {
        let mut found = Vec::new();
        walk(&self.0, &self.0, &mut found);
        found
    }
}

pub struct Dashboard {
    assets: Arc<dyn Assets>,
    base_path: String,
    config: Bytes,
    metadata: Bytes,
    /// Text files compiled into the binary, rewritten once rather than on
    /// every request. Files read from disk can change, so they aren't kept.
    rewritten: Mutex<HashMap<String, Bytes>>,
    loopback: bool,
    scripts: Vec<String>,
    /// Each page's directory, by segment, `_` where any segment fits.
    shells: Vec<Vec<String>>,
}

impl Dashboard {
    pub fn new(assets: Arc<dyn Assets>, config: &Config) -> Self {
        let mut scripts = Vec::new();
        let mut pages: Vec<String> = assets
            .paths()
            .into_iter()
            .filter(|path| path.ends_with(".html"))
            .collect();
        pages.sort();
        let shells = pages
            .iter()
            .filter_map(|page| page.strip_suffix("index.html"))
            .filter(|dir| dir.is_empty() || dir.ends_with('/'))
            .map(|dir| {
                dir.split('/')
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .collect();
        for page in pages {
            if let Some(raw) = assets.get(&page)
                && let Ok(text) = std::str::from_utf8(&raw)
            {
                inline_script_hashes(text, &mut scripts);
            }
        }
        Self {
            scripts,
            shells,
            assets,
            base_path: config.base_path.clone().unwrap_or_default(),
            config: Bytes::from(dashboard_json(config).to_string()),
            metadata: Bytes::from(client_metadata(config).to_string()),
            rewritten: Default::default(),
            loopback: is_loopback(&config.public_url),
        }
    }

    /// `rel` is the path under the mount. A page is its `index.html`; a path
    /// with no page of its own is the most literal `_` shell that fits, as the
    /// build's `_redirects` says; anything else that isn't a file is the root
    /// page, which says there's nothing there.
    pub fn respond(&self, rel: &str) -> Response {
        let mut res = self.find(rel);
        res.headers_mut().insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        res
    }

    fn find(&self, rel: &str) -> Response {
        let rel = rel.trim_start_matches('/');
        match rel {
            "dashboard.json" => return generated(self.config.clone()),
            "client-metadata.json" => return generated(self.metadata.clone()),
            _ => {}
        }
        let segments: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
        if segments
            .iter()
            .any(|s| *s == "." || *s == ".." || s.contains('\\'))
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        let joined = segments.join("/");
        if !joined.is_empty()
            && !rel.ends_with('/')
            && let Some(res) = self.file(&joined)
        {
            return res;
        }
        if let Some(shell) = self.shell(&segments)
            && let Some(res) = self.file(&shell)
        {
            return res;
        }
        let named_file = segments.last().is_some_and(|last| last.contains('.'));
        if named_file {
            return StatusCode::NOT_FOUND.into_response();
        }
        self.file("index.html")
            .unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
    }

    /// The page for `segments`: each one as written where a page has it,
    /// else `_`, left to right. Only the build's own pages are looked at.
    fn shell(&self, segments: &[&str]) -> Option<String> {
        self.shells
            .iter()
            .filter(|page| {
                page.len() == segments.len()
                    && page.iter().zip(segments).all(|(p, s)| p == s || p == "_")
            })
            .min_by_key(|page| page.iter().map(|p| p == "_").collect::<Vec<_>>())
            .map(|page| match page.is_empty() {
                true => "index.html".to_string(),
                false => format!("{}/index.html", page.join("/")),
            })
    }

    fn file(&self, rel: &str) -> Option<Response> {
        let raw = self.assets.get(rel)?;
        let mime = mime_guess::from_path(rel).first_or_octet_stream();
        let rewrite = std::path::Path::new(rel)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| REWRITTEN_EXTENSIONS.contains(&e));
        let bytes = match raw {
            Cow::Borrowed(raw) if !rewrite => Bytes::from_static(raw),
            Cow::Owned(raw) if !rewrite => Bytes::from(raw),
            Cow::Borrowed(raw) => {
                let mut cache = self.rewritten.lock().unwrap_or_else(|e| e.into_inner());
                cache
                    .entry(rel.to_string())
                    .or_insert_with(|| self.rewrite(raw))
                    .clone()
            }
            Cow::Owned(raw) => self.rewrite(&raw),
        };
        let cache = if rel.starts_with("_astro/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        let csp = (mime.essence_str() == "text/html")
            .then(|| csp_for(&bytes, &self.scripts, self.loopback));
        let mut res = (
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_str(mime.as_ref())
                        .unwrap_or(HeaderValue::from_static("application/octet-stream")),
                ),
                (header::CACHE_CONTROL, HeaderValue::from_static(cache)),
            ],
            bytes,
        )
            .into_response();
        if let Some(csp) = csp {
            res.headers_mut()
                .insert(header::CONTENT_SECURITY_POLICY, csp);
        }
        Some(res)
    }

    /// A text file that isn't UTF-8 can't be searched for the sentinel
    /// without corrupting it, so it goes out as it is.
    fn rewrite(&self, raw: &[u8]) -> Bytes {
        match std::str::from_utf8(raw) {
            Ok(text) => Bytes::from(text.replace(BASE_PATH_SENTINEL, &self.base_path)),
            Err(_) => Bytes::copy_from_slice(raw),
        }
    }
}

fn generated(body: Bytes) -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
        ],
        body,
    )
        .into_response()
}

#[cfg(feature = "embedded-dashboard")]
mod embedded {
    use std::borrow::Cow;
    use std::sync::Arc;

    use super::Assets;

    /// A checkout that hasn't fetched the dashboard compiles with nothing in
    /// it, and serves the root page's 404 until it has.
    #[derive(rust_embed::Embed)]
    #[folder = "dashboard/package/dist/embedded/"]
    #[allow_missing = true]
    pub(super) struct Build;

    pub(super) struct RustEmbedAssets;

    impl Assets for RustEmbedAssets {
        fn get(&self, path: &str) -> Option<Cow<'static, [u8]>> {
            Build::get(path).map(|f| f.data)
        }

        fn paths(&self) -> Vec<String> {
            Build::iter().map(|path| path.into_owned()).collect()
        }
    }

    pub(super) fn assets() -> Arc<dyn Assets> {
        Arc::new(RustEmbedAssets)
    }

    pub(super) fn holds_dashboard() -> bool {
        Build::get("index.html").is_some()
    }
}

#[cfg(not(feature = "embedded-dashboard"))]
mod embedded {
    use std::sync::Arc;

    use super::Assets;

    pub(super) fn assets() -> Arc<dyn Assets> {
        unreachable!("`source` answers Embedded only when the feature is on")
    }

    pub(super) fn holds_dashboard() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_dir_wins_whenever_it_is_set() {
        for embedded in [true, false] {
            assert!(matches!(
                source_with(Some("/srv/static"), embedded),
                Source::Dir(p) if p == std::path::Path::new("/srv/static")
            ));
        }
    }

    #[test]
    fn unset_it_is_the_embedded_copy_or_none() {
        assert!(matches!(source_with(None, true), Source::Embedded));
        assert!(matches!(source_with(None, false), Source::None));
    }

    struct MapAssets(HashMap<&'static str, &'static [u8]>);

    impl Assets for MapAssets {
        fn get(&self, path: &str) -> Option<Cow<'static, [u8]>> {
            self.0.get(path).map(|b| Cow::Borrowed(*b))
        }

        fn paths(&self) -> Vec<String> {
            self.0.keys().map(|path| path.to_string()).collect()
        }
    }

    fn build() -> Arc<dyn Assets> {
        Arc::new(MapAssets(HashMap::from([
            (
                "index.html",
                b"<a href=\"/__HAPPYVIEW_BP__/dashboard/lexicons\">root</a>".as_slice(),
            ),
            ("lexicons/index.html", b"lexicons".as_slice()),
            ("lexicons/new/index.html", b"new".as_slice()),
            ("lexicons/_/index.html", b"lexicon".as_slice()),
            ("lexicons/_/records/_/_/index.html", b"record".as_slice()),
            ("plugins/add/_/_/index.html", b"registry plugin".as_slice()),
            ("scripts/_/edit/index.html", b"edit".as_slice()),
            (
                "settings/index.html",
                b"<script type=\"module\" src=\"/_astro/a.js\"></script><script>go()</script><script>go()</script>".as_slice(),
            ),
            (
                "_astro/app.js",
                b"fetch(\"/__HAPPYVIEW_BP__/admin\")".as_slice(),
            ),
            ("logo.png", b"\x89PNG/__HAPPYVIEW_BP__".as_slice()),
        ])))
    }

    fn config(base_path: Option<&str>) -> Config {
        let mut config = crate::test_support::test_config(crate::db::DatabaseBackend::Sqlite);
        config.public_url = "https://hv.example".into();
        config.base_path = base_path.map(str::to_string);
        config
    }

    fn dashboard(base_path: Option<&str>) -> Dashboard {
        Dashboard::new(build(), &config(base_path))
    }

    async fn body(res: Response) -> String {
        use http_body_util::BodyExt;
        String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
    }

    #[tokio::test]
    async fn pages_carry_a_policy_that_names_their_inline_scripts() {
        let d = dashboard(None);
        let res = d.respond("/settings");
        let csp = res.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .to_string();
        let go = format!(
            "'sha256-{}'",
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(b"go()"))
        );
        assert!(csp.contains(&format!("script-src 'self' {go};")), "{csp}");
        assert_eq!(csp.matches("sha256-").count(), 1);
        for directive in [
            "worker-src 'self' blob:",
            "style-src 'self' 'unsafe-inline'",
            "img-src 'self' data: blob: https:",
            "connect-src 'self' https:;",
            "frame-ancestors 'none'",
            "object-src 'none'",
            "base-uri 'self'",
        ] {
            assert!(csp.contains(directive), "{directive} in {csp}");
        }
        assert_eq!(res.headers()["x-content-type-options"], "nosniff");
        let elsewhere = d.respond("/lexicons");
        assert!(
            elsewhere.headers()["content-security-policy"]
                .to_str()
                .unwrap()
                .contains(&go)
        );
    }

    #[tokio::test]
    async fn only_pages_carry_the_policy_and_every_answer_is_nosniff() {
        let d = dashboard(None);
        for rel in ["/_astro/app.js", "/logo.png", "/dashboard.json", "/nope.js"] {
            let res = d.respond(rel);
            assert!(
                res.headers().get("content-security-policy").is_none(),
                "{rel}"
            );
            assert_eq!(res.headers()["x-content-type-options"], "nosniff", "{rel}");
        }
    }

    #[test]
    fn a_loopback_instance_also_connects_to_loopback_http() {
        assert!(
            csp_for(b"", &[], true)
                .to_str()
                .unwrap()
                .contains("connect-src 'self' https: http://127.0.0.1:* http://localhost:*;")
        );
        assert!(
            !csp_for(b"", &[], false)
                .to_str()
                .unwrap()
                .contains("127.0.0.1")
        );
        assert!(is_loopback("http://127.0.0.1:3000"));
        assert!(!is_loopback("https://hv.example"));
    }

    #[tokio::test]
    async fn serves_a_page_with_or_without_its_slash() {
        let d = dashboard(None);
        assert_eq!(body(d.respond("/lexicons")).await, "lexicons");
        assert_eq!(body(d.respond("/lexicons/")).await, "lexicons");
        let res = d.respond("/lexicons/new");
        assert_eq!(res.headers()["content-type"], "text/html");
        assert_eq!(res.headers()["cache-control"], "no-cache");
        assert_eq!(body(res).await, "new");
    }

    #[tokio::test]
    async fn a_path_with_no_page_gets_the_most_literal_shell() {
        let d = dashboard(None);
        assert_eq!(
            body(d.respond("/lexicons/app.bsky.feed.post")).await,
            "lexicon"
        );
        assert_eq!(
            body(d.respond("/lexicons/a.b.c/records/did:plc:x/3k")).await,
            "record"
        );
        assert_eq!(
            body(d.respond("/plugins/add/did:plc:x/meili")).await,
            "registry plugin"
        );
        assert_eq!(body(d.respond("/scripts/query.example/edit")).await, "edit");
        assert_eq!(body(d.respond("/lexicons/new")).await, "new");
        let deep = format!("/lexicons{}", "/x".repeat(200));
        assert!(body(d.respond(&deep)).await.contains("root"));
    }

    #[tokio::test]
    async fn anything_else_is_the_root_page_unless_it_names_a_file() {
        let d = dashboard(None);
        assert_eq!(
            body(d.respond("/nowhere/at/all")).await,
            "<a href=\"/dashboard/lexicons\">root</a>"
        );
        assert_eq!(d.respond("/_astro/missing.js").status(), 404);
    }

    #[tokio::test]
    async fn never_leaves_the_build() {
        assert_eq!(dashboard(None).respond("/../Cargo.toml").status(), 404);
        assert_eq!(dashboard(None).respond("/lexicons/../../x").status(), 404);
    }

    #[tokio::test]
    async fn swaps_the_sentinel_for_the_base_path() {
        let d = dashboard(Some("/hv"));
        assert_eq!(
            body(d.respond("/_astro/app.js")).await,
            "fetch(\"/hv/admin\")"
        );
        assert_eq!(
            body(d.respond("/")).await,
            "<a href=\"/hv/dashboard/lexicons\">root</a>"
        );
        let d = dashboard(None);
        let res = d.respond("/_astro/app.js");
        assert_eq!(
            res.headers()["cache-control"],
            "public, max-age=31536000, immutable"
        );
        assert_eq!(body(res).await, "fetch(\"/admin\")");
    }

    #[tokio::test]
    async fn leaves_binary_and_non_utf8_files_alone() {
        use http_body_util::BodyExt;
        let res = dashboard(Some("/hv")).respond("/logo.png");
        assert_eq!(res.headers()["content-type"], "image/png");
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..], b"\x89PNG/__HAPPYVIEW_BP__");

        let assets = Arc::new(MapAssets(HashMap::from([(
            "a.js",
            b"\xff/__HAPPYVIEW_BP__".as_slice(),
        )])));
        let res = Dashboard::new(assets, &config(Some("/hv"))).respond("/a.js");
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..], b"\xff/__HAPPYVIEW_BP__");
    }

    #[tokio::test]
    async fn writes_its_config_and_client_metadata_for_the_public_url() {
        let d = dashboard(Some("/hv"));
        let config: serde_json::Value =
            serde_json::from_str(&body(d.respond("/dashboard.json")).await).unwrap();
        assert_eq!(config["instanceUrl"], "https://hv.example/hv");
        assert_eq!(config["clientKey"], "hvc_dashboard");
        assert_eq!(
            config["clientId"],
            "https://hv.example/hv/dashboard/client-metadata.json"
        );
        let metadata: serde_json::Value =
            serde_json::from_str(&body(d.respond("/client-metadata.json")).await).unwrap();
        assert_eq!(metadata["client_id"], config["clientId"]);
        assert_eq!(
            metadata["redirect_uris"],
            serde_json::json!(["https://hv.example/hv/dashboard/callback"])
        );
        assert_eq!(metadata["scope"], "atproto include:dev.happyview.adminFull");
        assert_eq!(metadata["token_endpoint_auth_method"], "none");
    }

    #[test]
    fn the_dashboard_url_is_dashboard_url_then_the_own_copy() {
        let mut c = config(None);
        c.static_dir = Some("/srv/static".into());
        assert_eq!(url(&c).as_deref(), Some("https://hv.example/dashboard"));
        c.dashboard_url = Some("https://admin.example/".into());
        assert_eq!(url(&c).as_deref(), Some("https://admin.example"));
        assert_eq!(
            page(&c, "/linked-repos").as_deref(),
            Some("https://admin.example/linked-repos")
        );
    }

    #[tokio::test]
    async fn old_pages_and_the_root_go_to_the_dashboard() {
        use axum::body::Body;
        use tower::ServiceExt;

        let mut c = config(None);
        c.static_dir = Some(tempfile::tempdir().unwrap().path().to_str().unwrap().into());
        let app = attach(Router::<()>::new(), &c);
        let location = |uri: &'static str| {
            let app = app.clone();
            async move {
                let res = app
                    .oneshot(axum::http::Request::get(uri).body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                res.headers()["location"].to_str().unwrap().to_string()
            }
        };
        assert_eq!(location("/").await, "/dashboard/");
        assert_eq!(location("/login").await, "/dashboard/");
        assert_eq!(location("/setup").await, "/dashboard/setup");
        assert_eq!(
            location("/link/start?token=abc").await,
            "/dashboard/link/start?token=abc"
        );

        let mut c = config(None);
        c.dashboard_url = Some("https://admin.example".into());
        let app = attach(Router::<()>::new(), &c);
        let res = app
            .oneshot(
                axum::http::Request::get("/link/result?status=ok")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res.headers()["location"],
            "https://admin.example/link/result?status=ok"
        );
    }

    /// Only meaningful where a real build was embedded: a checkout without
    /// one compiles too, and this is what notices.
    #[cfg(feature = "embedded-dashboard")]
    #[test]
    #[ignore = "needs scripts/fetch-dashboard.sh; CI's frontend job runs it"]
    fn the_embedded_copy_holds_the_dashboard() {
        use embedded::{Build, RustEmbedAssets};

        let has_sentinel = Build::iter().any(|name| {
            (name.ends_with(".html") || name.ends_with(".js"))
                && RustEmbedAssets.get(&name).is_some_and(|bytes| {
                    String::from_utf8_lossy(&bytes).contains(BASE_PATH_SENTINEL)
                })
        });
        assert!(
            has_sentinel,
            "the embedded dashboard was not built with the base path sentinel"
        );
        assert!(RustEmbedAssets.get("index.html").is_some());
        assert!(RustEmbedAssets.get("lexicons/_/index.html").is_some());
        assert!(matches!(source(None), Source::Embedded));
    }
}
