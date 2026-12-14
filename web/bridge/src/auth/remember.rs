//! A browser session can outlive a game token. Each browser gets its own
//! private launcher profile, or a rotating OAuth grant encrypted with the
//! random HttpOnly cookie. No browser credential is written to the state dir.
use super::{Account, Digest, OAUTH, Provider, Result, SCOPES, Services, Sha256, Value, minecraft};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};
use tokio::sync::{Mutex, OwnedMutexGuard};

pub enum Saved {
    #[cfg(target_os = "linux")]
    Launcher(tempfile::TempDir),
    Microsoft(String),
}

pub struct Store {
    pub root: PathBuf,
    origin: String,
    // Only cold starts, renewals and sign-outs take a lock. A server list
    // opens several sockets at once, all needing the same renewed session.
    locks: std::sync::Mutex<HashMap<String, Weak<Mutex<()>>>>,
}

impl Store {
    pub fn open(root: &Path, origin: &str) -> Result<Self> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .recursive(true)
            .create(root)
            .map_err(|_| "Could not create browser state directory.")?;
        let root = root
            .canonicalize()
            .map_err(|_| "Invalid browser state directory.")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if root
                .metadata()
                .map_err(|_| "Invalid state directory.")?
                .permissions()
                .mode()
                & 0o077
                != 0
            {
                return Err("Use an owner-only browser state directory.");
            }
        }
        Ok(Self {
            root,
            origin: origin.into(),
            locks: Default::default(),
        })
    }

    pub async fn lock(&self, id: &str) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.locks.lock().unwrap();
            locks.retain(|_, entry| entry.strong_count() > 0);
            if let Some(lock) = locks.get(id).and_then(Weak::upgrade) {
                lock
            } else {
                let lock = Arc::new(Mutex::new(()));
                locks.insert(id.to_owned(), Arc::downgrade(&lock));
                lock
            }
        };
        lock.lock_owned().await
    }

    fn path(&self, id: &str) -> PathBuf {
        let hash = Sha256::new()
            .chain_update(&self.origin)
            .chain_update([0])
            .chain_update(id)
            .finalize();
        self.root.join(URL_SAFE_NO_PAD.encode(hash))
    }

    fn key(id: &str) -> Result<LessSafeKey> {
        let bytes = URL_SAFE_NO_PAD.decode(id).map_err(|_| "expired")?;
        let key = UnboundKey::new(&AES_256_GCM, &bytes).map_err(|_| "expired")?;
        Ok(LessSafeKey::new(key))
    }

    pub async fn save(&self, id: &str, saved: Saved) -> Result<()> {
        let path = self.path(id);
        let token = match saved {
            #[cfg(target_os = "linux")]
            Saved::Launcher(home) => {
                // The launcher already prepared a complete, isolated profile.
                fs::rename(home.path(), path).map_err(|_| "storage")?;
                let _ = home.keep();
                return Ok(());
            }
            Saved::Microsoft(token) => token,
        };
        let key = Self::key(id)?;
        let root = self.root.clone();
        let origin = self.origin.clone();
        // A blocking job outlives a cancelled request. Let it prepare a
        // temporary file, but publish only while we still own the session.
        let file = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut iv = [0; 12];
            getrandom::fill(&mut iv).map_err(|_| "storage")?;
            let mut data = token.into_bytes();
            key.seal_in_place_append_tag(
                Nonce::assume_unique_for_key(iv),
                Aad::from(origin.as_bytes()),
                &mut data,
            )
            .map_err(|_| "storage")?;
            let mut file = tempfile::NamedTempFile::new_in(root).map_err(|_| "storage")?;
            file.write_all(&iv)
                .and_then(|_| file.write_all(&data))
                .and_then(|_| file.as_file().sync_all())
                .map_err(|_| "storage")?;
            Ok(file)
        })
        .await
        .map_err(|_| "storage")??;
        file.persist(path).map_err(|_| "storage")?;
        Ok(())
    }

    pub async fn forget(&self, id: &str) -> Result<()> {
        let path = self.path(id);
        let result = match tokio::fs::symlink_metadata(&path).await {
            Ok(meta) if meta.is_dir() => tokio::fs::remove_dir_all(path).await,
            Ok(_) => tokio::fs::remove_file(path).await,
            Err(err) => Err(err),
        };
        match result {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("storage"),
        }
    }

    pub async fn resume(&self, provider: &Provider, http: &Services, id: &str) -> Result<Account> {
        let path = self.path(id);
        #[cfg(target_os = "linux")]
        if let Provider::Device(flow) = provider
            && let Some(executable) = flow.launcher()
        {
            if !tokio::fs::symlink_metadata(&path)
                .await
                .is_ok_and(|m| m.is_dir())
            {
                return Err("expired");
            }
            let session = super::personal::resume(executable, path).await?;
            return super::launch::verify(http, session).await;
        }
        let (client, secret) = match provider {
            Provider::Device(flow) => (flow.client().ok_or("expired")?, None),
            Provider::Microsoft { client, secret } => (client.as_str(), Some(secret.as_str())),
            _ => return Err("expired"),
        };
        let mut record = tokio::fs::read(path).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "expired"
            } else {
                "storage"
            }
        })?;
        let (iv, data) = record.split_at_mut_checked(12).ok_or("expired")?;
        let token = Self::key(id)?
            .open_in_place(
                Nonce::try_assume_unique_for_key(iv).map_err(|_| "expired")?,
                Aad::from(self.origin.as_bytes()),
                data,
            )
            .map_err(|_| "expired")?;
        let refresh = std::str::from_utf8(token).map_err(|_| "expired")?;
        let mut form = vec![
            ("client_id", client),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh),
            ("scope", SCOPES),
        ];
        if let Some(secret) = secret {
            form.push(("client_secret", secret));
        }
        let response = http
            .post(format!("{OAUTH}/token"))
            .form(&form)
            .send()
            .await
            .map_err(|_| "unavailable")?;
        let status = response.status();
        let data: Value = response.json().await.map_err(|_| "unavailable")?;
        if !status.is_success() {
            return Err(match data["error"].as_str() {
                Some("invalid_grant" | "interaction_required") => "expired",
                _ => "unavailable",
            });
        }
        // Replace a rotating grant before another service can fail.
        if let Some(next) = data["refresh_token"].as_str().filter(|v| !v.is_empty()) {
            self.save(id, Saved::Microsoft(next.to_owned())).await?;
        }
        let mut account = minecraft(http, &data).await?;
        account.remember = None;
        Ok(account)
    }
}

#[test]
fn cancelled_renewal_cannot_restore_a_signed_out_session() {
    use tokio::runtime::Builder;

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("sessions"), "https://play.example").unwrap();
    let id = super::random();
    let other = Builder::new_current_thread().build().unwrap();
    other
        .block_on(store.save(&id, Saved::Microsoft("original".into())))
        .unwrap();

    // Hold the renewal's filesystem worker until another request signs out.
    let slow = Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (release, blocked) = std::sync::mpsc::channel();
    slow.spawn_blocking(move || {
        let _ = blocked.recv();
    });
    slow.block_on(async {
        let _guard = store.lock(&id).await;
        let mut save = Box::pin(store.save(&id, Saved::Microsoft("rotated".into())));
        assert!(futures_util::poll!(save.as_mut()).is_pending());
    });
    other.block_on(async {
        let _guard = store.lock(&id).await;
        store.forget(&id).await.unwrap();
    });
    release.send(()).unwrap();
    drop(slow);
    assert!(store.root.read_dir().unwrap().next().is_none());
}
