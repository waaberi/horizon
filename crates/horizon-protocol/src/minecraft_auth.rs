//! Exchange a Microsoft access token for a Java Edition session. The caller supplies
//! the HTTP transport, so desktop and browser hosts can share the protocol without
//! depending on one another's runtime, UI or token storage.
use serde_json::{Value, json};
use std::future::Future;

pub mod game;

pub const MICROSOFT: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0";
pub const XBOX_USER: &str = "https://user.auth.xboxlive.com/user/authenticate";
pub const XSTS: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
pub const MINECRAFT: &str = "https://api.minecraftservices.com";

/// An HTTP client can map these to its own test service instead.
pub enum Endpoint {
    XboxUser,
    Xsts,
    LauncherLogin,
    LoginWithXbox,
}

impl Endpoint {
    pub fn url(&self, xbox_user: &str, xsts: &str, minecraft: &str) -> String {
        match self {
            Self::XboxUser => xbox_user.to_owned(),
            Self::Xsts => xsts.to_owned(),
            Self::LauncherLogin => format!("{minecraft}/launcher/login"),
            Self::LoginWithXbox => format!("{minecraft}/authentication/login_with_xbox"),
        }
    }
}

/// Keep the bearer token out of Debug output.
pub struct MinecraftToken {
    pub token: String,
    pub expires_in: u64,
    pub xuid: Option<String>,
}

/// Only status and error codes cross the boundary. The caller owns transport errors.
pub enum Error<E> {
    Transport(E),
    Xbox,
    Xsts(u64),
    Minecraft(u16),
}

fn field<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key)?.as_str().filter(|s| !s.is_empty())
}

fn token(status: u16, body: &Value) -> Option<&str> {
    field(body, "Token").filter(|_| status == 200)
}

/// Send JSON by POST. Return the HTTP status even for refusals, and null for a
/// non-JSON body. Only a successful exchange can produce a session.
pub async fn exchange<E, F>(
    access: &str,
    mut post: impl FnMut(Endpoint, Value) -> F,
) -> Result<MinecraftToken, Error<E>>
where
    F: Future<Output = Result<(u16, Value), E>>,
{
    let (status, xbox) = post(
        Endpoint::XboxUser,
        json!({
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": format!("d={access}"),
            },
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
        }),
    )
    .await
    .map_err(Error::Transport)?;
    let xbox = token(status, &xbox).ok_or(Error::Xbox)?;
    let (status, xsts) = post(
        Endpoint::Xsts,
        json!({
            "Properties": { "SandboxId": "RETAIL", "UserTokens": [xbox] },
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT",
        }),
    )
    .await
    .map_err(Error::Transport)?;
    if let Some(code) = xsts.get("XErr").and_then(Value::as_u64) {
        return Err(Error::Xsts(code));
    }
    let ticket = token(status, &xsts).ok_or(Error::Xbox)?;
    let claims = xsts.pointer("/DisplayClaims/xui/0").ok_or(Error::Xbox)?;
    let user = field(claims, "uhs").ok_or(Error::Xbox)?;
    let xtoken = format!("XBL3.0 x={user};{ticket}");
    let session = |body: &Value| {
        Some(MinecraftToken {
            token: field(body, "access_token")?.to_owned(),
            expires_in: body
                .get("expires_in")
                .and_then(Value::as_u64)
                .unwrap_or(86_400)
                .min(7 * 86_400),
            xuid: field(claims, "xid").map(str::to_owned),
        })
    };

    // On newer accounts login_with_xbox can issue a token with no profile, so
    // joining an online-mode server fails (diagnosed by martipops). Prefer
    // launcher/login, keeping the older exchange available if it refuses.
    if let Ok((200, body)) = post(
        Endpoint::LauncherLogin,
        json!({ "xtoken": xtoken, "platform": "PC_LAUNCHER" }),
    )
    .await
        && let Some(session) = session(&body)
    {
        return Ok(session);
    }
    let (status, body) = post(Endpoint::LoginWithXbox, json!({ "identityToken": xtoken }))
        .await
        .map_err(Error::Transport)?;
    session(&body)
        .filter(|_| status == 200)
        .ok_or(Error::Minecraft(status))
}
