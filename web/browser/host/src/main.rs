//! Local static host for the browser build. In a hosted deployment an edge
//! server can serve the same directory and route the API paths directly.
mod proxy;
#[cfg(test)]
mod tests;

use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    serve::ListenerExt,
};
use std::{env, path::PathBuf, sync::Arc};
use tokio::net::TcpListener;
use tower_http::services::ServeDir;

const USAGE: &str = "Usage: horizon-browser-host [--port PORT] [--bridge-port PORT]";
const CSP: &str = "default-src 'self'; img-src 'self' data:; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self' blob:; frame-ancestors 'none'; object-src 'none'; base-uri 'none'";

struct Site {
    hosts: Vec<HeaderValue>,
    bridge: Option<u16>,
}

// Never make a newly created state file, dotfile or build artifact public.
fn asset(path: &str) -> bool {
    match path {
        "/index.html" | "/launcher.html" | "/launcher.css" | "/launcher.js" | "/mark.svg"
        | "/main.js" | "/game-worker.js" | "/styles.css" | "/horizon.wasm" | "/resources.bin"
        | "/resources.json" => true,
        _ => match path.trim_start_matches('/').split_once('/') {
            Some(("wasi" | "window" | "gpu" | "audio", file)) => {
                file.strip_suffix(".js").is_some_and(|stem| {
                    !stem.is_empty() && stem.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                })
            }
            Some(("media", file)) => file.split_once('.').is_some_and(|(hash, ext)| {
                hash.len() == 64
                    && hash.bytes().all(|c| c.is_ascii_hexdigit())
                    && matches!(ext, "bin" | "json" | "ogg")
            }),
            _ => false,
        },
    }
}

async fn serve(State(site): State<Arc<Site>>, mut request: Request, next: Next) -> Response {
    if !request
        .headers()
        .get(header::HOST)
        .is_some_and(|host| site.hosts.contains(host))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let path = request.uri().path();
    if let Some(port) = site.bridge
        && matches!(
            path,
            "/session" | "/login" | "/device" | "/callback" | "/logout" | "/socket" | "/pack"
        )
    {
        return proxy::forward(request, port).await;
    }
    let media = path.starts_with("/media/");
    let root = path == "/";
    if root {
        *request.uri_mut() = Uri::from_static(if site.bridge.is_some() {
            "/launcher.html"
        } else {
            "/index.html"
        });
    } else if !asset(path) {
        return StatusCode::NOT_FOUND.into_response();
    }
    // ServeDir would reuse a newer cached file after a rollback. Require an
    // exact date match and always reload /, which can switch between pages.
    let since = request.headers_mut().remove(header::IF_MODIFIED_SINCE);
    let mut response = next.run(request).await;
    if !root
        && response.status() == StatusCode::OK
        && let Some(date) = since
        && response.headers().get(header::LAST_MODIFIED) == Some(&date)
    {
        response = StatusCode::NOT_MODIFIED.into_response();
    }
    let status = response.status();
    let cache = if root || status.is_client_error() || status.is_server_error() {
        "no-store"
    } else if media {
        "private, max-age=31536000, immutable"
    } else {
        "private, no-cache"
    };
    for (name, value) in [
        ("cross-origin-opener-policy", "same-origin"),
        ("cross-origin-embedder-policy", "require-corp"),
        ("cross-origin-resource-policy", "same-origin"),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "same-origin"),
        ("content-security-policy", CSP),
        ("cache-control", cache),
        ("vary", "Accept-Encoding"),
    ] {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
}

// A TLS proxy such as Funnel preserves the browser's original Host header.
// Match an explicitly configured site, never a forwarded host supplied by a client.
fn site_hosts(port: u16, origin: Option<&str>) -> Result<Vec<HeaderValue>, &'static str> {
    let Some(origin) = origin else {
        return Ok(vec![
            format!("localhost:{port}").parse().unwrap(),
            format!("127.0.0.1:{port}").parse().unwrap(),
        ]);
    };
    let error = "Set HORIZON_BROWSER_ORIGIN to the exact HTTPS site origin or local HTTP origin.";
    let url = origin.parse::<Uri>().map_err(|_| error)?;
    let authority = url.authority().ok_or(error)?;
    if authority.as_str().contains('@')
        || origin != format!("{}://{authority}", url.scheme_str().ok_or(error)?)
    {
        return Err(error);
    }
    match (url.scheme_str(), url.host()) {
        (Some("https"), Some(_)) | (Some("http"), Some("127.0.0.1" | "localhost")) => (),
        _ => return Err(error),
    }
    Ok(vec![authority.as_str().parse().map_err(|_| error)?])
}

fn router(root: PathBuf, hosts: Vec<HeaderValue>, bridge: Option<u16>) -> Router {
    let site = Arc::new(Site { hosts, bridge });
    let files = ServeDir::new(root)
        .append_index_html_on_directories(false)
        .precompressed_br()
        .precompressed_gzip();
    Router::new()
        .fallback_service(files)
        .layer(middleware::from_fn_with_state(site, serve))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut port = 3000;
    let mut bridge = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => port = args.next().ok_or(USAGE)?.parse::<u16>()?,
            "--bridge-port" => bridge = Some(args.next().ok_or(USAGE)?.parse::<u16>()?),
            "--help" | "-h" => {
                println!(
                    "{USAGE}\n\nServe HORIZON_BROWSER_SITE (default .local/browser) on localhost."
                );
                return Ok(());
            }
            _ => return Err(USAGE.into()),
        }
    }
    let root = env::var_os("HORIZON_BROWSER_SITE")
        .filter(|s| !s.is_empty())
        .map_or_else(|| PathBuf::from(".local/browser"), PathBuf::from);
    let mut required = vec![
        "index.html",
        "horizon.wasm",
        "resources.bin",
        "resources.json",
    ];
    if bridge.is_some() {
        required.extend([
            "launcher.html",
            "launcher.js",
            "launcher.css",
            "mark.svg",
            "wasi/network.js",
        ]);
    }
    for name in required {
        if !root.join(name).is_file() {
            return Err(
                format!("Missing {name}. Run python3 tools/browser.py build first.").into(),
            );
        }
    }
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let port = listener.local_addr()?.port();
    if bridge.is_some_and(|p| p == 0 || p == port) {
        return Err("Choose a separate, nonzero multiplayer port.".into());
    }
    let origin = env::var("HORIZON_BROWSER_ORIGIN").ok();
    let hosts = site_hosts(port, origin.as_deref())?;
    let url = origin.unwrap_or_else(|| format!("http://localhost:{port}"));
    println!("Horizon ready at {url}/");
    // ServeDir can send the headers before the first file read finishes.
    // Don't hold a short body (or a proxied game packet) for a delayed ACK.
    let listener = listener.tap_io(|socket| {
        let _ = socket.set_nodelay(true);
    });
    axum::serve(listener, router(root, hosts, bridge)).await?;
    Ok(())
}
