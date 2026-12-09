//! The web home's page (spec 3.3 §5.1, §10 S1): the React app built from `adk-surface/web`,
//! embedded in the binary and served at `/ui/`.

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use rust_embed::RustEmbed;

/// Where the page is served (spec 3.3 §5.1).
pub const HOME_PATH: &str = "/ui/";

/// The page may load only what it ships with and talk only to the server that served it.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; connect-src 'self'; \
     img-src 'self' data: blob:; style-src 'self'; script-src 'self'; font-src 'self'; \
     object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'";

/// The page's policy for a request to `headers`' host: [`CONTENT_SECURITY_POLICY`], with the
/// voice socket on that same host, `ws://{host} wss://{host}`, which not every browser counts
/// as `'self'` (spec 3.3 §5.6). The host is the one the server's host guard admitted; one
/// that is not a plain host and port gets no socket.
///
/// With an apps origin (spec 3.3 §6.1 `genui-apps`), `frame-src` names it and nothing else:
/// the page frames apps from MCP servers there, sandboxed, and frames nothing without one.
fn content_security_policy(headers: &HeaderMap, frames: Option<&str>) -> String {
    let host = headers.get(header::HOST).and_then(|host| host.to_str().ok()).filter(|host| {
        !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c))
    });
    let mut policy = match host {
        Some(host) => CONTENT_SECURITY_POLICY.replacen(
            "connect-src 'self'",
            &format!("connect-src 'self' ws://{host} wss://{host}"),
            1,
        ),
        None => CONTENT_SECURITY_POLICY.to_string(),
    };
    if let Some(frames) = frames {
        policy.push_str(&format!("; frame-src {}", frame_sources(frames)));
    }
    policy
}

/// The page's `frame-src` for the apps origin `frames`: the origin itself and, for a
/// `localhost` one, its per-server subdomains (`McpAppsHostBuilder::origin_per_server`).
fn frame_sources(frames: &str) -> String {
    match frames.split_once("://") {
        Some((scheme, rest)) if rest.starts_with("localhost") && !frames.contains(' ') => {
            format!("{frames} {scheme}://*.{rest}")
        }
        _ => frames.to_string(),
    }
}

#[derive(RustEmbed)]
#[folder = "assets/web"]
struct Assets;

/// The web home's page as root routes (spec 3.3 §5.1, §10 S1): `/` redirects to `/ui/`,
/// which serves the app; its sections (`/ui/today`, `/ui/memory`, `/ui/developer`) and every
/// decision's deep link (`/ui/decisions/<id>`, §7.2) serve the same page. Mount it with
/// `ServerBuilder::add_root_routes`, beside [`router`](super::router) under `/api`, which is
/// what the page reads and acts through.
///
/// The page itself is public, like any static asset; every route it calls needs the caller
/// the server's auth middleware admits (S-I8). `index.html` carries a strict content
/// security policy: scripts, styles and fonts from the server only, no framing.
///
/// # Example
///
/// ```rust,no_run
/// use std::sync::Arc;
/// use adk_surface::{LocalSource, SurfaceEngine};
///
/// # fn example(source: LocalSource, builder: adk_server::ServerBuilder) {
/// let engine = SurfaceEngine::builder(Arc::new(source)).build();
/// let builder = builder
///     .add_api_routes(adk_surface::web::router(engine))
///     .add_root_routes(adk_surface::web::home());
/// # let _ = builder;
/// # }
/// ```
pub fn home() -> Router {
    routes(None, false)
}

/// How [`home_with`] serves the web home's page.
///
/// # Example
///
/// ```rust
/// use adk_surface::web::HomeOptions;
///
/// let options = HomeOptions::new().inspect_only();
/// # let _ = options;
/// ```
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct HomeOptions {
    inspect_only: bool,
}

impl HomeOptions {
    /// The page as [`home`] serves it.
    pub fn new() -> Self {
        Self::default()
    }

    /// Serves the page for inspecting runs only: the developer panel alone, its session
    /// picker over the roster, and no control that acts — no Stop all, thread composer,
    /// decision answer or command palette action. For a server that shows runs it does not
    /// steer, such as a finished run's trace.
    ///
    /// The page offers no action; the API routes it reads keep what they accept, so a
    /// source that must refuse changes refuses them itself.
    pub fn inspect_only(mut self) -> Self {
        self.inspect_only = true;
        self
    }
}

/// [`home`] served as `options` set.
///
/// # Example
///
/// ```rust
/// use adk_surface::web::{HomeOptions, home_with};
///
/// // The developer panel alone, for a server that serves recorded runs.
/// let page = home_with(HomeOptions::new().inspect_only());
/// # let _ = page;
/// ```
pub fn home_with(options: HomeOptions) -> Router {
    routes(None, options.inspect_only)
}

/// [`home`] for a home that frames apps from MCP servers on `apps_origin` (spec 3.3 §6.1
/// `genui-apps`): the page's policy adds `frame-src` with that origin alone.
///
/// # Example
///
/// ```rust
/// let page = adk_surface::web::home_with_apps_origin("http://127.0.0.1:41234");
/// # let _ = page;
/// ```
#[cfg(feature = "genui-apps")]
pub fn home_with_apps_origin(apps_origin: &str) -> Router {
    let origin = apps_origin.trim_end_matches('/');
    // Only an origin goes into the policy: no spaces, quotes or directives.
    let plain = origin.split_once("://").is_some_and(|(scheme, rest)| {
        matches!(scheme, "http" | "https")
            && !rest.is_empty()
            && rest.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c))
    });
    routes(plain.then(|| std::sync::Arc::from(origin)), false)
}

/// The page tells the app it serves runs for inspection with this tag in its head.
const INSPECT_ONLY_TAG: &str = r#"<meta name="adk-home-mode" content="inspect" />"#;

fn routes(frames: Option<std::sync::Arc<str>>, inspect_only: bool) -> Router {
    let page = frames.clone();
    Router::new()
        .route("/", get(|| async { Redirect::to(HOME_PATH) }))
        .route("/ui", get(|| async { Redirect::to(HOME_PATH) }))
        .route(
            HOME_PATH,
            get(move |headers: HeaderMap| {
                let frames = page.clone();
                async move { embedded("index.html", &headers, frames.as_deref(), inspect_only) }
            }),
        )
        .route(
            "/ui/{*path}",
            get(move |uri: Uri, headers: HeaderMap| {
                let frames = frames.clone();
                async move { asset(uri, headers, frames.as_deref(), inspect_only) }
            }),
        )
}

fn asset(uri: Uri, headers: HeaderMap, frames: Option<&str>, inspect_only: bool) -> Response {
    let path = uri.path().trim_start_matches(HOME_PATH);
    if Assets::get(path).is_some() {
        return embedded(path, &headers, frames, inspect_only);
    }
    // A section of the app (`/ui/today`) is the page; a missing file is not. A decision's deep
    // link (spec 3.3 §7.2) is always the page: its id may contain a dot.
    if !path.starts_with("decisions/")
        && path.rsplit('/').next().is_some_and(|name| name.contains('.'))
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    embedded("index.html", &headers, frames, inspect_only)
}

fn embedded(path: &str, headers: &HeaderMap, frames: Option<&str>, inspect_only: bool) -> Response {
    let Some(file) = Assets::get(path) else {
        return (
            StatusCode::NOT_FOUND,
            "the web home's assets are missing from this build: run `npm run verify` in \
             adk-surface/web",
        )
            .into_response();
    };
    let page = path == "index.html";
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let policy = page.then(|| content_security_policy(headers, frames));
    let body = if page && inspect_only {
        Body::from(String::from_utf8_lossy(&file.data).replacen(
            "</head>",
            &format!("{INSPECT_ONLY_TAG}\n  </head>"),
            1,
        ))
    } else {
        Body::from(file.data)
    };
    let mut response = body.into_response();
    let headers = response.headers_mut();
    if let Ok(value) = header::HeaderValue::from_str(mime.as_ref()) {
        headers.insert(header::CONTENT_TYPE, value);
    }
    // Built assets carry a content hash in their names; the page that names them does not,
    // nor do the phone's service worker, manifest and icons, whose names browsers fix
    // (spec 3.3 §5.4).
    let fixed_name =
        path == "sw.js" || path == "manifest.webmanifest" || path.starts_with("icons/");
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static(if page || fixed_name {
            "no-cache"
        } else {
            "public, max-age=31536000, immutable"
        }),
    );
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
    headers.insert(header::REFERRER_POLICY, header::HeaderValue::from_static("no-referrer"));
    if let Some(value) = policy.and_then(|policy| header::HeaderValue::from_str(&policy).ok()) {
        headers.insert(header::CONTENT_SECURITY_POLICY, value);
    }
    response
}
