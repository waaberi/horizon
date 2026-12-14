//! Microsoft sign-in and Minecraft Services access for online-mode play.
//! Private-world credentials never authorize an online-mode handshake.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use horizon_protocol::minecraft_auth::{
    self, MICROSOFT as OAUTH, MINECRAFT,
    game::{self, AuthSession},
};
use reqwest::{Client, RequestBuilder, Url};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    env,
    sync::Mutex,
    time::{Duration, Instant},
};

pub mod device;
pub mod launch;
#[cfg(target_os = "linux")]
mod personal;
pub mod remember;

const SCOPES: &str = "XboxLive.signin offline_access";

const JOIN: &str = "https://sessionserver.mojang.com/session/minecraft/join";
type Result<T> = std::result::Result<T, &'static str>;

pub struct Services {
    client: Client,
    #[cfg(test)]
    pub fixture: String,
}

impl Services {
    pub fn new() -> reqwest::Result<Self> {
        Ok(Self {
            #[cfg(test)]
            fixture: String::new(),
            client: Client::builder()
                .timeout(Duration::from_secs(12))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        })
    }

    fn url(&self, endpoint: impl AsRef<str>) -> Url {
        let url = Url::parse(endpoint.as_ref()).expect("fixed service endpoint");
        #[cfg(test)]
        let url = Url::parse(&format!("{}{}", self.fixture, url.path())).unwrap();
        url
    }

    fn post(&self, endpoint: impl AsRef<str>) -> RequestBuilder {
        self.client.post(self.url(endpoint))
    }

    fn get(&self, endpoint: impl AsRef<str>) -> RequestBuilder {
        self.client.get(self.url(endpoint))
    }
}

pub fn random() -> String {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).expect("operating system randomness");
    URL_SAFE_NO_PAD.encode(bytes)
}

pub enum Provider {
    Guest,
    Launch(launch::Launch),
    Invites(HashMap<[u8; 32], String>),
    Device(device::SignIn),
    Microsoft { client: String, secret: String },
}

pub struct Account {
    pub name: String,
    pub uuid: u128,
    pub lifetime: u64,
    session: Option<AuthSession>,
    pub remember: Option<remember::Saved>,
}

fn valid_name(name: &str) -> bool {
    (1..=16).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn profile_id(uuid: &str) -> Result<u128> {
    game::parse_uuid(uuid)
        .filter(|id| *id != 0)
        .ok_or("profile")
}

fn field<'a>(json: &'a Value, key: &str) -> Result<&'a str> {
    json.pointer(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("profile")
}

async fn fetch(request: RequestBuilder, stage: &'static str) -> Result<Value> {
    let response = request.send().await.map_err(|_| "unavailable")?;
    if !response.status().is_success() {
        return Err(stage);
    }
    response.json().await.map_err(|_| stage)
}

impl Account {
    pub fn guest(name: String) -> Option<Self> {
        valid_name(&name).then(|| Self {
            uuid: horizon_protocol::crypto::offline_uuid(&name),
            name,
            lifetime: super::SESSION_SECONDS,
            session: None,
            remember: None,
        })
    }

    pub async fn join(&self, http: &Services, hash: &str) -> Result<()> {
        let session = self
            .session
            .as_ref()
            .filter(|session| !session.expired())
            .ok_or("disconnect.loginFailedInfo.invalidSession")?;
        let response = http
            .post(JOIN)
            .header("content-type", "application/json")
            .body(game::join_request(session, hash))
            .send()
            .await
            .map_err(|_| "disconnect.loginFailedInfo.serversUnavailable")?;
        match response.status().as_u16() {
            204 => Ok(()),
            401 | 403 => Err("disconnect.loginFailedInfo.invalidSession"),
            _ => Err("disconnect.loginFailedInfo.serversUnavailable"),
        }
    }
}

impl Provider {
    pub fn configured(guest: bool) -> Result<Self> {
        if guest {
            return Ok(Self::Guest);
        }
        let value = |name| env::var(name).ok().filter(|v| !v.trim().is_empty());
        match (
            value("HORIZON_BROWSER_INVITES"),
            value("HORIZON_BROWSER_CLIENT_ID"),
            value("HORIZON_BROWSER_CLIENT_SECRET"),
        ) {
            (Some(path), None, None) => {
                let contents =
                    std::fs::read_to_string(path).map_err(|_| "Cannot read invitations.")?;
                Self::invites(&contents)
            }
            (None, Some(client), Some(secret)) => Ok(Self::Microsoft { client, secret }),
            (None, Some(client), None) => Ok(Self::Device(device::SignIn::new(client))),
            _ => Err(
                "Choose one login method. Set HORIZON_BROWSER_INVITES or HORIZON_BROWSER_CLIENT_ID (with a secret for web redirects). Use --guest for local testing.",
            ),
        }
    }

    pub fn invites(contents: &str) -> Result<Self> {
        let mut players = HashMap::new();
        for line in contents.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let (name, code) = line.split_once(' ').ok_or("Expected NAME CODE per line.")?;
            if !valid_name(name)
                || code.len() < 32
                || code.contains(char::is_whitespace)
                || players
                    .insert(Sha256::digest(code).into(), name.to_owned())
                    .is_some()
            {
                return Err("Invalid player name or repeated or short access code.");
            }
        }
        if players.is_empty() {
            return Err("Empty invitation file.");
        }
        Ok(Self::Invites(players))
    }

    pub fn local(&self, name: Option<String>, code: Option<String>) -> Result<Account> {
        match self {
            Self::Guest => Account::guest(name.unwrap_or_default()).ok_or("name"),
            Self::Invites(players) => {
                let digest: [u8; 32] = Sha256::digest(code.unwrap_or_default()).into();
                players
                    .get(&digest)
                    .cloned()
                    .and_then(Account::guest)
                    .ok_or("invite")
            }
            _ => Err("expired"),
        }
    }

    pub fn mode(&self) -> &'static str {
        match self {
            Self::Guest => "guest",
            Self::Launch(_) => "launch",
            Self::Invites(_) => "invite",
            Self::Device(flow) if flow.client().is_none() => "personal",
            Self::Device(_) => "device",
            Self::Microsoft { .. } => "online",
        }
    }

    pub fn authorize(&self, http: &Services, origin: &str, state: &str, verifier: &str) -> Url {
        let redirect = format!("{origin}/callback");
        match self {
            Self::Microsoft { client, .. } => {
                let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier));
                Url::parse_with_params(
                    http.url(format!("{OAUTH}/authorize")).as_str(),
                    [
                        ("client_id", client.as_str()),
                        ("response_type", "code"),
                        ("redirect_uri", &redirect),
                        ("scope", SCOPES),
                        ("prompt", "select_account"),
                        ("state", state),
                        ("code_challenge_method", "S256"),
                        ("code_challenge", &challenge),
                    ],
                )
                .unwrap()
            }
            Self::Guest | Self::Invites(_) | Self::Device(_) | Self::Launch(_) => {
                unreachable!("not a redirect")
            }
        }
    }

    pub async fn exchange(
        &self,
        http: &Services,
        origin: &str,
        code: &str,
        verifier: &str,
    ) -> Result<Account> {
        match self {
            Self::Microsoft { client, secret } => {
                let data = fetch(
                    http.post(format!("{OAUTH}/token")).form(&[
                        ("client_id", client.as_str()),
                        ("client_secret", secret.as_str()),
                        ("grant_type", "authorization_code"),
                        ("redirect_uri", &format!("{origin}/callback")),
                        ("code", code),
                        ("code_verifier", verifier),
                    ]),
                    "microsoft",
                )
                .await?;
                microsoft_login(http, &data).await
            }
            Self::Guest | Self::Invites(_) | Self::Device(_) | Self::Launch(_) => Err("expired"),
        }
    }
}

fn refresh_grant(data: &Value) -> Option<remember::Saved> {
    let token = field(data, "/refresh_token").ok()?;
    Some(remember::Saved::Microsoft(token.to_owned()))
}

async fn microsoft_login(http: &Services, data: &Value) -> Result<Account> {
    let mut player = minecraft(http, data).await?;
    player.remember = refresh_grant(data);
    Ok(player)
}

async fn minecraft(http: &Services, data: &Value) -> Result<Account> {
    let access = field(data, "/access_token")?;
    use minecraft_auth::{Error, XBOX_USER, XSTS};

    let session = minecraft_auth::exchange(access, |endpoint, body| async move {
        let url = endpoint.url(XBOX_USER, XSTS, MINECRAFT);
        let response = http.post(url).json(&body).send().await?;
        let status = response.status().as_u16();
        Ok::<_, reqwest::Error>((status, response.json().await.unwrap_or(Value::Null)))
    })
    .await
    .map_err(|error| match error {
        Error::Transport(_) => "unavailable",
        Error::Xbox | Error::Xsts(_) => "xbox",
        Error::Minecraft(403) => "registration",
        Error::Minecraft(429) => "rate",
        Error::Minecraft(_) => "minecraft",
    })?;
    profile(http, &session.token, session.expires_in).await
}

async fn profile(http: &Services, token: &str, lifetime: u64) -> Result<Account> {
    let lifetime = lifetime
        .checked_sub(60)
        .filter(|t| *t > 0)
        .ok_or("expired")?;
    let user = fetch(
        http.get(format!("{MINECRAFT}/minecraft/profile"))
            .bearer_auth(token),
        "profile",
    )
    .await?;
    let uuid = profile_id(field(&user, "/id")?)?;
    let name = field(&user, "/name")?.to_owned();
    if !valid_name(&name) {
        return Err("profile");
    }
    let attributes = fetch(
        http.get(format!("{MINECRAFT}/player/attributes"))
            .bearer_auth(token),
        "privileges",
    )
    .await?;
    if attributes.pointer("/privileges/multiplayerServer/enabled") != Some(&Value::Bool(true))
        || attributes
            .pointer("/banStatus/bannedScopes/MULTIPLAYER")
            .is_some_and(|v| !v.is_null())
    {
        return Err("privileges");
    }
    Ok(Account {
        session: Some(AuthSession::new(&name, uuid, token)),
        remember: None,
        name,
        uuid,
        lifetime,
    })
}
