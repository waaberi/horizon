//! Real loopback HTTP, WebSocket and TCP sockets, with short-lived substitute
//! identity services. No personal accounts or Internet requests in tests.
use super::*;
use axum::http::HeaderValue;
use futures_util::{SinkExt, StreamExt};
use horizon_protocol::minecraft_auth::game::AuthSession;
use horizon_protocol::{
    crypto::{self, Cfb8},
    frame,
    packets::{handshake, login, status},
    rsa::RsaPrivateKey,
};
use reqwest::Client;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

const UUID: u128 = 0x3fea8888b5654387a1e8810f0f646467;
const ID: &str = "3fea8888b5654387a1e8810f0f646467";
const SECOND_ID: &str = "2728ac40fe334ac59706d784340e1628";

async fn listen() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").await.unwrap()
}

struct Site {
    origin: String,
    port: u16,
    client: Client,
    fixture: String,
    state: tempfile::TempDir,
    task: tokio::task::JoinHandle<()>,
}

impl Site {
    async fn start(provider: Provider, fixture: Router, port: u16) -> Self {
        Self::serve(provider, fixture, port, None).await
    }

    async fn serve(
        provider: Provider,
        fixture: Router,
        port: u16,
        public_origin: Option<String>,
    ) -> Self {
        Self::serve_at(
            provider,
            fixture,
            port,
            public_origin,
            listen().await,
            tempfile::tempdir().unwrap(),
        )
        .await
    }

    async fn restart(self, provider: Provider) -> Self {
        let address = self.origin.strip_prefix("http://").unwrap();
        drop(self.client);
        self.task.abort();
        let _ = self.task.await;
        let listener = TcpListener::bind(address).await.unwrap();
        let (fixture, _) = mock_identity_services(true);
        Self::serve_at(provider, fixture, self.port, None, listener, self.state).await
    }

    async fn serve_at(
        provider: Provider,
        fixture: Router,
        port: u16,
        public_origin: Option<String>,
        listener: TcpListener,
        state: tempfile::TempDir,
    ) -> Self {
        let services = listen().await;
        let mut http = auth::Services::new().unwrap();
        let pack_http = pack::client()
            .resolve("packs.test", services.local_addr().unwrap())
            .build()
            .unwrap();
        http.fixture = format!("http://{}", services.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(services, fixture).await.unwrap() });
        let service_url = http.fixture.clone();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let external = public_origin.unwrap_or_else(|| origin.clone());
        let store = matches!(provider, Provider::Device(_) | Provider::Microsoft { .. })
            .then(|| Store::open(&state.path().join("sessions"), &external).unwrap());
        let app = Arc::new(App {
            store,
            origin: external,
            servers: relay::Servers::new([format!("127.0.0.1:{port}")]).unwrap(),
            provider,
            http,
            pack_http,
            sessions: Mutex::default(),
            capacity: 8,
            extra_sockets: relay::extra_sockets(8),
            sign_ins: Semaphore::new(8),
        });
        let task = tokio::spawn(async move { axum::serve(listener, router(app)).await.unwrap() });
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        Self {
            origin,
            port,
            client,
            fixture: service_url,
            state,
            task,
        }
    }

    async fn start_login(&self) -> (String, reqwest::Url) {
        let response = self
            .client
            .post(format!("{}/login", self.origin))
            .header("origin", &self.origin)
            .form(&[("name", "Alex")])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 303);
        let redirect =
            reqwest::Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
        (cookie(&response), redirect)
    }

    async fn invited(port: u16) -> Self {
        let provider = Provider::invites(&format!("Alex {INVITE}")).unwrap();
        Self::start(provider, Router::new(), port).await
    }

    async fn enter(&self, invite: &str) -> reqwest::Response {
        self.client
            .post(format!("{}/login", self.origin))
            .header("origin", &self.origin)
            .form(&[("invite", invite), ("name", "Other")])
            .send()
            .await
            .unwrap()
    }

    async fn sign_in(&self) -> String {
        let response = self.enter(INVITE).await;
        assert_eq!(response.headers()["location"], "/");
        cookie(&response)
    }

    async fn profile(&self, cookie: &str) -> Value {
        self.client
            .get(format!("{}/session", self.origin))
            .header("cookie", cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn microsoft_sign_in(&self) -> reqwest::Response {
        let (flow, url) = self.start_login().await;
        let redirect = self.client.get(url).send().await.unwrap();
        let callback = redirect.headers()["location"].to_str().unwrap();
        assert!(callback.starts_with(&format!("{}/callback?", self.origin)));
        self.client
            .get(callback)
            .header("cookie", flow)
            .send()
            .await
            .unwrap()
    }

    async fn sign_out(&self, session: &str) {
        let response = self
            .client
            .post(format!("{}/logout", self.origin))
            .header("origin", &self.origin)
            .header("cookie", session)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 303);
    }

    fn list_request(&self, cookie: &str) -> axum::http::Request<()> {
        let mut request = self.request(cookie, self.port);
        *request.uri_mut() = format!("{}&list=true", request.uri()).parse().unwrap();
        request
    }

    fn request(&self, cookie: &str, port: u16) -> axum::http::Request<()> {
        let mut request = format!(
            "{}/socket?host=127.0.0.1&port={port}",
            self.origin.replace("http:", "ws:")
        )
        .into_client_request()
        .unwrap();
        request
            .headers_mut()
            .insert("origin", self.origin.parse().unwrap());
        request
            .headers_mut()
            .insert("cookie", cookie.parse().unwrap());
        request
    }
}

fn cookie(response: &reqwest::Response) -> String {
    let raw = response.headers()["set-cookie"].to_str().unwrap();
    assert!(raw.contains("HttpOnly") && raw.contains("SameSite=Lax"));
    raw.split(';').next().unwrap().to_owned()
}

async fn assert_refusal(response: reqwest::Response, location: &str) {
    assert_eq!(response.headers()["location"], location);
    // A failed callback can clear a flow cookie, never issue a credential.
    for value in response.headers().get_all(header::SET_COOKIE) {
        let pair = value.to_str().unwrap().split(';').next().unwrap();
        assert_eq!(pair.split_once('=').unwrap().1, "");
    }
    assert!(response.bytes().await.unwrap().is_empty());
}

const INVITE: &str = "test-only-code-for-player-alex-0001";

#[tokio::test]
async fn bridge_serves_accounts_without_serving_any_browser_files() {
    let site = Site::invited(25565).await;
    for path in [
        "/",
        "/launcher.html",
        "/launcher.js",
        "/mark.svg",
        "/index.html",
        "/main.js",
        "/horizon.wasm",
        "/resources.bin",
        "/media/sound.ogg",
    ] {
        let response = site
            .client
            .get(format!("{}{path}", site.origin))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 404, "{path}");
    }
    let status = site
        .client
        .get(format!("{}/session", site.origin))
        .send()
        .await
        .unwrap();
    assert_eq!(status.status(), 200);
    assert_eq!(status.headers()["cache-control"], "private, no-store");
    assert_eq!(
        status.json::<Value>().await.unwrap(),
        json!({"mode":"invite","name":null})
    );
}

#[test]
fn frontend_requires_a_canonical_https_or_local_http_origin() {
    assert_eq!(local_origin("http://localhost:43865"), Ok(true));
    assert_eq!(local_origin("http://127.0.0.1:3000"), Ok(true));
    assert_eq!(local_origin("https://play.example.org"), Ok(false));
    for origin in [
        "http://localhost.example.org",
        "http://localhost:3000/",
        "https://play.example.org/login",
        "https://a@localhost",
        "http://0.0.0.0:3000",
        "file:///tmp",
    ] {
        assert!(local_origin(origin).is_err(), "{origin}");
    }
}

#[tokio::test]
async fn private_codes_bind_a_name_and_require_the_right_origin() {
    let site = Site::invited(25565).await;
    assert_eq!(
        site.enter("wrong").await.headers()["location"],
        "/?error=invite"
    );
    let denied = site
        .client
        .post(format!("{}/login", site.origin))
        .header("origin", "https://other.example")
        .form(&[("invite", INVITE)])
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    let session = site.sign_in().await;
    let data = site.profile(&session).await;
    assert_eq!(data, json!({"name":"Alex","mode":"invite"}));
}

#[tokio::test]
async fn at_capacity_signing_out_releases_a_slot() {
    let site = Site::invited(25565).await;
    let first = site.sign_in().await;
    for _ in 1..8 {
        site.sign_in().await;
    }
    let denied = site.enter(INVITE).await;
    assert_eq!(denied.headers()["location"], "/?error=busy");
    assert!(!denied.headers().contains_key("set-cookie"));
    site.sign_out(&first).await;
    site.sign_in().await;
}

#[tokio::test]
async fn saved_accounts_share_a_bounded_cache_without_disconnecting_active_games() {
    let server = listen().await;
    let (fixture, _) = mock_identity_services(true);
    let site = Site::start(
        test_application(),
        fixture,
        server.local_addr().unwrap().port(),
    )
    .await;
    let active = cookie(&site.microsoft_sign_in().await);
    let (mut ws, _) = connect_async(site.request(&active, site.port))
        .await
        .unwrap();
    let (mut tcp, _) = server.accept().await.unwrap();
    let mut idle = Vec::new();
    // Eight in-memory slots, with the oldest player still connected.
    for _ in 0..9 {
        let response = site.microsoft_sign_in().await;
        assert_eq!(response.headers()["location"], "/");
        idle.push(cookie(&response));
    }
    for account in &idle {
        assert_eq!(site.profile(account).await["name"], "Alex");
    }
    for packet in opening(site.port, "Alex", 777) {
        ws.send(packet).await.unwrap();
    }
    frame_from(&mut tcp).await;
    let login = frame_from(&mut tcp).await;
    assert!(login.ends_with(&UUID.to_be_bytes()));
}

#[tokio::test]
async fn web_sign_in_requires_state_for_the_same_browser() {
    let (fixture, _) = mock_identity_services(true);
    let site = Site::start(test_application(), fixture, 25565).await;
    let (flow, _) = site.start_login().await;
    let (_, url) = site.start_login().await;
    let redirect = site.client.get(url).send().await.unwrap();
    let callback = redirect.headers()["location"].to_str().unwrap();
    let denied = site
        .client
        .get(callback)
        .header("cookie", flow)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.headers()["location"], "/?error=expired");
    assert!(!denied.headers().contains_key("set-cookie"));
}

#[tokio::test]
async fn socket_requires_same_origin_session_and_explicit_destination() {
    let server = listen().await;
    let site = Site::invited(server.local_addr().unwrap().port()).await;
    let session = site.sign_in().await;
    let mut wrong_origin = site.request(&session, site.port);
    wrong_origin
        .headers_mut()
        .insert("origin", HeaderValue::from_static("https://other.example"));
    for (request, status) in [
        (wrong_origin, 403),
        (site.request("", site.port), 401),
        (site.request(&session, 1), 403),
    ] {
        let Err(tokio_tungstenite::tungstenite::Error::Http(response)) =
            connect_async(request).await
        else {
            panic!("accepted invalid session")
        };
        assert_eq!(response.status(), status);
    }
    let (mut ws, _) = connect_async(site.request(&session, site.port))
        .await
        .unwrap();
    let (mut socket, _) = server.accept().await.unwrap();
    site.sign_out(&session).await;
    assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
    assert_eq!(socket.read(&mut [0u8; 1]).await.unwrap(), 0);
    assert!(
        connect_async(site.request(&session, site.port))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn busy_server_lists_leave_room_for_each_players_login_and_version_probe() {
    let server = listen().await;
    let site = Site::invited(server.local_addr().unwrap().port()).await;
    let first = site.sign_in().await;
    let other = site.sign_in().await;
    let mut sockets = Vec::new();
    // Fill the shared pool before either player joins.
    for (player, count) in [(&first, 6), (&other, 2)] {
        for _ in 0..count {
            sockets.push(connect_async(site.list_request(player)).await.unwrap().0);
        }
    }
    for player in [&other, &first] {
        for _ in 0..2 {
            let request = site.request(player, site.port);
            sockets.push(connect_async(request).await.unwrap().0);
        }
        // One player would need to borrow, the other is at the per-player limit.
        let denied = connect_async(site.request(player, site.port))
            .await
            .unwrap_err();
        assert!(
            matches!(denied, tokio_tungstenite::tungstenite::Error::Http(r) if r.status() == 503)
        );
    }
    site.sign_out(&first).await;
    connect_async(site.request(&other, site.port))
        .await
        .unwrap();
}

fn opening(port: u16, name: &str, protocol: i32) -> [Message; 2] {
    let intent = handshake::Serverbound::Intention(handshake::Intention {
        protocol,
        host: "127.0.0.1".to_owned(),
        port,
        intent: handshake::LOGIN,
    });
    let login = login::Serverbound::Hello(login::ServerHello {
        name: name.into(),
        uuid: 0,
    });
    [intent.encode(), login.encode()].map(|p| Message::Binary(frame::prefixed(&p).into()))
}

#[tokio::test]
async fn a_legacy_ping_is_one_request_for_the_selected_destination() {
    let server = listen().await;
    let site = Site::invited(server.local_addr().unwrap().port()).await;
    let session = site.sign_in().await;
    let request = status::legacy_ping_request("127.0.0.1", site.port);
    let (mut ws, _) = connect_async(site.list_request(&session)).await.unwrap();
    let (mut tcp, _) = server.accept().await.unwrap();
    ws.send(Message::Binary(request.clone().into()))
        .await
        .unwrap();
    let mut received = vec![0; request.len()];
    tcp.read_exact(&mut received).await.unwrap();
    assert_eq!(received, request);
    let reply = b"\xff\x00\x01\x00A";
    tcp.write_all(reply).await.unwrap();
    received.clear();
    while received.len() < reply.len() {
        let Message::Binary(bytes) = ws.next().await.unwrap().unwrap() else {
            panic!("missing legacy reply");
        };
        received.extend_from_slice(&bytes);
    }
    assert_eq!(received, reply);
    ws.send(Message::Binary(request.into())).await.unwrap();
    assert_eq!(tcp.read(&mut [0; 1]).await.unwrap(), 0);

    let (mut ws, _) = connect_async(site.list_request(&session)).await.unwrap();
    let (mut tcp, _) = server.accept().await.unwrap();
    let other = status::legacy_ping_request("other.example", site.port);
    ws.send(Message::Binary(other.into())).await.unwrap();
    assert_eq!(tcp.read(&mut [0; 1]).await.unwrap(), 0);
}

#[tokio::test]
async fn login_requires_a_foreground_socket_and_the_signed_in_name() {
    let server = listen().await;
    let site = Site::invited(server.local_addr().unwrap().port()).await;
    let session = site.sign_in().await;
    for (request, name) in [
        (site.request(&session, site.port), "Other"),
        (site.list_request(&session), "Alex"),
    ] {
        let (mut ws, _) = connect_async(request).await.unwrap();
        let (mut tcp, _) = server.accept().await.unwrap();
        for packet in opening(site.port, name, 777) {
            ws.send(packet).await.unwrap();
        }
        assert_eq!(tcp.read(&mut [0; 1]).await.unwrap(), 0);
        assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
    }
}

async fn frame_from(tcp: &mut tokio::net::TcpStream) -> Vec<u8> {
    let mut size = 0;
    for shift in [0, 7, 14] {
        let b = tcp.read_u8().await.unwrap();
        size |= ((b & 0x7f) as usize) << shift;
        if b < 128 {
            break;
        }
    }
    let mut body = vec![0; size];
    tcp.read_exact(&mut body).await.unwrap();
    body
}

#[tokio::test]
async fn private_identity_cannot_authorize_an_online_server() {
    let server = listen().await;
    let site = Site::invited(server.local_addr().unwrap().port()).await;
    let session = site.sign_in().await;
    let (mut ws, _) = connect_async(site.request(&session, site.port))
        .await
        .unwrap();
    let (mut tcp, _) = server.accept().await.unwrap();
    for packet in opening(site.port, "Alex", 777) {
        ws.send(packet).await.unwrap()
    }
    frame_from(&mut tcp).await;
    frame_from(&mut tcp).await;
    let challenge = login::Clientbound::Hello(login::Hello {
        server_id: String::new(),
        public_key: RsaPrivateKey::generate(1024).unwrap().public_der(),
        challenge: vec![3, 4, 5, 6],
        should_authenticate: true,
    });
    tcp.write_all(&frame::prefixed(&challenge.encode()))
        .await
        .unwrap();
    let reply = ws.next().await.unwrap().unwrap().into_data();
    let (offset, _) = frame::header(&reply).unwrap().unwrap();
    let login::Clientbound::Disconnect(message) =
        login::Clientbound::decode(reply[offset].into(), &reply[offset + 1..]).unwrap()
    else {
        panic!()
    };
    assert!(message.reason_json.contains("invalidSession"));
    assert_eq!(
        tcp.read(&mut [0; 1]).await.unwrap(),
        0,
        "sent a key without a Minecraft session"
    );
}

fn mock_identity_services(allowed: bool) -> (Router, tokio::sync::mpsc::Receiver<Value>) {
    accounts(allowed, false)
}

fn accounts(allowed: bool, pair: bool) -> (Router, tokio::sync::mpsc::Receiver<Value>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (fixture, events) = identity_services(allowed);
    let issued = Arc::new(AtomicBool::new(false));
    let fixture = fixture.route(
        "/launcher/login",
        post(move |Json(body): Json<Value>| async move {
            assert_eq!(body["platform"], "PC_LAUNCHER");
            assert_eq!(body["xtoken"], "XBL3.0 x=123;fixture-c");
            let token = if pair && issued.swap(true, Ordering::Relaxed) {
                "fixture-second"
            } else {
                "fixture-d"
            };
            Json(json!({"access_token":token,"expires_in":3600}))
        }),
    );
    (fixture, events)
}

fn identity_services(allowed: bool) -> (Router, tokio::sync::mpsc::Receiver<Value>) {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicBool, Ordering};
    let (joined, events) = tokio::sync::mpsc::channel::<Value>(1);
    let pending = Arc::new(AtomicBool::new(true));
    let fixture = Router::new()
        .route(
            "/consumers/oauth2/v2.0/devicecode",
            post(async |Form(params): Form<HashMap<String, String>>| {
                assert_eq!(params["client_id"], "test");
                assert_eq!(params["scope"], "XboxLive.signin offline_access");
                Json(json!({"user_code":"TEST-CODE","device_code":"fixture-device-private",
                    "interval":1,"expires_in":30,"verification_uri":"https://www.microsoft.com/link"}))
            }),
        )
        .route(
            "/consumers/oauth2/v2.0/authorize",
            get(async |Query(params): Query<HashMap<String, String>>| {
                assert_eq!(params["client_id"], "test");
                assert_eq!(params["code_challenge_method"], "S256");
                let callback = reqwest::Url::parse_with_params(
                    &params["redirect_uri"],
                    [
                        ("state", &params["state"]),
                        ("code", &params["code_challenge"]),
                    ],
                )
                .unwrap();
                assert!(matches!(callback.host_str(), Some("127.0.0.1" | "localhost")));
                Redirect::to(callback.as_str())
            }),
        )
        .route(
            "/consumers/oauth2/v2.0/token",
            post(move |Form(params): Form<HashMap<String, String>>| {
                let pending = pending.clone();
                async move {
                    if params["grant_type"] == "urn:ietf:params:oauth:grant-type:device_code" {
                        assert_eq!(params["client_id"], "test");
                        assert_eq!(params["device_code"], "fixture-device-private");
                        assert!(!params.contains_key("client_secret"));
                        if pending.swap(false, Ordering::AcqRel) {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(json!({"error":"authorization_pending"})),
                            ).into_response();
                        }
                    } else if params["grant_type"] == "refresh_token" {
                        assert_eq!(params["client_id"], "test");
                        assert_eq!(params["client_secret"], "test");
                        assert!(params["refresh_token"].starts_with("fixture-renewal-"));
                        let next = format!("{}x", params["refresh_token"]);
                        return Json(json!({"access_token":"fixture-a","refresh_token":next})).into_response();
                    } else {
                        assert_eq!(params["grant_type"], "authorization_code");
                        assert_eq!(
                            params["code"],
                            URL_SAFE_NO_PAD.encode(Sha256::digest(&params["code_verifier"]))
                        );
                    }
                    Json(json!({"access_token":"fixture-a","refresh_token":"fixture-renewal-1"})).into_response()
                }
            }),
        )
        .route(
            "/user/authenticate",
            post(async |Json(body): Json<Value>| {
                assert_eq!(body["Properties"]["RpsTicket"], "d=fixture-a");
                Json(json!({"Token":"fixture-b"}))
            }),
        )
        .route(
            "/xsts/authorize",
            post(async |Json(body): Json<Value>| {
                assert_eq!(body["Properties"]["UserTokens"][0], "fixture-b");
                Json(json!({"Token":"fixture-c","DisplayClaims":{"xui":[{"uhs":"123"}]}}))
            }),
        )
        .route(
            "/minecraft/profile",
            get(async |headers: HeaderMap| {
                if headers["authorization"] == "Bearer fixture-second" {
                    return Json(json!({"id":SECOND_ID,"name":"SecondTest"}));
                }
                assert_eq!(headers["authorization"], "Bearer fixture-d");
                Json(json!({"id":ID,"name":"Alex"}))
            }),
        )
        .route(
            "/player/attributes",
            get(async move || {
                Json(json!({"privileges":{"multiplayerServer":{"enabled":allowed}}}))
            }),
        )
        .route(
            "/session/minecraft/join",
            post(move |Json(body): Json<Value>| async move {
                joined.send(body).await.unwrap();
                StatusCode::NO_CONTENT
            }),
        );
    (fixture, events)
}

fn test_application() -> Provider {
    Provider::Microsoft {
        client: "test".into(),
        secret: "test".into(),
    }
}

#[tokio::test]
async fn device_sign_in_is_private_to_the_initiator_and_cancellable() {
    let (fixture, _) = mock_identity_services(true);
    let site = Site::start(
        Provider::Device(auth::device::SignIn::new("test".into())),
        fixture,
        25565,
    )
    .await;
    let response = site.enter("").await;
    assert_eq!(response.headers()["location"], "/");
    let flow = cookie(&response);
    let status = site.profile(&flow).await;
    assert_eq!(
        status["device"],
        json!({"link":"https://www.microsoft.com/link","code":"TEST-CODE"})
    );
    assert!(!status.to_string().contains("fixture-device-private"));
    assert!(site.profile("").await.get("device").is_none());
    site.sign_out(&flow).await;
    let after = site
        .client
        .post(format!("{}/device", site.origin))
        .header("origin", &site.origin)
        .header("cookie", flow)
        .send()
        .await
        .unwrap();
    assert_eq!(after.headers()["location"], "/?error=expired");
    // A late poll must not clear a newer sign-in in another tab.
    assert!(!after.headers().contains_key("set-cookie"));
}

#[cfg(target_os = "linux")]
fn personal_game() -> (tempfile::TempDir, Provider) {
    use std::os::unix::fs::PermissionsExt;

    // An independent implementation of the public CLI, with an empty profile
    // and a handoff that exists only after interactive sign-in.
    let folder = tempfile::tempdir().unwrap();
    let launcher = folder.path().join("test-launcher");
    std::fs::write(&launcher, r#"#!/bin/sh
set -eu
umask 077
[ "$HOME" = "$PWD" ]
[ "$(stat -c %a .)" = "700" ]
[ "$HORIZON_LAUNCHER_HOME" = "$PWD/launcher" ]
[ "$HORIZON_HOME" = "$PWD/game" ]
[ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ]
case "$*" in
"account list --json")
  if test -e "$HOME/ready"; then
    printf '%s\n' '{"accounts":[{"uuid":"3fea8888b5654387a1e8810f0f646467","selected":true}],"owner":true,"sign_in_configured":true}'
  else
    printf '%s\n' '{"accounts":[],"owner":false,"sign_in_configured":true}'
  fi ;;
"account sign-in")
  printf '%s\n' 'To sign in, open https://www.microsoft.com/link in a browser and enter the code TEST-CODE' >&2
  touch "$HOME/ready" ;;
"account session 3fea8888b5654387a1e8810f0f646467 --json")
  test -e "$HOME/ready"
  mkdir -p "$HORIZON_HOME/sessions"
  f="$HORIZON_HOME/sessions/launch.json"
  printf '%s\n' '{"name":"Alex","uuid":"3fea8888b5654387a1e8810f0f646467","user_type":"msa","access_token":"fixture-d"}' > "$f"
  printf '{"session_file":"%s"}\n' "$f" ;;
*) exit 1 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700)).unwrap();
    (folder, Input::Launcher(launcher).provider().unwrap())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn personal_browser_renews_after_restart_and_sign_out_forgets_the_account() {
    let (folder, provider) = personal_game();
    let (fixture, _) = mock_identity_services(true);
    let site = Site::start(provider, fixture, 25565).await;
    let flow = cookie(&site.enter("").await);
    assert_eq!(site.profile(&flow).await["device"]["code"], "TEST-CODE");
    assert!(site.profile("").await.get("device").is_none());
    let finish = || {
        site.client
            .post(format!("{}/device", site.origin))
            .header("origin", &site.origin)
            .header("cookie", &flow)
            .send()
    };
    let mut response = finish().await.unwrap();
    if response.status() == StatusCode::OK {
        let wait = response.json::<Value>().await.unwrap()["wait"]
            .as_u64()
            .unwrap();
        tokio::time::sleep(Duration::from_secs(wait)).await;
        response = finish().await.unwrap();
    }
    assert_eq!(response.headers()["location"], "/");
    let session = cookie(&response);
    assert_eq!(site.profile(&session).await["name"], "Alex");
    let restart = || {
        Input::Launcher(folder.path().join("test-launcher"))
            .provider()
            .unwrap()
    };
    let site = site.restart(restart()).await;
    assert!(site.profile("").await["name"].is_null());
    let (a, b) = tokio::join!(site.profile(&session), site.profile(&session));
    assert_eq!(a["name"], "Alex");
    assert_eq!(b["name"], "Alex");
    site.sign_out(&session).await;
    assert!(
        site.state
            .path()
            .join("sessions")
            .read_dir()
            .unwrap()
            .next()
            .is_none()
    );
    let site = site.restart(restart()).await;
    assert!(site.profile(&session).await["name"].is_null());
}

#[tokio::test]
async fn microsoft_grant_survives_restart_rotates_and_is_never_sent_to_the_browser() {
    let (fixture, _) = mock_identity_services(true);
    let site = Site::start(test_application(), fixture, 25565).await;
    let response = site.microsoft_sign_in().await;
    let session = cookie(&response);
    let record = |site: &Site| {
        let entry = site
            .state
            .path()
            .join("sessions")
            .read_dir()
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        std::fs::read(entry.path()).unwrap()
    };
    let first = record(&site);
    assert!(!String::from_utf8_lossy(&first).contains("fixture-renewal"));
    assert!(!session.contains("fixture-"));
    let site = site.restart(test_application()).await;
    let status = site.profile(&session).await;
    assert_eq!(status, json!({"name":"Alex","mode":"online"}));
    assert_ne!(record(&site), first);
    site.sign_out(&session).await;
    let site = site.restart(test_application()).await;
    assert!(site.profile(&session).await["name"].is_null());
}

#[tokio::test]
async fn public_server_selection_cannot_connect_to_loopback() {
    let server = listen().await;
    let port = server.local_addr().unwrap().port();
    let public = relay::Servers::new([]).unwrap();
    for address in ["127.0.0.1", "localhost", "::ffff:127.0.0.1"] {
        assert!(public.dial(&(address.to_owned(), port)).await.is_err());
    }
    let configured = relay::Servers::new([format!("127.0.0.1:{port}")]).unwrap();
    assert!(
        configured
            .dial(&("127.0.0.1".to_owned(), port))
            .await
            .is_ok()
    );
}

fn launched(name: &str) -> (Provider, String) {
    let session = AuthSession::new(name, UUID, "fixture-d");
    let launch = auth::launch::Launch::new(session);
    let key = launch.url("").strip_prefix("/#launch=").unwrap().to_owned();
    (Provider::Launch(launch), key)
}

#[tokio::test]
async fn a_game_link_opens_one_browser_session_and_cannot_be_replayed() {
    let (provider, key) = launched("Alex");
    let (fixture, _) = mock_identity_services(true);
    let site = Site::start(provider, fixture, 25565).await;
    let enter = |key: &str| {
        site.client
            .post(format!("{}/login", site.origin))
            .header("origin", &site.origin)
            .form(&[("launch", key)])
            .send()
    };
    assert_eq!(
        enter("wrong").await.unwrap().headers()["location"],
        "/?error=expired"
    );
    let (a, b) = tokio::join!(enter(&key), enter(&key));
    let mut redirects: Vec<_> = [a.unwrap(), b.unwrap()]
        .into_iter()
        .map(|r| r.headers()["location"].to_str().unwrap().to_owned())
        .collect();
    redirects.sort();
    assert_eq!(redirects, ["/", "/?error=expired"]);
}

#[tokio::test]
async fn the_launcher_profile_must_match_the_service_profile() {
    let (provider, key) = launched("Other");
    let (fixture, _) = mock_identity_services(true);
    let site = Site::start(provider, fixture, 25565).await;
    let response = site
        .client
        .post(format!("{}/login", site.origin))
        .header("origin", &site.origin)
        .form(&[("launch", key)])
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["location"], "/?error=profile");
    assert!(!response.headers().contains_key("set-cookie"));
}

#[tokio::test]
async fn sign_in_can_fall_back_when_launcher_login_is_unavailable() {
    let (fixture, _) = identity_services(true);
    // No /launcher/login on this service. It also omits the optional lifetime.
    let fixture = fixture.route(
        "/authentication/login_with_xbox",
        post(async |Json(body): Json<Value>| {
            assert_eq!(body["identityToken"], "XBL3.0 x=123;fixture-c");
            Json(json!({"access_token":"fixture-d"}))
        }),
    );
    let site = Site::start(test_application(), fixture, 25565).await;
    let response = site.microsoft_sign_in().await;
    assert_eq!(response.headers()["location"], "/");
    let session = site.profile(&cookie(&response)).await;
    assert_eq!(session["name"], "Alex");
}

#[tokio::test]
async fn service_refusals_never_issue_a_session_or_expose_the_response_body() {
    for (status, expected) in [
        (StatusCode::FORBIDDEN, "/?error=registration"),
        (StatusCode::TOO_MANY_REQUESTS, "/?error=rate"),
    ] {
        let (fixture, _) = identity_services(true);
        let refuse = async move || (status, Json(json!({"access_token":"fixture-d"})));
        let fixture = fixture
            .route("/launcher/login", post(refuse))
            .route("/authentication/login_with_xbox", post(refuse));
        let site = Site::start(test_application(), fixture, 25565).await;
        assert_refusal(site.microsoft_sign_in().await, expected).await;
    }
}

#[tokio::test]
async fn a_disabled_multiplayer_privilege_rejects_the_session() {
    let (fixture, _) = mock_identity_services(false);
    let site = Site::start(test_application(), fixture, 25565).await;
    assert_refusal(site.microsoft_sign_in().await, "/?error=privileges").await;
}

#[tokio::test]
async fn login_binds_session_to_real_challenge_and_encrypts_both_directions() {
    let (fixture, mut events) = mock_identity_services(true);
    let server = listen().await;
    let site = Site::start(
        test_application(),
        fixture,
        server.local_addr().unwrap().port(),
    )
    .await;
    let response = site.microsoft_sign_in().await;
    assert_eq!(response.headers()["location"], "/");
    let session = cookie(&response);
    let key = RsaPrivateKey::generate(1024).unwrap();
    for protocol in [777, 765] {
        let (mut ws, _) = connect_async(site.request(&session, site.port))
            .await
            .unwrap();
        let (mut tcp, _) = server.accept().await.unwrap();
        for packet in opening(site.port, "Alex", protocol) {
            ws.send(packet).await.unwrap()
        }
        frame_from(&mut tcp).await;
        let login = frame_from(&mut tcp).await;
        let login::Serverbound::Hello(hello) = login::Serverbound::decode(0, &login[1..]).unwrap()
        else {
            panic!()
        };
        assert_eq!(hello.uuid, UUID);
        let public = key.public_der();
        let hello = login::Clientbound::Hello(login::Hello {
            server_id: String::new(),
            public_key: public.clone(),
            challenge: vec![3, 4, 5, 6],
            should_authenticate: true,
        });
        let mut challenge = hello.encode();
        if protocol == 765 {
            challenge.pop(); // 1.20.4 omitted the authentication flag
        } else {
            // A plugin can send more data than fits in the WebSocket write
            // buffer before the vanilla server asks for authentication.
            let plugin = login::Clientbound::CustomQuery(login::CustomQuery {
                transaction: 5,
                channel: "test:version".into(),
                data: vec![42; 70000],
            });
            let question = frame::prefixed(&plugin.encode());
            tcp.write_all(&question).await.unwrap();
            let mut received = Vec::new();
            while received.len() < question.len() {
                let Message::Binary(part) = ws.next().await.unwrap().unwrap() else {
                    panic!()
                };
                received.extend_from_slice(&part);
            }
            assert_eq!(received, question);
            let answer = login::Serverbound::CustomQueryAnswer(login::CustomQueryAnswer {
                transaction: 5,
                payload: None,
            })
            .encode();
            ws.send(Message::Binary(frame::prefixed(&answer).into()))
                .await
                .unwrap();
            assert_eq!(frame_from(&mut tcp).await, answer);
        }
        let bytes = frame::prefixed(&challenge);
        tcp.write_all(&bytes[..1]).await.unwrap();
        tcp.write_all(&bytes[1..]).await.unwrap();
        let reply = frame_from(&mut tcp).await;
        let login::Serverbound::Key(response) = login::Serverbound::decode(1, &reply[1..]).unwrap()
        else {
            panic!()
        };
        let secret: [u8; 16] = key.decrypt(&response.key).unwrap().try_into().unwrap();
        assert_eq!(key.decrypt(&response.challenge).unwrap(), [3, 4, 5, 6]);
        let event = events.recv().await.unwrap();
        assert_eq!(event["accessToken"], "fixture-d");
        assert_eq!(event["selectedProfile"], ID);
        assert_eq!(event["serverId"], crypto::server_hash("", &secret, &public));
        let mut outgoing = Cfb8::new(&secret, &secret);
        let mut incoming = outgoing.clone();
        for n in [1, 2, 3] {
            let mut bytes = [n; 6];
            outgoing.encrypt(&mut bytes);
            tcp.write_all(&bytes).await.unwrap();
            let msg = ws.next().await.unwrap().unwrap();
            assert_eq!(msg.into_data().as_ref(), [n; 6]);
            let length = if n == 2 { 50001 } else { 7 };
            ws.send(Message::Binary(vec![n; length].into()))
                .await
                .unwrap();
            let mut bytes = vec![0; length];
            tcp.read_exact(&mut bytes).await.unwrap();
            incoming.decrypt(&mut bytes);
            assert!(bytes.iter().all(|b| *b == n));
        }
    }
}

// The native host checks hasJoined independently. Its RSA challenge, the
// encrypted game connection, the browser and the player controls are real.
// Only the accounts and the remote identity services are test doubles.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the private browser build, native client and WebGPU Chromium"]
async fn browser_online_mode() {
    browser_join(test_application()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the private browser build, native client and WebGPU Chromium"]
async fn browser_device_mode() {
    browser_join(Provider::Device(auth::device::SignIn::new("test".into()))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the private browser build, native client and WebGPU Chromium"]
async fn browser_launch_mode() {
    let (provider, _) = launched("Alex");
    browser_join(provider).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the private browser build, native client and WebGPU Chromium"]
async fn browser_personal_mode() {
    let (_folder, provider) = personal_game();
    browser_join(provider).await;
}

async fn browser_join(provider: Provider) {
    let device = provider.mode() == "device";
    let launch = match &provider {
        Provider::Launch(launch) => launch.url(""),
        _ => String::new(),
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    // The hosted device flow uses two independent browser profiles in one world.
    let (services, joins) = accounts(true, device);
    let joins = Arc::new(Mutex::new(joins));
    let verified = Arc::new(AtomicUsize::new(0));
    let observed = verified.clone();
    let discovery = async |headers: HeaderMap| {
        let base = format!("http://{}", headers["host"].to_str().unwrap());
        Json(json!({"discovery": {
            "session": {"endpoints": {"verify": {"uri": format!("{base}/verify")}}},
            "player": {"endpoints": {"getAttributes": {"uri": format!("{base}/player/attributes")}}}
        }}))
    };
    let verify = move |Query(params): Query<HashMap<String, String>>| async move {
        let Ok(join) = joins.lock().unwrap().try_recv() else {
            return StatusCode::NO_CONTENT.into_response();
        };
        let (name, uuid, token) = match params.get("username").map(String::as_str) {
            Some("Alex") => ("Alex", ID, "fixture-d"),
            Some("SecondTest") if device => ("SecondTest", SECOND_ID, "fixture-second"),
            _ => return StatusCode::NO_CONTENT.into_response(),
        };
        if params
            .get("serverId")
            .is_none_or(|h| h.is_empty() || join["serverId"] != *h)
            || join["accessToken"] != token
            || join["selectedProfile"] != uuid
        {
            return StatusCode::NO_CONTENT.into_response();
        }
        observed.fetch_add(1, Ordering::Release);
        Json(json!({"id":uuid,"name":name,"properties":[]})).into_response()
    };
    let services = services
        .route("/discovery", get(discovery))
        .route("/verify", get(verify));
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let port = listen().await.local_addr().unwrap().port();
    let front = listen().await;
    let scheme = if device { "https" } else { "http" };
    let origin = format!(
        "{scheme}://localhost:{}",
        front.local_addr().unwrap().port()
    );
    let site = Site::serve(provider, services, port, Some(origin.clone())).await;
    drop(front);
    let status = std::process::Command::new("node")
        .current_dir(root)
        .args(["tools/browser-tests/multiplayer.mjs", "--online-fixture"])
        .args(device.then_some("--pair"))
        .env("HORIZON_TEST_ORIGIN", &site.origin)
        .env("HORIZON_TEST_GAME_LINK", launch)
        .env("HORIZON_TEST_FRONT", origin)
        .env("HORIZON_TEST_PORT", port.to_string())
        .env(
            "HORIZON_API_DISCOVERY",
            format!("{}/discovery", site.fixture),
        )
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        verified.load(Ordering::Acquire),
        if device { 2 } else { 1 },
        "each browser's session hash must be verified by the host"
    );
}

#[tokio::test]
async fn server_packs_require_a_connected_player_and_fetch_only_public_zip_files() {
    use futures_util::stream;
    let game = listen().await;
    let files = Router::new()
        .route("/redirect", get(async || Redirect::temporary("/pack.zip")))
        .route("/loop", get(async || Redirect::temporary("/loop")))
        .route(
            "/local",
            get(async || Redirect::temporary("http://127.0.0.1/private")),
        )
        .route("/other", get(async || "not a ZIP"))
        .route(
            "/slow",
            get(async || {
                axum::body::Body::from_stream(
                    stream::iter([Ok::<_, std::io::Error>("PK\x03\x04")]).chain(stream::pending()),
                )
            }),
        )
        .route(
            "/pack.zip",
            get(async |headers: HeaderMap| {
                assert_eq!(headers["x-minecraft-username"], "Alex");
                assert_eq!(
                    headers["x-minecraft-uuid"],
                    format!("{:032x}", crypto::offline_uuid("Alex"))
                );
                assert!(
                    headers["user-agent"]
                        .to_str()
                        .unwrap()
                        .starts_with("Minecraft Java/")
                );
                assert!(!headers.contains_key("cookie") && !headers.contains_key("authorization"));
                ([("set-cookie", "other=untrusted")], b"PK\x03\x04pack")
            }),
        );
    let site = Site::start(
        Provider::invites(&format!("Alex {INVITE}")).unwrap(),
        files,
        game.local_addr().unwrap().port(),
    )
    .await;
    let cookie = site.sign_in().await;
    let request = |url: &str| {
        site.client
            .post(format!("{}/pack", site.origin))
            .header("origin", &site.origin)
            .header("cookie", &cookie)
            .body(url.to_owned())
    };
    let url = "http://packs.test/redirect";
    assert_eq!(request(url).send().await.unwrap().status(), 403);
    let connect = async || {
        let (mut socket, _) = connect_async(site.request(&cookie, site.port))
            .await
            .unwrap();
        let (mut server, _) = game.accept().await.unwrap();
        assert_eq!(request(url).send().await.unwrap().status(), 403);
        for packet in opening(site.port, "Alex", horizon_protocol::PROTOCOL_VERSION) {
            socket.send(packet).await.unwrap();
        }
        frame_from(&mut server).await;
        frame_from(&mut server).await;
        (socket, server)
    };
    let (mut rejected, mut server) = connect().await;
    let disconnect = login::Clientbound::Disconnect(login::Disconnect {
        reason_json: r#"{"text":"Game full"}"#.into(),
    });
    let reason = frame::prefixed(&disconnect.encode());
    server.write_all(&reason).await.unwrap();
    assert_eq!(rejected.next().await.unwrap().unwrap().into_data(), reason);
    assert_eq!(request(url).send().await.unwrap().status(), 403);

    let (mut socket, mut server) = connect().await;
    let login = login::Clientbound::LoginFinished(login::LoginFinished {
        profile: login::GameProfile {
            uuid: crypto::offline_uuid("Alex"),
            name: "Alex".into(),
            properties: vec![],
        },
        session: 1,
    });
    server
        .write_all(&frame::prefixed(&login.encode()))
        .await
        .unwrap();
    socket.next().await.unwrap().unwrap();
    let response = request(url).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert!(!response.headers().contains_key("set-cookie"));
    assert_eq!(response.bytes().await.unwrap(), &b"PK\x03\x04pack"[..]);
    for (url, status) in [
        ("file:///tmp/pack.zip", 403),
        ("http://user:pass@packs.test/pack.zip", 403),
        ("http://127.0.0.1/pack.zip", 403),
        ("http://[::ffff:127.0.0.1]/pack.zip", 403),
        ("http://localhost/pack.zip", 502),
        ("http://packs.test/local", 502),
        ("http://packs.test/loop", 502),
        ("http://packs.test/other", 502),
    ] {
        assert_eq!(request(url).send().await.unwrap().status(), status, "{url}");
    }
    let mut slow = request("http://packs.test/slow").send().await.unwrap();
    assert_eq!(slow.chunk().await.unwrap().unwrap(), &b"PK\x03\x04"[..]);
    assert_eq!(request(url).send().await.unwrap().status(), 429);
    site.sign_out(&cookie).await;
    assert!(
        tokio::time::timeout(Duration::from_secs(3), slow.bytes())
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(request(url).send().await.unwrap().status(), 401);
}
