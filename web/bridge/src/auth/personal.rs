//! Local UI for one personal Horizon Launcher. A user action starts a fresh
//! sign-in, and only its initiating browser gets the launcher's public prompt.
//! Never read the desktop profile or make a session file available over HTTP.
use super::{AuthSession, Result, Value, game};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::{Child, Command},
};

struct Profile {
    executable: PathBuf,
    home: PathBuf,
}

impl Profile {
    fn command(&self) -> Command {
        let dir = &self.home;
        let mut cmd = Command::new(&self.executable);
        cmd.current_dir(dir)
            .env_clear()
            .env("HOME", dir)
            .env("XDG_DATA_HOME", dir.join("data"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("XDG_CACHE_HOME", dir.join("cache"))
            .env("XDG_RUNTIME_DIR", dir)
            .env("HORIZON_HOME", dir.join("game"))
            .env("HORIZON_LAUNCHER_HOME", dir.join("launcher"))
            .env("HORIZON_LAUNCHER_TRASH", dir.join("trash"))
            .env("HORIZON_LAUNCHER_CLIPBOARD", dir.join("clipboard"))
            .env("HORIZON_LAUNCHER_DESKTOP", dir.join("desktop"))
            .env("HORIZON_LAUNCHER_NO_SELF_UPDATE", "1")
            .env("HORIZON_NO_AUDIO", "1")
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .arg("account");
        cmd
    }

    async fn query(&self, args: &[&str]) -> Result<Value> {
        let result = self
            .command()
            .args(args)
            .arg("--json")
            .output()
            .await
            .map_err(|_| "launcher")?;
        if !result.status.success() {
            return Err("launcher");
        }
        serde_json::from_slice(&result.stdout).map_err(|_| "launcher")
    }

    async fn handoff(&self) -> Result<AuthSession> {
        let list = self.query(&["list"]).await?;
        let [account] = list["accounts"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
        else {
            return Err("profile");
        };
        let uuid = account["uuid"]
            .as_str()
            .and_then(game::parse_uuid)
            .ok_or("profile")?;
        let reply = self.query(&["session", &format!("{uuid:032x}")]).await?;
        if reply["authentication"]["state"] == "sign_in_required" {
            return Err("expired");
        }
        let path = Path::new(reply["session_file"].as_str().ok_or("launcher")?);
        if path.parent() != Some(self.home.join("game/sessions").as_path())
            || !path.symlink_metadata().is_ok_and(|m| m.is_file())
        {
            return Err("launcher");
        }
        let session = AuthSession::load(path).map_err(|_| "launcher")?;
        if session.uuid != uuid || session.expired() {
            return Err("profile");
        }
        Ok(session)
    }
}

pub(super) struct SignIn {
    child: Child,
    profile: Profile,
    scratch: Option<tempfile::TempDir>,
}

impl SignIn {
    pub async fn start(executable: &Path, root: &Path) -> Result<(String, String, Self)> {
        let scratch = tempfile::Builder::new()
            .prefix("horizon-play-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(root)
            .map_err(|_| "launcher")?;
        let profile = Profile {
            executable: executable.to_owned(),
            home: scratch.path().to_owned(),
        };
        let initial = profile.query(&["list"]).await?;
        if initial["sign_in_configured"] != true
            || initial["accounts"]
                .as_array()
                .is_none_or(|list| !list.is_empty())
        {
            return Err("launcher");
        }
        let mut child = profile
            .command()
            .arg("sign-in")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| "launcher")?;
        // First sign-in prints a user-facing prompt even in JSON mode. Accept
        // just the known prompt and never forward arbitrary command output.
        let stderr = child.stderr.take().ok_or("launcher")?;
        let mut lines = BufReader::new(stderr.take(8192)).lines();
        while let Some(line) = lines.next_line().await.map_err(|_| "launcher")? {
            if let Some((link, code)) = line
                .strip_prefix("To sign in, open ")
                .and_then(|s| s.split_once(" in a browser and enter the code "))
                && (4..=32).contains(&code.len())
                && code.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            {
                // Keep stderr open until the child exits. It may print status
                // after the user returns from Microsoft.
                child.stderr = Some(lines.into_inner().into_inner().into_inner());
                return Ok((
                    link.to_owned(),
                    code.to_owned(),
                    Self {
                        child,
                        profile,
                        scratch: Some(scratch),
                    },
                ));
            }
        }
        Err("launcher")
    }

    pub async fn poll(&mut self) -> Result<Option<(AuthSession, tempfile::TempDir)>> {
        match self.child.try_wait().map_err(|_| "launcher")? {
            None => Ok(None),
            Some(status) if status.success() => Ok(Some((
                self.profile.handoff().await?,
                self.scratch.take().ok_or("expired")?,
            ))),
            Some(_) => Err("launcher"),
        }
    }
}

/// Ask the launcher to renew the selected account just as it would for Play.
pub(super) async fn resume(executable: &Path, home: PathBuf) -> Result<AuthSession> {
    let profile = Profile {
        executable: executable.to_owned(),
        home,
    };
    tokio::time::timeout(std::time::Duration::from_secs(45), profile.handoff())
        .await
        .map_err(|_| "unavailable")?
}
