use std::collections::HashMap;
use std::sync::Mutex;

use serde::Serialize;
use tokio::sync::broadcast;

use crate::file_transfer::SharedFileEntry;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlinePeerInfo {
    pub device_id: String,
    pub device_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileShareOrigin {
    pub from_device_id: String,
    pub from_label: String,
    /// `None` = visible to Host & all paired phones; `Some("host")` = Host-only; `Some(peer_id)` = private between sender & target phone.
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

pub struct PeerHub {
    tx: broadcast::Sender<PeerBusEvent>,
    file_origins: Mutex<HashMap<String, FileShareOrigin>>,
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
            file_origins: Mutex::new(HashMap::new()),
        }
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
        origin: FileShareOrigin,
    ) {
        let target_opt = origin
            .target_device_id
            .clone()
            .filter(|t| !t.is_empty() && t != "all");
        {
            let mut map = self.file_origins.lock().expect("file_origins lock");
            map.insert(
                file.name.clone(),
                FileShareOrigin {
                    target_device_id: target_opt.clone(),
                    ..origin.clone()
                },
            );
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
    }

    pub fn send_peer_text(
        &self,
        from_id: String,
        from_label: String,
        target_id: Option<String>,
        text: String,
    ) {
        let clean_target = target_id.filter(|t| !t.is_empty() && t != "all");
        let _ = self.tx.send(PeerBusEvent::PeerTextDrop {
            from_id,
            from_label,
            target_id: clean_target,
            text,
        });
    }

    /// Checks if `viewer_device_id` is authorized to see/download `file_name`.
    /// Files dropped directly in Mac Finder (no recorded origin) or targeted to `all` (`None`) are visible to all paired phones.
    /// Files targeted to `"host"` are only on the Mac; files targeted to `peer_b` are visible only to `sender` and `peer_b`.
    pub fn can_device_access_file(&self, file_name: &str, viewer_device_id: &str) -> bool {
        let map = self.file_origins.lock().expect("file_origins lock");
        let Some(origin) = map.get(file_name) else {
            return true;
        };
        if origin.from_device_id == viewer_device_id {
            return true;
        }
        match origin.target_device_id.as_deref() {
            None | Some("all") => true,
            Some("host") => false,
            Some(target) => target == viewer_device_id,
        }
    }

    pub fn annotate_files_for_device(
        &self,
        files: Vec<SharedFileEntry>,
        viewer_device_id: &str,
    ) -> Vec<AnnotatedSharedFile> {
        let map = self.file_origins.lock().expect("file_origins lock");
        files
            .into_iter()
            .filter(|f| {
                let Some(origin) = map.get(&f.name) else {
                    return true;
                };
                if origin.from_device_id == viewer_device_id {
                    return true;
                }
                match origin.target_device_id.as_deref() {
                    None | Some("all") => true,
                    Some("host") => false,
                    Some(target) => target == viewer_device_id,
                }
            })
            .map(|f| {
                let origin = map.get(&f.name);
                AnnotatedSharedFile {
                    name: f.name,
                    size_bytes: f.size_bytes,
                    modified_sec: f.modified_sec,
                    from_device_id: origin.map(|o| o.from_device_id.clone()),
                    from_label: origin.map(|o| o.from_label.clone()),
                    target_device_id: origin.and_then(|o| o.target_device_id.clone()),
                    target_label: origin.and_then(|o| o.target_label.clone()),
                }
            })
            .collect()
    }
}
