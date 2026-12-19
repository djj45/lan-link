use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use crate::storage::write_private_json;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};
use tokio::sync::broadcast;

use crate::file_transfer::SharedFileEntry;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlinePeerInfo {
    pub device_id: String,
    pub device_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileShareOrigin {
    pub from_device_id: String,
    pub from_label: String,
    /// `None` = visible to Host & all paired phones; `Some("host")` = Host-only; `Some(peer_id)` = Host, sender and target phone only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnotatedSharedFile {
    pub name: String,
    pub size_bytes: u64,
    pub modified_sec: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_label: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PeerBusEvent {
    PeersUpdated {
        peers: Vec<OnlinePeerInfo>,
    },
    PeerFileDrop {
        #[serde(rename = "fromId")]
        from_id: String,
        #[serde(rename = "fromLabel")]
        from_label: String,
        /// `None` = broadcast to all other online phones; `Some(id)` = deliver only to `id`.
        #[serde(rename = "targetId", skip_serializing_if = "Option::is_none")]
        target_id: Option<String>,
        file: SharedFileEntry,
    },
    PeerTextDrop {
        #[serde(rename = "fromId")]
        from_id: String,
        #[serde(rename = "fromLabel")]
        from_label: String,
        #[serde(rename = "targetId", skip_serializing_if = "Option::is_none")]
        target_id: Option<String>,
        text: String,
    },
}

impl PeerBusEvent {
    /// Checks whether a live WebSocket session belonging to `viewer_device_id` should receive this event.
    pub fn should_deliver_to(&self, viewer_device_id: &str) -> bool {
        match self {
            Self::PeersUpdated { .. } => true,
            Self::PeerFileDrop {
                from_id, target_id, ..
            }
            | Self::PeerTextDrop {
                from_id, target_id, ..
            } => {
                if from_id == viewer_device_id {
                    return false;
                }
                match target_id.as_deref() {
                    None | Some("all") => true,
                    Some("host") => false,
                    Some(target) => target == viewer_device_id,
                }
            }
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct FileIdentity {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    inode: u64,
    // Legacy grants with no Windows file ID cannot authorize another file.
    #[cfg(windows)]
    #[serde(default)]
    windows_id: Option<(u32, u64)>,
}

impl FileIdentity {
    fn at_path(path: &Path) -> io::Result<Self> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            let file = fs::File::options()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)?;
            Self::read(&file.metadata()?, &file)
        }
        #[cfg(not(windows))]
        Self::read(&fs::symlink_metadata(path)?)
    }

    fn read(
        meta: &fs::Metadata,
        #[cfg(windows)] file: &impl std::os::windows::io::AsRawHandle,
    ) -> io::Result<Self> {
        if !meta.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            inode: std::os::unix::fs::MetadataExt::ino(meta),
            #[cfg(windows)]
            windows_id: {
                let info = crate::storage::windows::regular_file_info(file)?;
                let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
                if index == 0 {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                Some((info.dwVolumeSerialNumber, index))
            },
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct FileGrant {
    origin: FileShareOrigin,
    identity: Option<FileIdentity>,
}

impl FileGrant {
    fn permits(&self, id: &str) -> bool {
        self.origin.from_device_id == id
            || match self.origin.target_device_id.as_deref() {
                None => true,
                Some("host") => false,
                Some(target) => target == id,
            }
    }
}

type Grants = HashMap<String, FileGrant>;
const SHARE_INDEX: &str = ".lan-control-shares.json";

pub struct PeerHub {
    tx: broadcast::Sender<PeerBusEvent>,
    directory: Option<PathBuf>,
    // A corrupt index stays closed and is never overwritten by a later upload.
    file_origins: Mutex<io::Result<Grants>>,
}

impl Default for PeerHub {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(128);
        Self {
            tx,
            directory: None,
            file_origins: Mutex::new(Ok(Grants::new())),
        }
    }

    pub fn with_directory(dir: &Path) -> Self {
        let path = dir.join(SHARE_INDEX);
        #[cfg(windows)]
        let index = crate::storage::open_private(&path);
        #[cfg(not(windows))]
        let index = fs::File::open(&path);
        let grants = match index {
            Ok(file) => serde_json::from_reader(file).map_err(io::Error::from),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Grants::new()),
            Err(e) => Err(e),
        };
        if let Err(e) = &grants {
            eprintln!("Cannot load file permissions: {e}");
        }
        Self {
            directory: Some(dir.to_owned()),
            file_origins: Mutex::new(grants),
            ..Self::new()
        }
    }

    pub(crate) fn file_grant_participants(&self) -> HashSet<String> {
        let state = self.file_origins.lock().expect("file_origins lock");
        let mut ids = HashSet::new();
        if let Ok(grants) = state.as_ref() {
            for grant in grants.values() {
                ids.insert(grant.origin.from_device_id.clone());
                ids.extend(grant.origin.target_device_id.iter().cloned());
            }
        }
        ids
    }

    pub fn subscribe(&self) -> broadcast::Receiver<PeerBusEvent> {
        self.tx.subscribe()
    }

    pub fn notify_peers_updated(&self, peers: Vec<OnlinePeerInfo>) {
        let _ = self.tx.send(PeerBusEvent::PeersUpdated { peers });
    }

    pub fn record_and_announce_file(
        &self,
        file: SharedFileEntry,
        mut origin: FileShareOrigin,
    ) -> io::Result<()> {
        origin.target_device_id = origin.target_device_id.filter(|t| t != "all");
        let target_opt = origin.target_device_id.clone();
        {
            let mut state = self.file_origins.lock().expect("file_origins lock");
            let grants = state
                .as_mut()
                .map_err(|_| io::Error::other("unavailable file permissions"))?;
            let identity = self
                .directory
                .as_ref()
                .map(|dir| FileIdentity::at_path(&dir.join(&file.name)))
                .transpose()?;
            let mut updated = grants.clone();
            updated.insert(
                file.name.clone(),
                FileGrant {
                    origin: origin.clone(),
                    identity,
                },
            );
            if let Some(dir) = &self.directory {
                write_private_json(&dir.join(SHARE_INDEX), &updated)?;
            }
            *grants = updated;
        }

        // Only push phone toast if not strictly "host"-only
        if target_opt.as_deref() != Some("host") {
            let _ = self.tx.send(PeerBusEvent::PeerFileDrop {
                from_id: origin.from_device_id,
                from_label: origin.from_label,
                target_id: target_opt,
                file,
            });
        }
        Ok(())
    }

    pub fn send_peer_text(
        &self,
        from_id: String,
        from_label: String,
        target_id: Option<String>,
        text: String,
    ) {
        let clean_target = target_id.filter(|t| t != "all");
        let _ = self.tx.send(PeerBusEvent::PeerTextDrop {
            from_id,
            from_label,
            target_id: clean_target,
            text,
        });
    }

    // Legacy files, manually copied files and same-name replacements have no
    // implied grant. A Host Console upload explicitly shares a new copy.
    fn visible_origin(
        &self,
        name: &str,
        viewer: &str,
        opened: Option<FileIdentity>,
    ) -> Option<FileShareOrigin> {
        let state = self.file_origins.lock().expect("file_origins lock");
        let grant = state.as_ref().ok()?.get(name)?;
        if !grant.permits(viewer) {
            return None;
        }
        if let Some(dir) = &self.directory {
            let current = match opened {
                Some(identity) => Ok(identity),
                None => FileIdentity::at_path(&dir.join(name)),
            }
            .ok()?;
            if grant.identity.as_ref()? != &current {
                return None;
            }
        }
        Some(grant.origin.clone())
    }

    pub fn can_device_access_file(&self, name: &str, viewer: &str) -> bool {
        self.visible_origin(name, viewer, None).is_some()
    }

    pub(crate) fn permits_open_file(
        &self,
        name: &str,
        viewer: &str,
        meta: &fs::Metadata,
        _file: &tokio::fs::File,
    ) -> bool {
        let identity = FileIdentity::read(
            meta,
            #[cfg(windows)]
            _file,
        );
        identity.is_ok_and(|id| self.visible_origin(name, viewer, Some(id)).is_some())
    }

    pub fn annotate_files_for_device(
        &self,
        files: Vec<SharedFileEntry>,
        viewer: &str,
    ) -> Vec<AnnotatedSharedFile> {
        files
            .into_iter()
            .filter_map(|f| {
                let origin = self.visible_origin(&f.name, viewer, None)?;
                Some(AnnotatedSharedFile {
                    name: f.name,
                    size_bytes: f.size_bytes,
                    modified_sec: f.modified_sec,
                    from_device_id: Some(origin.from_device_id),
                    from_label: Some(origin.from_label),
                    target_device_id: origin.target_device_id,
                    target_label: origin.target_label,
                })
            })
            .collect()
    }
}
