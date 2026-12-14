//! Authentication and WebSocket-to-Minecraft relay for the browser client.
//! Only the front end (or its reverse proxy) needs a public-facing URL.
mod auth;
mod pack;
mod relay;
#[cfg(test)]
mod tests;

use auth::launch::Input;
use auth::remember::Store;
use auth::{Account, Provider, random};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Form, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
    serve::ListenerExt,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    env,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, watch},
};

type Shared = Arc<App>;
const SESSION_SECONDS: u64 = 8 * 3600;
const BUSY: &str = "busy";
// Renew the browser cookie on every visit. Minecraft tokens have their own
// much shorter deadlines and are renewed on demand.
const REMEMBER_SECONDS: u64 = 365 * 86400;
const USAGE: &str = "Usage: horizon-browser-bridge [--guest | --launcher PATH | --session-file PATH | --session-stdin] [HOST[:PORT] ...]";

struct App {
    origin: String,
    servers: relay::Servers,
    provider: Provider,
    http: auth::Services,
    pack_http: reqwest::Client,
    store: Option<Store>,
    sessions: Mutex<HashMap<String, Session>>,
    capacity: usize,
    extra_sockets: Arc<Semaphore>,
    sign_ins: Semaphore,
}

struct Session {
    expires: Instant,
    last_used: Instant,
    remembered: bool,
    player: Arc<Account>,
    // Dropping the last sender on logout also closes any active connections.
    sockets: watch::Sender<Mutex<relay::Sockets>>,
}

impl App {
    fn cookie_name(&self, kind: &str) -> String {
        // A browser shares localhost cookies across ports. Do not replace
        // another running bridge's session on sign-in or logout.
        if self.origin.starts_with("https:") {
            format!("__Host-horizon-{kind}")
        } else {
            let port = self
                .origin
                .trim_start_matches("http://")
                .split_once(':')
                .map_or("80", |(_, port)| port);
            format!("horizon-{port}-{kind}")
        }
    }

    fn cookie<'a>(&self, headers: &'a HeaderMap, kind: &str) -> Option<&'a str> {
        let key = self.cookie_name(kind);
        headers
            .get(header::COOKIE)?
            .to_str()
            .ok()?
            .split(';')
            .filter_map(|c| c.trim().split_once('='))
            .find_map(|(k, v)| (k == key).then_some(v))
    }

    fn set_cookie(&self, response: &mut Response, kind: &str, value: &str, age: u64) {
        let secure = if self.origin.starts_with("https:") {
            "; Secure"
        } else {
            ""
        };
        let name = self.cookie_name(kind);
        response.headers_mut().append(
            header::SET_COOKIE,
            format!("{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={age}{secure}")
                .parse()
                .unwrap(),
        );
    }

    // Capacity to resume a login is shared across players. The socket and
    // pack handlers report their own per-session limits separately.
    async fn reserve<T>(
        &self,
        headers: &HeaderMap,
        reserve: impl Fn(&Session) -> Result<T, StatusCode>,
    ) -> Result<T, StatusCode> {
        self.with_session(headers, reserve)
            .await
            .map_err(|reason| match reason {
                BUSY => StatusCode::SERVICE_UNAVAILABLE,
                _ => StatusCode::UNAUTHORIZED,
            })?
    }

    // Use the session under the map lock for a short lookup or reservation.
    // Never hold that lock over storage, OAuth, DNS or a socket operation.
    async fn with_session<T>(
        &self,
        headers: &HeaderMap,
        use_session: impl Fn(&Session) -> T,
    ) -> Result<T, &'static str> {
        let id = self.cookie(headers, "session").ok_or("expired")?;
        let cached = || {
            let mut sessions = self.sessions.lock().unwrap();
            let now = Instant::now();
            let session = sessions.get_mut(id).filter(|s| s.expires > now)?;
            session.last_used = now;
            Some(use_session(session))
        };
        if let Some(result) = cached() {
            return Ok(result);
        }
        let store = self.store.as_ref().ok_or("expired")?;
        let _guard = store.lock(id).await;
        if let Some(result) = cached() {
            return Ok(result);
        }
        let _permit = self.sign_ins.try_acquire().map_err(|_| BUSY)?;
        let account = store.resume(&self.provider, &self.http, id).await?;
        self.cache(id, account, true, use_session)
    }

    fn cache<T>(
        &self,
        id: &str,
        account: Account,
        remembered: bool,
        use_session: impl FnOnce(&Session) -> T,
    ) -> Result<T, &'static str> {
        let mut sessions = self.sessions.lock().unwrap();
        let now = Instant::now();
        if sessions.len() >= self.capacity && !sessions.contains_key(id) {
            // Reclaim expired entries first, then the least recently used
            // saved account. A returning browser can resume from its grant.
            // Never evict an active socket or a valid memory-only session.
            let idle = sessions
                .iter()
                .filter(|(_, s)| {
                    (s.expires <= now || s.remembered) && s.sockets.receiver_count() == 0
                })
                .min_by_key(|(_, s)| (s.expires > now, s.last_used))
                .map(|(id, _)| id.clone())
                .ok_or(BUSY)?;
            sessions.remove(&idle);
        }
        let expires = now + Duration::from_secs(SESSION_SECONDS.min(account.lifetime));
        // An active game no longer needs its login token. Refreshing the
        // launcher in another tab must not tear that connection down.
        let sockets = sessions
            .remove(id)
            .map_or_else(|| watch::channel(Mutex::default()).0, |s| s.sockets);
        let session = Session {
            expires,
            last_used: now,
            remembered,
            player: Arc::new(account),
            sockets,
        };
        let result = use_session(&session);
        sessions.insert(id.to_owned(), session);
        Ok(result)
    }

    async fn forget(&self, headers: &HeaderMap) -> Result<(), &'static str> {
        if let Some(id) = self.cookie(headers, "session") {
            if let Some(store) = &self.store {
                let _guard = store.lock(id).await;
                store.forget(id).await?;
            }
            self.sessions.lock().unwrap().remove(id);
        }
        Ok(())
    }

    async fn signed_in(&self, headers: &HeaderMap, mut account: Account) -> Response {
        if let Err(reason) = self.forget(headers).await {
            return Redirect::to(&format!("/?error={reason}")).into_response();
        }
        let id = random();
        let remembered = account.remember.is_some();
        let seconds = if remembered {
            REMEMBER_SECONDS
        } else {
            SESSION_SECONDS.min(account.lifetime)
        };
        if let Some(grant) = account.remember.take() {
            let Some(store) = &self.store else {
                return Redirect::to("/?error=storage").into_response();
            };
            if let Err(reason) = store.save(&id, grant).await {
                return Redirect::to(&format!("/?error={reason}")).into_response();
            }
        }
        if let Err(reason) = self.cache(&id, account, remembered, |_| ()) {
            if remembered && let Some(store) = &self.store {
                let _ = store.forget(&id).await;
            }
            return Redirect::to(&format!("/?error={reason}")).into_response();
        }
        let mut response = Redirect::to("/").into_response();
        self.set_cookie(&mut response, "session", &id, seconds);
        response
    }
}

async fn session(State(app): State<Shared>, headers: HeaderMap) -> Response {
    let player = app
        .with_session(&headers, |s| (s.player.name.clone(), s.remembered))
        .await;
    let name = player.as_ref().ok().map(|(name, _)| name);
    let mut result = json!({ "name": name, "mode": app.provider.mode() });
    if name.is_none()
        && let Provider::Device(sign_in) = &app.provider
        && let Some(flow) = app
            .cookie(&headers, "flow")
            .and_then(|id| sign_in.display(id))
    {
        result["device"] = flow;
    }
    if let Err(reason) = player
        && reason != "expired"
    {
        result["error"] = json!(reason);
    }
    let mut response = Json(result).into_response();
    if matches!(player, Ok((_, true)))
        && let Some(id) = app.cookie(&headers, "session")
    {
        app.set_cookie(&mut response, "session", id, REMEMBER_SECONDS);
    }
    response
}

async fn logout(State(app): State<Shared>, headers: HeaderMap) -> Response {
    if let Provider::Device(sign_in) = &app.provider
        && let Some(id) = app.cookie(&headers, "flow")
    {
        sign_in.cancel(id);
    }
    if let Err(reason) = app.forget(&headers).await {
        return Redirect::to(&format!("/?error={reason}")).into_response();
    }
    let mut response = Redirect::to("/").into_response();
    app.set_cookie(&mut response, "session", "", 0);
    app.set_cookie(&mut response, "flow", "", 0);
    response
}

#[derive(Deserialize)]
struct Start {
    name: Option<String>,
    invite: Option<String>,
    launch: Option<String>,
}

async fn login(State(app): State<Shared>, headers: HeaderMap, Form(form): Form<Start>) -> Response {
    if let Provider::Launch(launch) = &app.provider {
        return match launch
            .redeem(&app.http, form.launch.as_deref().unwrap_or_default())
            .await
        {
            Ok(player) => app.signed_in(&headers, player).await,
            Err(reason) => Redirect::to(&format!("/?error={reason}")).into_response(),
        };
    }
    if matches!(app.provider, Provider::Guest | Provider::Invites(_)) {
        return match app.provider.local(form.name, form.invite) {
            Ok(player) => app.signed_in(&headers, player).await,
            Err(reason) => Redirect::to(&format!("/?error={reason}")).into_response(),
        };
    }
    let state = random();
    if let Provider::Device(sign_in) = &app.provider {
        if let Some(id) = app.cookie(&headers, "flow") {
            sign_in.cancel(id);
        }
        let Ok(_permit) = app.sign_ins.try_acquire() else {
            return Redirect::to("/?error=busy").into_response();
        };
        let Some(store) = &app.store else {
            return Redirect::to("/?error=storage").into_response();
        };
        return match sign_in
            .begin(&app.http, &state, app.capacity, &store.root)
            .await
        {
            Ok(age) => {
                let mut response = Redirect::to("/").into_response();
                app.set_cookie(&mut response, "flow", &state, age);
                response
            }
            Err(reason) => Redirect::to(&format!("/?error={reason}")).into_response(),
        };
    }
    let verifier = random();
    let url = app
        .provider
        .authorize(&app.http, &app.origin, &state, &verifier);
    let mut response = Redirect::to(url.as_str()).into_response();
    app.set_cookie(&mut response, "flow", &format!("{state}.{verifier}"), 600);
    response
}

async fn device(State(app): State<Shared>, headers: HeaderMap) -> Response {
    let (Provider::Device(sign_in), Some(id)) = (&app.provider, app.cookie(&headers, "flow"))
    else {
        return Redirect::to("/?error=expired").into_response();
    };
    let Ok(_permit) = app.sign_ins.try_acquire() else {
        return Json(json!({"wait": 2})).into_response();
    };
    let mut response = match sign_in.poll(&app.http, id).await {
        Ok(auth::device::Poll::Wait(seconds)) => {
            return Json(json!({"wait": seconds})).into_response();
        }
        Ok(auth::device::Poll::Done(account)) => app.signed_in(&headers, account).await,
        Err(reason) => {
            sign_in.cancel(id);
            return Redirect::to(&format!("/?error={reason}")).into_response();
        }
    };
    app.set_cookie(&mut response, "flow", "", 0);
    response
}

#[derive(Deserialize)]
struct Callback {
    state: Option<String>,
    code: Option<String>,
}

async fn callback(
    State(app): State<Shared>,
    headers: HeaderMap,
    Query(query): Query<Callback>,
) -> Response {
    let Some((state, verifier)) = app.cookie(&headers, "flow").and_then(|s| s.split_once('.'))
    else {
        return Redirect::to("/?error=expired").into_response();
    };
    if query.state.as_deref() != Some(state) || state.is_empty() {
        return Redirect::to("/?error=expired").into_response();
    }
    let Ok(_permit) = app.sign_ins.try_acquire() else {
        return Redirect::to("/?error=busy").into_response();
    };
    let mut response = match query.code {
        Some(code) => match app
            .provider
            .exchange(&app.http, &app.origin, &code, verifier)
            .await
        {
            Ok(player) => app.signed_in(&headers, player).await,
            Err(reason) => Redirect::to(&format!("/?error={reason}")).into_response(),
        },
        None => Redirect::to("/?error=cancelled").into_response(),
    };
    app.set_cookie(&mut response, "flow", "", 0);
    response
}

async fn protect(State(app): State<Shared>, request: Request, next: Next) -> Response {
    let origin = app.origin.as_str();
    let host = origin.split_once("://").unwrap().1;
    let headers = request.headers();
    let mut response = if headers.get(header::HOST).and_then(|h| h.to_str().ok()) != Some(host)
        || ((request.method() == Method::POST || request.uri().path() == "/socket")
            && headers.get(header::ORIGIN).and_then(|h| h.to_str().ok()) != Some(origin))
    {
        StatusCode::FORBIDDEN.into_response()
    } else {
        next.run(request).await
    };
    // No response here can be served from a shared cache. In particular,
    // never forward OAuth callback parameters as a referrer.
    for (name, value) in [
        ("cache-control", "private, no-store"),
        ("referrer-policy", "no-referrer"),
        ("cross-origin-resource-policy", "same-origin"),
        ("x-content-type-options", "nosniff"),
        (
            "content-security-policy",
            "default-src 'none'; frame-ancestors 'none'",
        ),
    ] {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
}

fn router(app: Shared) -> Router {
    Router::new()
        .route("/session", get(session))
        .route("/login", post(login))
        .route("/device", post(device))
        .route("/callback", get(callback))
        .route("/logout", post(logout))
        .route("/socket", get(relay::socket))
        .route("/pack", post(pack::download))
        .layer(DefaultBodyLimit::max(4096))
        .layer(middleware::from_fn_with_state(app.clone(), protect))
        .with_state(app)
}

// The origin identifies the browser-facing site, not this internal listener.
// Guest names are only for local testing.
fn local_origin(origin: &str) -> Result<bool, &'static str> {
    let error = "Set HORIZON_BROWSER_ORIGIN to the exact HTTPS site origin or local HTTP origin.";
    let url = reqwest::Url::parse(origin).map_err(|_| error)?;
    if url.origin().ascii_serialization() != origin {
        return Err(error);
    }
    match (url.scheme(), url.host_str()) {
        ("http", Some("localhost" | "127.0.0.1")) => Ok(true),
        ("https", Some(_)) => Ok(false),
        _ => Err(error),
    }
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut guest = false;
    let mut servers = Vec::new();
    let mut input = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!(
                    "{USAGE}\n\n--guest              Enable guest names on localhost only.\n--launcher PATH      Offer sign-in in the web launcher (Linux). With no hosts, allow public servers.\n--session-file PATH  Start a personal game with a read-once Horizon session.\n--session-stdin      Accept the same session on standard input.\n\nSee docs/browser.md for Microsoft sign-in and private invitations."
                );
                return Ok(());
            }
            "--guest" if input.is_none() => guest = true,
            "--launcher" if !guest && input.is_none() => {
                input = Some(Input::Launcher(PathBuf::from(args.next().ok_or(USAGE)?)))
            }
            "--session-file" if !guest && input.is_none() => {
                input = Some(Input::File(PathBuf::from(args.next().ok_or(USAGE)?)))
            }
            "--session-stdin" if !guest && input.is_none() => input = Some(Input::Stdin),
            "--guest" | "--launcher" | "--session-file" | "--session-stdin" => {
                return Err(USAGE.into());
            }
            _ => servers.push(arg),
        }
    }
    if servers.is_empty() && !matches!(input, Some(Input::Launcher(_))) {
        return Err(USAGE.into());
    }
    let servers = relay::Servers::new(servers).ok_or(USAGE)?;
    let port: u16 = env::var("HORIZON_BROWSER_PORT")
        .unwrap_or_else(|_| "3001".into())
        .parse()?;
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let origin =
        env::var("HORIZON_BROWSER_ORIGIN").unwrap_or_else(|_| "http://localhost:3000".into());
    let local = local_origin(&origin)?;
    if guest && !local {
        return Err("Guests are loopback only.".into());
    }
    let personal = matches!(input, Some(Input::Launcher(_)));
    let capacity = env::var("HORIZON_BROWSER_LIMIT")
        .unwrap_or_else(|_| if personal { "8" } else { "128" }.into())
        .parse::<usize>()?;
    if !(1..=Semaphore::MAX_PERMITS).contains(&capacity) {
        return Err("HORIZON_BROWSER_LIMIT must be a positive session count.".into());
    }
    let http = auth::Services::new()?;
    let provider = match input {
        None => Provider::configured(guest)?,
        Some(input) => input.provider()?,
    };
    let store = if matches!(provider, Provider::Device(_) | Provider::Microsoft { .. }) {
        let path = env::var_os("HORIZON_BROWSER_STATE")
            .map_or_else(|| PathBuf::from(".local/browser-sessions"), PathBuf::from);
        Some(Store::open(&path, &origin)?)
    } else {
        None
    };
    let app = Arc::new(App {
        store,
        origin,
        servers,
        provider,
        http,
        pack_http: pack::client().build()?,
        sessions: Mutex::default(),
        capacity,
        extra_sockets: relay::extra_sockets(capacity),
        sign_ins: Semaphore::new(capacity.min(32)),
    });
    let cleanup = app.clone();
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(Duration::from_secs(30));
        loop {
            timer.tick().await;
            match &cleanup.provider {
                Provider::Device(sign_in) => sign_in.expire(),
                Provider::Launch(launch) => launch.expire(),
                _ => (),
            }
            cleanup
                .sessions
                .lock()
                .unwrap()
                .retain(|_, s| s.expires > Instant::now() || s.sockets.receiver_count() > 0);
        }
    });
    if let Provider::Launch(launch) = &app.provider {
        // This is a private reply to the parent launcher, never a log line.
        println!("{}", launch.url(&app.origin));
    } else {
        println!(
            "Horizon multiplayer on {} for {}/",
            listener.local_addr()?,
            app.origin
        );
    }
    // WebSocket frames can carry a single small game packet.
    let listener = listener.tap_io(|socket| {
        let _ = socket.set_nodelay(true);
    });
    axum::serve(listener, router(app)).await?;
    Ok(())
}
