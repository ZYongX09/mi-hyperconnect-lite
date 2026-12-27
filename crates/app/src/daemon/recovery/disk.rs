//! Account-local boot hints, never a source of live devices or authorization.
use super::{MAX_RECENT, RecentPeers};
use anyhow::{Context, Result, ensure};
use mi_core::{
    Account,
    common::{hmac_sha256_hex, verify_private_dir_if_exists, write_private_file_sync},
    discovery::DeviceEndpoint,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, Metadata, OpenOptions},
    io::{ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    sync::watch,
    task::{JoinHandle, spawn_blocking},
    time::timeout,
};
use uuid::Uuid;

const FILE: &str = "peer-history-v1.json";
const MAX_BYTES: usize = 16 * 1024;
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    scope: String,
    peers: Vec<Peer>, // oldest authentication first
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Peer {
    ep: DeviceEndpoint,
    id: String,
    profile: String,
    seen: SystemTime,
}

impl Peer {
    fn remaining(&self, now: SystemTime) -> Option<Duration> {
        let age = now.duration_since(self.seen).ok()?;
        (age < MAX_AGE).then(|| MAX_AGE - age)
    }
}

// Additional restrictions beyond RecentPeers' normal identity and LAN checks.
fn persistable(ep: &DeviceEndpoint, profile: &str) -> bool {
    let label =
        |s: &str, max| {
            s.len() <= max && !s.trim().is_empty() && !s.chars().any(|c| {
                c.is_control()
                    || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}' | '\u{feff}')
            })
        };
    ep.device_type == 1
        && label(&ep.instance, 255)
        && ep
            .instance
            .strip_suffix("._lyra-mdns._udp.local.")
            .is_some_and(|stem| !stem.is_empty() && !stem.contains('.'))
        && label(&ep.name, 128)
        && profile.len() == 36
        && Uuid::parse_str(profile).is_ok_and(|id| !id.is_nil())
        && ep.port >= 1024
}

fn private_file(meta: &Metadata, uid: u32) -> bool {
    meta.is_file() && meta.uid() == uid && meta.nlink() == 1 && meta.mode() & 0o077 == 0
}

// Validate replacements and deletes too. Reject broad modes before the core
// helper checks the effective owner and ancestors and can tighten permissions.
fn check_path(path: &Path) -> Result<Option<Metadata>> {
    let dir = path.parent().context("missing account directory")?;
    let owner = fs::symlink_metadata(dir)?;
    ensure!(
        owner.is_dir() && owner.mode() & 0o077 == 0,
        "unsafe account directory"
    );
    verify_private_dir_if_exists(dir)?;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(private_file(&meta, owner.uid()), "unsafe peer history");
            Ok(Some(meta))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn read(path: &Path) -> Option<History> {
    let expected = check_path(path).ok()??;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !private_file(&meta, expected.uid())
        || (meta.dev(), meta.ino()) != (expected.dev(), expected.ino())
        || meta.len() > MAX_BYTES as u64
    {
        return None;
    }
    let mut bytes = Vec::new();
    file.take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let data: History = serde_json::from_slice(&bytes).ok()?;
    (data.peers.len() <= MAX_RECENT).then_some(data)
}

fn save(path: &Path, snapshot: Option<History>) -> Result<()> {
    let existing = check_path(path)?;
    if let Some(data) = snapshot {
        let bytes = serde_json::to_vec(&data)?;
        ensure!(bytes.len() <= MAX_BYTES, "peer history too large");
        write_private_file_sync(path, &bytes)?;
    } else if existing.is_some() {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub(in crate::daemon) struct PeerHistory {
    changes: watch::Sender<Option<History>>,
    writer: JoinHandle<()>,
}

impl PeerHistory {
    pub(in crate::daemon) async fn load(acc: &Account, recent: &mut RecentPeers) -> Self {
        // A binding to both the local device and the UID/profile, not a credential.
        let scope = hmac_sha256_hex(acc.full_id().as_bytes(), acc.account_key().as_bytes());
        Self::open(acc.directory.join(FILE), scope, recent).await
    }

    async fn open(path: PathBuf, scope: String, recent: &mut RecentPeers) -> Self {
        let src = path.clone();
        let mut data = spawn_blocking(move || read(&src))
            .await
            .ok()
            .flatten()
            .filter(|data| data.scope == scope)
            .unwrap_or_else(|| History {
                scope,
                peers: Vec::new(),
            });
        let now = Instant::now();
        let wall = SystemTime::now();
        let before = data.peers.len();
        data.peers.retain(|p| {
            persistable(&p.ep, &p.profile)
                && p.remaining(wall).is_some_and(|left| {
                    recent.remember_boot(&p.ep, &p.id, &p.profile, now, left, wall)
                })
        });

        // Serialize replacements and logout cleanup, coalescing pending writes without
        // blocking discovery or keeping a dedicated thread alive between connections.
        let prune = before != data.peers.len();
        let (changes, mut rx) = watch::channel(Some(data));
        let writer = tokio::spawn(async move {
            while rx.changed().await.is_ok() {
                let snapshot = rx
                    .borrow_and_update()
                    .clone()
                    .filter(|v| !v.peers.is_empty());
                let dst = path.clone();
                if !matches!(
                    spawn_blocking(move || save(&dst, snapshot)).await,
                    Ok(Ok(()))
                ) {
                    tracing::warn!("could not update private peer history");
                }
            }
        });
        if prune {
            changes.send_modify(|_| {});
        }
        Self { changes, writer }
    }

    pub(in crate::daemon) fn authenticated(
        &mut self,
        ep: &DeviceEndpoint,
        id: Option<&str>,
        profile: Option<&str>,
    ) {
        let (Some(id), Some(profile)) = (id, profile) else {
            return;
        };
        if !persistable(ep, profile) || !super::admissible(ep, id, profile) {
            return;
        }
        let seen = SystemTime::now();
        self.changes.send_modify(|slot| {
            let Some(data) = slot else { return };
            data.peers.retain(|p| {
                p.remaining(seen).is_some()
                    && p.id != id
                    && p.ep.instance != ep.instance
                    && (p.ep.ip, p.ep.port) != (ep.ip, ep.port)
            });
            if data.peers.len() == MAX_RECENT {
                data.peers.remove(0);
            }
            data.peers.push(Peer {
                ep: ep.clone(),
                id: id.to_owned(),
                profile: profile.to_owned(),
                seen,
            });
        });
    }

    pub(in crate::daemon) async fn finish(self, clear: bool) {
        if clear {
            drop(self.changes.send_replace(None));
        }
        drop(self.changes); // changed() still delivers the last unseen value.
        if clear {
            let _ = self.writer.await;
        } else if timeout(Duration::from_secs(1), self.writer).await.is_err() {
            tracing::warn!("timed out flushing private peer history");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        net::Ipv4Addr,
        os::unix::fs::{PermissionsExt, symlink},
    };

    const WIFI: &str = "b47b38ce-4e38-4adf-ae23-6d7c231ceca1";
    const ID: &str = "authenticated-phone";

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("mhc-history-{}", Uuid::new_v4()));
            mi_core::common::ensure_private_dir_sync(&dir).unwrap();
            Self(dir.join(FILE))
        }

        async fn open(&self, scope: &str, recent: &mut RecentPeers) -> PeerHistory {
            PeerHistory::open(self.0.clone(), scope.to_owned(), recent).await
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    fn phone() -> DeviceEndpoint {
        DeviceEndpoint {
            local_ip: Ipv4Addr::new(192, 168, 1, 2),
            ip: Ipv4Addr::new(192, 168, 1, 3),
            port: 4455,
            name: "Phone".into(),
            instance: "phone._lyra-mdns._udp.local.".into(),
            device_type: 1,
        }
    }

    fn peer() -> Peer {
        Peer {
            ep: phone(),
            id: ID.into(),
            profile: WIFI.into(),
            seen: SystemTime::now(),
        }
    }

    #[test]
    fn age_is_absolute_and_future_times_are_invalid() {
        let p = peer();
        let second = Duration::from_secs(1);
        assert_eq!(p.remaining(p.seen - second), None);
        assert_eq!(p.remaining(p.seen + MAX_AGE - second), Some(second));
        assert_eq!(p.remaining(p.seen + MAX_AGE), None);
    }

    #[tokio::test]
    async fn only_authenticated_named_lan_phones_are_persisted() {
        let path = Temp::new();
        let mut recent = RecentPeers::default();
        let mut history = path.open("scope", &mut recent).await;
        for ep in [
            DeviceEndpoint {
                device_type: 4,
                ..phone()
            },
            DeviceEndpoint {
                name: "\n".into(),
                ..phone()
            },
            DeviceEndpoint {
                instance: String::new(),
                ..phone()
            },
            DeviceEndpoint {
                name: "a".repeat(129),
                ..phone()
            },
            DeviceEndpoint {
                ip: Ipv4Addr::new(198, 18, 0, 1),
                ..phone()
            },
            DeviceEndpoint {
                local_ip: Ipv4Addr::new(192, 168, 49, 1),
                ..phone()
            },
            DeviceEndpoint { port: 0, ..phone() },
        ] {
            history.authenticated(&ep, Some(ID), Some(WIFI));
        }
        history.authenticated(&phone(), None, Some(WIFI));
        history.authenticated(&phone(), Some("invalid id"), Some(WIFI));
        history.authenticated(&phone(), Some(ID), None);
        history.authenticated(&phone(), Some(ID), Some("ssid"));
        history.finish(false).await;
        assert!(!path.0.exists());
    }

    #[tokio::test]
    async fn boot_rechecks_disk_values_and_does_not_renew_them() {
        let path = Temp::new();
        let mut recent = RecentPeers::default();
        let mut p = peer();
        p.seen -= MAX_AGE - Duration::from_secs(60);
        let now = SystemTime::now();
        let peers = vec![
            p.clone(),
            Peer {
                seen: now + MAX_AGE,
                ..peer()
            },
            Peer {
                seen: now - MAX_AGE,
                ..peer()
            },
            Peer {
                profile: "wifi".into(),
                ..peer()
            },
            Peer {
                id: String::new(),
                ..peer()
            },
        ];
        save(
            &path.0,
            Some(History {
                scope: "scope".into(),
                peers,
            }),
        )
        .unwrap();
        let mut history = path.open("scope", &mut recent).await;
        assert!(
            recent
                .next(Instant::now() + Duration::from_secs(61), |_| true)
                .is_none()
        );
        let mut other = phone();
        other.instance = "other._lyra-mdns._udp.local.".into();
        other.port += 1;
        history.authenticated(&other, Some("another-phone"), Some(WIFI));
        history.finish(false).await;
        let saved = read(&path.0).unwrap();
        assert_eq!(saved.peers.len(), 2);
        assert_eq!(saved.peers[0].seen, p.seen);
    }

    #[tokio::test]
    async fn boot_is_scoped_and_one_shot_and_clear_follows_pending_writes() {
        let path = Temp::new();
        let mut recent = RecentPeers::default();
        let mut history = path.open("account-device", &mut recent).await;
        for i in 0..=MAX_RECENT {
            let mut ep = phone();
            ep.port += i as u16;
            ep.instance = format!("phone-{i}._lyra-mdns._udp.local.");
            history.authenticated(&ep, Some(&format!("test-phone-{i}")), Some(WIFI));
        }
        history.finish(false).await;
        let data = read(&path.0).unwrap();
        assert_eq!(data.peers.len(), MAX_RECENT);
        assert_eq!(data.peers[0].id, "test-phone-1");
        assert!(recent.next(Instant::now(), |_| true).is_none());

        path.open("other-device", &mut recent)
            .await
            .finish(false)
            .await;
        assert!(
            recent
                .next(Instant::now() + Duration::from_secs(4), |_| true)
                .is_none()
        );
        let before = Instant::now();
        let mut history = path.open("account-device", &mut recent).await;
        let first = &data.peers[0];
        let eligible = |ep: &DeviceEndpoint| ep.port == first.ep.port;
        assert!(recent.next(before, eligible).is_none());
        let now = Instant::now() + Duration::from_secs(4);
        let (ep, expected) = recent.next(now, eligible).unwrap();
        assert_eq!(ep, first.ep);
        assert!(expected.needs_live_label);
        assert!(expected.matches(Some(&first.id), Some(WIFI), now));
        assert!(!expected.matches(Some(ID), Some(WIFI), now));
        assert!(
            recent
                .next(now + Duration::from_secs(3), eligible)
                .is_none()
        );
        history.authenticated(&ep, Some(&first.id), Some(WIFI));
        tokio::task::yield_now().await;
        history.authenticated(&phone(), Some(ID), Some(WIFI));
        history.finish(true).await;
        assert!(!path.0.exists());
    }

    #[test]
    fn rejects_corruption_excess_entries_and_unsafe_paths() {
        let path = Temp::new();
        let file = &path.0;
        let mut data = History {
            scope: "scope".into(),
            peers: vec![peer()],
        };
        let mut bytes = serde_json::to_vec(&data).unwrap();
        bytes.resize(MAX_BYTES + 1, b' ');
        for bad in [bytes, b"{".to_vec()] {
            write_private_file_sync(file, &bad).unwrap();
            assert!(read(file).is_none());
        }
        data.peers.resize(MAX_RECENT + 1, peer());
        write_private_file_sync(file, &serde_json::to_vec(&data).unwrap()).unwrap();
        assert!(read(file).is_none());
        data.peers.truncate(1);
        save(file, Some(data.clone())).unwrap();
        assert_eq!(fs::metadata(file).unwrap().mode() & 0o777, 0o600);
        fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read(file).is_none());
        assert!(save(file, Some(data.clone())).is_err());
        fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
        let other = file.with_extension("other");
        fs::hard_link(file, &other).unwrap();
        assert!(read(file).is_none());
        assert!(save(file, None).is_err());
        fs::remove_file(file).unwrap();
        symlink(&other, file).unwrap();
        assert!(read(file).is_none());
        assert!(save(file, Some(data)).is_err());
        assert!(read(&other).is_some());
    }
}
