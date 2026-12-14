//! Device sign-in through a configured public client or a local launcher.
//! The flow cookie binds the public prompt and the result to one browser.
use super::{
    Account, Duration, HashMap, Instant, Mutex, OAUTH, Result, Services, Url, Value, fetch, field,
    json, minecraft,
};
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;

enum Source {
    Microsoft(String),
    #[cfg(target_os = "linux")]
    Personal(std::path::PathBuf),
}

pub struct SignIn {
    source: Source,
    pending: Mutex<HashMap<String, Arc<Pending>>>,
}

struct Pending {
    user_code: String,
    link: String,
    expires: Instant,
    grant: AsyncMutex<Grant>,
}

enum Grant {
    Microsoft {
        code: String,
        timing: Timing,
    },
    #[cfg(target_os = "linux")]
    Personal(Box<super::personal::SignIn>),
}

struct Timing {
    after: Instant,
    interval: Duration,
}

pub enum Poll {
    Wait(u64),
    Done(Account),
}

impl SignIn {
    pub fn new(client: String) -> Self {
        Self {
            source: Source::Microsoft(client),
            pending: Mutex::default(),
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn personal(path: std::path::PathBuf) -> Self {
        Self {
            source: Source::Personal(path),
            pending: Mutex::default(),
        }
    }

    pub(super) fn client(&self) -> Option<&str> {
        match &self.source {
            Source::Microsoft(client) => Some(client),
            #[cfg(target_os = "linux")]
            Source::Personal(_) => None,
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn launcher(&self) -> Option<&std::path::Path> {
        match &self.source {
            Source::Personal(path) => Some(path),
            _ => None,
        }
    }

    pub fn expire(&self) {
        self.pending
            .lock()
            .unwrap()
            .retain(|_, p| p.expires > Instant::now());
    }

    pub fn cancel(&self, id: &str) {
        self.pending.lock().unwrap().remove(id);
    }

    pub fn display(&self, id: &str) -> Option<Value> {
        let pending = self.pending.lock().unwrap();
        let p = pending.get(id)?;
        (p.expires > Instant::now()).then(|| json!({"link":p.link,"code":p.user_code}))
    }

    pub async fn begin(
        &self,
        http: &Services,
        id: &str,
        capacity: usize,
        _root: &std::path::Path,
    ) -> Result<u64> {
        self.expire();
        if self.pending.lock().unwrap().len() >= capacity {
            return Err("busy");
        }
        let (link, user_code, age, grant) = match &self.source {
            Source::Microsoft(client) => {
                let data = fetch(
                    http.post(format!("{OAUTH}/devicecode"))
                        .form(&[("client_id", client.as_str()), ("scope", super::SCOPES)]),
                    "microsoft",
                )
                .await?;
                let age = data["expires_in"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .ok_or("expired")?
                    .min(900);
                let interval =
                    Duration::from_secs(data["interval"].as_u64().unwrap_or(5).clamp(1, 900));
                let start = Instant::now();

                let grant = Grant::Microsoft {
                    code: field(&data, "/device_code")?.to_owned(),
                    timing: Timing {
                        after: start + interval,
                        interval,
                    },
                };
                (
                    field(&data, "/verification_uri")?.to_owned(),
                    field(&data, "/user_code")?.to_owned(),
                    age,
                    grant,
                )
            }
            #[cfg(target_os = "linux")]
            Source::Personal(path) => {
                let (link, code, child) = tokio::time::timeout(
                    Duration::from_secs(25),
                    super::personal::SignIn::start(path, _root),
                )
                .await
                .map_err(|_| "unavailable")??;
                (link, code, 900, Grant::Personal(Box::new(child)))
            }
        };
        let link = Url::parse(&link).map_err(|_| "microsoft")?;
        if link.scheme() != "https"
            || !matches!(
                link.host_str(),
                Some(
                    "www.microsoft.com"
                        | "microsoft.com"
                        | "login.microsoftonline.com"
                        | "login.live.com"
                )
            )
        {
            return Err("microsoft");
        }

        let flow = Pending {
            user_code,
            link: link.to_string(),
            expires: Instant::now() + Duration::from_secs(age),
            grant: AsyncMutex::new(grant),
        };
        let mut pending = self.pending.lock().unwrap();
        if pending.len() >= capacity {
            return Err("busy");
        }
        pending.insert(id.to_owned(), Arc::new(flow));
        Ok(age)
    }

    pub async fn poll(&self, http: &Services, id: &str) -> Result<Poll> {
        let flow = self
            .pending
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or("expired")?;
        let Ok(mut grant) = flow.grant.try_lock() else {
            return Ok(Poll::Wait(1));
        };
        let now = Instant::now();
        if now >= flow.expires {
            return Err("expired");
        }
        let result = match (&self.source, &mut *grant) {
            (Source::Microsoft(client), Grant::Microsoft { code, timing }) => {
                Self::microsoft(http, client, code, timing).await?
            }
            #[cfg(target_os = "linux")]
            (Source::Personal(_), Grant::Personal(child)) => {
                let Some((session, profile)) =
                    tokio::time::timeout(Duration::from_secs(25), child.poll())
                        .await
                        .map_err(|_| "unavailable")??
                else {
                    return Ok(Poll::Wait(1));
                };
                let mut player = super::launch::verify(http, session).await?;
                player.remember = Some(super::remember::Saved::Launcher(profile));
                Poll::Done(player)
            }
            #[cfg(target_os = "linux")]
            _ => return Err("expired"),
        };
        if matches!(result, Poll::Done(_)) {
            // Cancellation wins even if the login finished while we waited.
            self.pending.lock().unwrap().remove(id).ok_or("expired")?;
        }
        Ok(result)
    }

    async fn microsoft(
        http: &Services,
        client: &str,
        code: &str,
        timing: &mut Timing,
    ) -> Result<Poll> {
        let now = Instant::now();
        if now < timing.after {
            return Ok(Poll::Wait((timing.after - now).as_secs_f64().ceil() as u64));
        }
        let response = http
            .post(format!("{OAUTH}/token"))
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("client_id", client),
                ("device_code", code),
            ])
            .send()
            .await;
        match response {
            Ok(r) if r.status().is_success() => {
                let data: Value = r.json().await.map_err(|_| "microsoft")?;
                let player = minecraft(http, &data).await?;
                return Ok(Poll::Done(player));
            }
            Ok(r) if !r.status().is_server_error() && r.status().as_u16() != 429 => {
                let data: Value = r.json().await.map_err(|_| "microsoft")?;
                match data["error"].as_str() {
                    Some("authorization_pending") => (),
                    Some("slow_down") => timing.interval += Duration::from_secs(5),
                    Some("authorization_declined" | "access_denied") => return Err("cancelled"),
                    Some("expired_token" | "bad_verification_code") => return Err("expired"),
                    _ => return Err("microsoft"),
                }
            }
            _ => timing.interval *= 2,
        }
        timing.interval = timing.interval.min(Duration::from_secs(900));
        timing.after = Instant::now() + timing.interval;
        Ok(Poll::Wait(timing.interval.as_secs()))
    }
}
