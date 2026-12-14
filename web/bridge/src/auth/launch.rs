//! A launcher starts one game and hands it a session through the Horizon Launch API.
//! Only a short-lived pairing key goes to the browser. No HTTP endpoint accepts a
//! session file, path or account token.
use super::{Account, AuthSession, Duration, Instant, Mutex, Result, Services, profile, random};
use std::{io::Read, path::PathBuf, time::SystemTime};

pub enum Input {
    Launcher(PathBuf),
    File(PathBuf),
    Stdin,
}

impl Input {
    pub fn provider(self, local: bool) -> std::result::Result<super::Provider, String> {
        let session = match self {
            Self::Launcher(_) if !local => {
                return Err("Personal sign-in is only available on localhost.".into());
            }
            #[cfg(target_os = "linux")]
            Self::Launcher(path) => {
                let path = path
                    .canonicalize()
                    .map_err(|_| "Cannot locate Horizon Launcher.")?;
                return Ok(super::Provider::Device(super::device::SignIn::personal(
                    path,
                )));
            }
            #[cfg(not(target_os = "linux"))]
            Self::Launcher(_) => return Err("Personal launcher sign-in requires Linux.".into()),
            Self::File(path) => AuthSession::load(&path)?,
            Self::Stdin => {
                let mut text = String::new();
                std::io::stdin()
                    .take(65537)
                    .read_to_string(&mut text)
                    .map_err(|_| "Could not read the game session.")?;
                if text.len() > 65536 {
                    return Err("Oversized launcher session.".into());
                }
                AuthSession::parse(&text)?
            }
        };
        if session.expired() {
            return Err("Launcher session expired.".into());
        }
        Ok(super::Provider::Launch(Launch::new(session)))
    }
}

pub struct Launch {
    key: String,
    expires: Instant,
    session: Mutex<Option<AuthSession>>,
}

impl Launch {
    pub fn new(session: AuthSession) -> Self {
        Self {
            key: random(),
            expires: Instant::now() + Duration::from_secs(120),
            session: Mutex::new(Some(session)),
        }
    }

    /// Delivered by the launcher directly to its browser. A fragment stays out
    /// of HTTP access logs and is removed from history before the first POST.
    pub fn url(&self, origin: &str) -> String {
        format!("{origin}/#launch={}", self.key)
    }

    pub fn expire(&self) {
        if Instant::now() >= self.expires {
            self.session.lock().unwrap().take();
        }
    }

    pub async fn redeem(&self, http: &Services, key: &str) -> Result<Account> {
        self.expire();
        if key != self.key {
            return Err("expired");
        }
        let session = self.session.lock().unwrap().take().ok_or("expired")?;
        verify(http, session).await
    }
}

pub(super) async fn verify(http: &Services, session: AuthSession) -> Result<Account> {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| "expired")?
        .as_secs();
    let lifetime = session
        .expires_at()
        .map_or(crate::SESSION_SECONDS, |exp| exp.saturating_sub(now));
    let account = profile(http, session.access_token(), lifetime).await?;
    if account.uuid != session.uuid || account.name != session.name {
        return Err("profile");
    }
    Ok(account)
}
