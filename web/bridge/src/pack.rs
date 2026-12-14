//! Server pack hosts need not opt into browser CORS. Fetch a ZIP for an
//! active player with the game's headers, never browser cookies or tokens.
use super::{Shared, relay::Sockets};
use axum::{
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, TryStreamExt, stream};
use horizon_protocol::resource_pack::{MAX_SIZE, NET_TIMEOUT, headers};
use reqwest::{Url, dns, redirect};
use std::{
    io,
    net::IpAddr,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;

// A session can stream one pack at a time, starting only after game login.
// Hold the reservation through the last byte or a cancelled HTTP request.
struct Download(watch::Receiver<Mutex<Sockets>>);

impl Drop for Download {
    fn drop(&mut self) {
        self.0.borrow().lock().unwrap().downloading = false;
    }
}

struct PublicHosts;

impl dns::Resolve for PublicHosts {
    fn resolve(&self, name: dns::Name) -> dns::Resolving {
        Box::pin(async move {
            // Pass only the checked addresses to the connector. No second
            // lookup can point this request or a redirect at a local service.
            let addresses = tokio::net::lookup_host((name.as_str().to_owned(), 0))
                .await?
                .filter(|addr| horizon_protocol::is_public(addr.ip()));
            Ok(Box::new(addresses) as dns::Addrs)
        })
    }
}

fn allowed(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port() != Some(0)
        // IP literals bypass the DNS resolver.
        && url.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .map_or(true, horizon_protocol::is_public)
        })
}

pub fn client() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .referer(false)
        .dns_resolver(Arc::new(PublicHosts))
        .connect_timeout(NET_TIMEOUT)
        .read_timeout(NET_TIMEOUT)
        .redirect(redirect::Policy::custom(|attempt| {
            if attempt.previous().len() <= 5 && allowed(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
}

pub async fn download(
    State(app): State<Shared>,
    browser: HeaderMap,
    url: String,
) -> Result<Response, StatusCode> {
    let (player, mut download) = app
        .with_session(&browser, |s| {
            let sockets = s.sockets.borrow();
            let mut active = sockets.lock().unwrap();
            if active.games == 0 {
                return Err("offline");
            }
            if active.downloading {
                return Err("busy");
            }
            active.downloading = true;
            Ok((s.player.clone(), Download(s.sockets.subscribe())))
        })
        .await
        .map_err(|error| match error {
            "busy" => StatusCode::TOO_MANY_REQUESTS,
            "offline" => StatusCode::FORBIDDEN,
            _ => StatusCode::UNAUTHORIZED,
        })?;
    let url = Url::parse(&url).map_err(|_| StatusCode::BAD_REQUEST)?;
    if !allowed(&url) {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut request = app.pack_http.get(url);
    for (key, value) in headers(&player.name, player.uuid) {
        request = request.header(key, value);
    }
    let failed = StatusCode::BAD_GATEWAY;
    let upstream = tokio::select! {
        biased;
        _ = download.0.changed() => return Err(StatusCode::UNAUTHORIZED),
        response = request.send() => response.map_err(|_| failed)?,
    };
    if upstream.status() != StatusCode::OK {
        return Err(failed);
    }
    zip_response(upstream, download, MAX_SIZE).await
}

async fn zip_response(
    upstream: reqwest::Response,
    download: Download,
    limit: u64,
) -> Result<Response, StatusCode> {
    let size = upstream.content_length();
    if size.is_some_and(|n| n > limit) {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }

    // Carry the reservation until EOF or cancellation. Chunked bodies obey
    // the same size limit even when the server omits Content-Length.
    let state = (upstream, limit, download);
    let mut rest = Box::pin(stream::try_unfold(
        state,
        |(mut upstream, left, mut download)| async move {
            let chunk = tokio::select! {
                biased;
                _ = download.0.changed() => return Err(io::Error::other("signed out")),
                chunk = upstream.chunk() => chunk.map_err(io::Error::other)?,
            };
            let Some(chunk) = chunk else { return Ok(None) };
            let left = left
                .checked_sub(chunk.len() as u64)
                .ok_or_else(|| io::Error::other("pack exceeds size limit"))?;
            Ok(Some((chunk, (upstream, left, download))))
        },
    ));
    // Require a ZIP local file header even when it straddles HTTP chunks.
    // The game's queue still verifies the SHA-1 and validates the pack.
    let failed = StatusCode::BAD_GATEWAY;
    let mut prefix = Vec::new();
    while prefix.len() < 4 {
        let chunk = rest.try_next().await.map_err(|_| failed)?.ok_or(failed)?;
        prefix.extend_from_slice(&chunk);
    }
    if !prefix.starts_with(b"PK\x03\x04") {
        return Err(failed);
    }
    let body = Body::from_stream(stream::iter([Ok(Bytes::from(prefix))]).chain(rest));
    let mut reply = ([(header::CONTENT_TYPE, "application/zip")], body).into_response();
    if let Some(size) = size {
        reply
            .headers_mut()
            .insert(header::CONTENT_LENGTH, size.into());
    }
    Ok(reply)
}

#[tokio::test]
async fn unknown_length_cannot_bypass_the_download_limit() {
    use axum::{Router, routing::get};
    use tokio::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let files = Router::new().route(
        "/",
        get(async || Body::from_stream(stream::iter([Ok::<_, io::Error>("PK\x03\x04contents")]))),
    );
    tokio::spawn(async move { axum::serve(listener, files).await.unwrap() });
    let upstream = reqwest::get(url).await.unwrap();
    assert_eq!(upstream.content_length(), None);
    let (_sender, logout) = watch::channel(Mutex::default());
    assert_eq!(
        zip_response(upstream, Download(logout), 8)
            .await
            .unwrap_err(),
        StatusCode::BAD_GATEWAY
    );
}
