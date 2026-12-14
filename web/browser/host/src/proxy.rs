//! Same-origin routing for local play. Only the bridge handles account data
//! and Minecraft frames. The upstream address is fixed at startup.
use axum::{
    body::{Body, to_bytes},
    extract::Request,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::{io::copy_bidirectional_with_sizes, net::TcpStream};

pub async fn forward(request: Request, port: u16) -> Response {
    match send(request, port).await {
        Ok(response) => response,
        Err(status) => (status, [(header::CACHE_CONTROL, "no-store")]).into_response(),
    }
}

async fn send(mut request: Request, port: u16) -> Result<Response, StatusCode> {
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    let mut upstream = Request::builder()
        .method(request.method())
        .uri(request.uri().path_and_query().unwrap().as_str());
    for key in [
        header::HOST,
        header::ORIGIN,
        header::COOKIE,
        header::CONTENT_TYPE,
    ] {
        if let Some(value) = request.headers().get(&key) {
            upstream = upstream.header(key, value);
        }
    }
    let upgrade = if request.uri().path() == "/socket" && request.method() == Method::GET {
        for key in [
            header::UPGRADE,
            header::CONNECTION,
            header::SEC_WEBSOCKET_KEY,
            header::SEC_WEBSOCKET_VERSION,
        ] {
            if let Some(value) = request.headers().get(&key) {
                upstream = upstream.header(key, value);
            }
        }
        Some(hyper::upgrade::on(&mut request))
    } else {
        None
    };
    let body = if request.method() == Method::POST {
        Body::from(
            to_bytes(request.into_body(), 4096)
                .await
                .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?,
        )
    } else {
        Body::empty()
    };
    let upstream = upstream.body(body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let socket = TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|_| unavailable)?;
    let _ = socket.set_nodelay(true);
    let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
        .await
        .map_err(|_| unavailable)?;
    tokio::spawn(async move {
        let _ = connection.with_upgrades().await;
    });
    let mut reply = sender
        .send_request(upstream)
        .await
        .map_err(|_| unavailable)?;
    if reply.status() == StatusCode::SWITCHING_PROTOCOLS
        && let Some(browser) = upgrade
    {
        let bridge = hyper::upgrade::on(&mut reply);
        tokio::spawn(async move {
            if let Ok((a, b)) = tokio::try_join!(browser, bridge) {
                let _ = copy_bidirectional_with_sizes(
                    &mut TokioIo::new(a),
                    &mut TokioIo::new(b),
                    2048,
                    8192,
                )
                .await;
            }
        });
    }
    Ok(reply.map(Body::new))
}
