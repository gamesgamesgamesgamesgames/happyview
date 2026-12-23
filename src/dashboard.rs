//! The dashboard, served under `/dashboard`: its files, from a directory on
//! disk or the copy compiled into the binary, and the two files it needs that
//! only the instance can write.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use bytes::Bytes;

use crate::config::Config;

/// Where the dashboard lives on an instance that serves it.
pub const MOUNT: &str = "/dashboard";

/// What the build writes in place of the base path. Each text file has it
/// replaced by the configured `BASE_PATH`, or removed, as it is served.
pub const BASE_PATH_SENTINEL: &str = "/__HAPPYVIEW_BP__";

const REWRITTEN_EXTENSIONS: &[&str] = &["html", "js", "css"];

pub enum Source {
    Dir(PathBuf),
    Embedded,
    None,
}

/// `STATIC_DIR` always wins, so the Docker image and a customised dashboard
/// keep working. Unset, a build with the dashboard serves its own copy, and a
/// headless build serves none.
pub fn source(static_dir: Option<&str>) -> Source {
    source_with(static_dir, cfg!(feature = "embedded-dashboard"))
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

    fn exists(&self, path: &str) -> bool {
        self.get(path).is_some()
    }
}

struct DirAssets(PathBuf);

impl Assets for DirAssets {
    fn get(&self, path: &str) -> Option<Cow<'static, [u8]>> {
        std::fs::read(self.0.join(path)).ok().map(Cow::Owned)
    }

    fn exists(&self, path: &str) -> bool {
        self.0.join(path).is_file()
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
}

impl Dashboard {
    pub fn new(assets: Arc<dyn Assets>, config: &Config) -> Self {
        Self {
            assets,
            base_path: config.base_path.clone().unwrap_or_default(),
            config: Bytes::from(dashboard_json(config).to_string()),
            metadata: Bytes::from(client_metadata(config).to_string()),
            rewritten: Default::default(),
        }
    }

    /// `rel` is the path under the mount. A page is its `index.html`; a path
    /// with no page of its own is the most literal `_` shell that fits, as the
    /// build's `_redirects` says; anything else that isn't a file is the root
    /// page, which says there's nothing there.
    pub fn respond(&self, rel: &str) -> Response {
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
        if let Some(shell) = self.shell(&segments, String::new())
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
    /// else `_`, left to right.
    fn shell(&self, segments: &[&str], prefix: String) -> Option<String> {
        match segments.split_first() {
            None => {
                let page = format!("{prefix}index.html");
                self.assets.exists(&page).then_some(page)
            }
            Some((first, rest)) => self
                .shell(rest, format!("{prefix}{first}/"))
                .or_else(|| self.shell(rest, format!("{prefix}_/"))),
        }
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
        Some(
            (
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
                .into_response(),
        )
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

    /// A checkout without a build compiles with nothing in it, and serves
    /// the root page's 404 until `dashboard/` is built.
    #[derive(rust_embed::Embed)]
    #[folder = "dashboard/dist/"]
    #[allow_missing = true]
    pub(super) struct Build;

    pub(super) struct RustEmbedAssets;

    impl Assets for RustEmbedAssets {
        fn get(&self, path: &str) -> Option<Cow<'static, [u8]>> {
            Build::get(path).map(|f| f.data)
        }
    }

    pub(super) fn assets() -> Arc<dyn Assets> {
        Arc::new(RustEmbedAssets)
    }
}

#[cfg(not(feature = "embedded-dashboard"))]
mod embedded {
    use std::sync::Arc;

    use super::Assets;

    pub(super) fn assets() -> Arc<dyn Assets> {
        unreachable!("`source` answers Embedded only when the feature is on")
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
    #[ignore = "needs dashboard/dist; CI's frontend job runs it"]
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
            "dashboard/dist was not built with the base path sentinel"
        );
        assert!(RustEmbedAssets.get("index.html").is_some());
        assert!(RustEmbedAssets.get("lexicons/_/index.html").is_some());
    }
}
