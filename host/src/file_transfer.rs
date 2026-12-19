use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use futures_util::Stream;
use futures_util::StreamExt;
use serde::Serialize;
use tokio::io::AsyncWriteExt;

/// Maximum single file upload size (8 GiB) to guard disk exhaustion while supporting 4K videos.
pub const MAX_UPLOAD_BYTES: u64 = 8 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedFileEntry {
    pub name: String,
    pub size_bytes: u64,
    pub modified_sec: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileTransferError {
    InvalidFileName,
    FileNotFound,
    PayloadTooLarge,
    Io(String),
}

impl FileTransferError {
    pub fn as_code(&self) -> &'static str {
        match self {
            Self::InvalidFileName => "invalid_file_name",
            Self::FileNotFound => "file_not_found",
            Self::PayloadTooLarge => "payload_too_large",
            Self::Io(_) => "io_error",
        }
    }
}

/// Keep a single portable basename even if a phone supplies a full path.
pub fn sanitize_file_name(raw: &str) -> Result<String, FileTransferError> {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .replace([':', '<', '>', '"', '|', '?', '*'], "_");
    let clean = base.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if clean.is_empty() {
        return Err(FileTransferError::InvalidFileName);
    }
    // Leave space for a collision suffix. Bound UTF-8 bytes as well as UTF-16 units.
    let (stem, ext) = split_stem_and_ext(clean);
    let mut name = if clean.len() > 224 {
        let suffix = ext
            .filter(|e| e.len() <= 32)
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        let prefix = if suffix.is_empty() { clean } else { stem };
        let cut = prefix.floor_char_boundary(224 - suffix.len());
        format!("{}{suffix}", prefix[..cut].trim_end_matches([' ', '.']))
    } else {
        clean.to_owned()
    };
    if windows_device(&name) {
        name.insert(0, '_');
    }
    Ok(name)
}

fn windows_device(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        matches!(
            stem.strip_prefix(prefix),
            Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        )
    })
}

// Check exact basenames, including collision suffixes and existing files on Unix.
// A download must never remap a requested name to another file.
fn valid_download_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
        && (!cfg!(windows)
            || (!windows_device(name)
                && !name.ends_with(['.', ' '])
                && !name.contains([':', '<', '>', '"', '|', '?', '*'])))
}

fn split_stem_and_ext(name: &str) -> (&str, Option<&str>) {
    match name.rfind('.') {
        Some(idx) if idx > 0 && idx + 1 < name.len() => (&name[..idx], Some(&name[idx + 1..])),
        _ => (name, None),
    }
}

/// Resolves a non-colliding destination path inside `dir` (e.g. `photo.jpg` -> `photo (1).jpg`).
pub fn resolve_unique_dest_path(dir: &Path, safe_name: &str) -> PathBuf {
    let initial = dir.join(safe_name);
    if std::fs::symlink_metadata(&initial).is_err() {
        return initial;
    }
    let (stem, ext) = split_stem_and_ext(safe_name);
    for idx in 1..10_000 {
        let candidate_name = match ext {
            Some(e) => format!("{stem} ({idx}).{e}"),
            None => format!("{stem} ({idx})"),
        };
        let candidate = dir.join(candidate_name);
        if std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    dir.join(format!(
        "{stem}_{}",
        crate::crypto::hex_encode(&crate::crypto::random_bytes::<8>())
    ))
}

pub fn default_transfer_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("LAN_CONTROL_FILES_DIR") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    #[cfg(windows)]
    if let Some(dir) = crate::windows_desktop::downloads_directory() {
        return dir.join("LAN Control");
    }
    if let Some(home) = std::env::home_dir() {
        let downloads = home.join("Downloads");
        if downloads.is_dir() {
            return downloads.join("LAN Control");
        }
    }
    PathBuf::from("received_files")
}

#[derive(Debug, Clone)]
pub struct FileTransferStore {
    root_dir: PathBuf,
}

impl FileTransferStore {
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        let dir = root_dir.into();
        let _ = std::fs::create_dir_all(&dir);
        Self { root_dir: dir }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub async fn save_stream<S, B, E>(
        &self,
        raw_file_name: &str,
        mut stream: S,
    ) -> Result<SharedFileEntry, FileTransferError>
    where
        S: Stream<Item = Result<B, E>> + Unpin,
        B: AsRef<[u8]>,
        E: std::fmt::Display,
    {
        let safe_name = sanitize_file_name(raw_file_name)?;
        tokio::fs::create_dir_all(&self.root_dir)
            .await
            .map_err(|e| FileTransferError::Io(e.to_string()))?;

        let (temp, handle) = crate::storage::StagedFile::create(&self.root_dir)
            .map_err(|e| FileTransferError::Io(e.to_string()))?;
        let mut file = tokio::fs::File::from_std(handle);

        let mut total_bytes: u64 = 0;
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.map_err(|e| FileTransferError::Io(e.to_string()))?;
            let bytes = chunk.as_ref();
            total_bytes = total_bytes.saturating_add(bytes.len() as u64);
            if total_bytes > MAX_UPLOAD_BYTES {
                return Err(FileTransferError::PayloadTooLarge);
            }
            if let Err(err) = file.write_all(bytes).await {
                return Err(FileTransferError::Io(err.to_string()));
            }
        }

        if let Err(err) = file.flush().await {
            return Err(FileTransferError::Io(err.to_string()));
        }
        drop(file);

        // A hard link publishes the completed file without replacing a concurrent
        // upload. The staging name is removed by StagedFile on every return path.
        let target_path = loop {
            let dest = resolve_unique_dest_path(&self.root_dir, &safe_name);
            match tokio::fs::hard_link(&temp.0, &dest).await {
                Ok(()) => break dest,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(FileTransferError::Io(e.to_string())),
            }
        };
        let saved_name = target_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();

        Ok(SharedFileEntry {
            name: saved_name,
            size_bytes: total_bytes,
            modified_sec: crate::pairing::unix_now_sec(),
        })
    }

    pub async fn list_files(&self) -> Result<Vec<SharedFileEntry>, FileTransferError> {
        let _ = tokio::fs::create_dir_all(&self.root_dir).await;
        let mut dir = tokio::fs::read_dir(&self.root_dir)
            .await
            .map_err(|e| FileTransferError::Io(e.to_string()))?;

        let mut items = Vec::new();
        while let Ok(Some(entry)) = dir.next_entry().await {
            let Ok(file_type) = entry.file_type().await else {
                continue;
            };
            if !file_type.is_file() {
                continue;
            }
            let raw_name = entry.file_name();
            let Some(name_str) = raw_name.to_str() else {
                continue;
            };
            if !valid_download_name(name_str) {
                continue;
            }
            let Ok(meta) = entry.metadata().await else {
                continue;
            };
            let modified_sec = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            items.push(SharedFileEntry {
                name: name_str.to_string(),
                size_bytes: meta.len(),
                modified_sec,
            });
        }

        // Most recently modified files first
        items.sort_by(|a, b| {
            b.modified_sec
                .cmp(&a.modified_sec)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(items)
    }

    pub async fn open_for_download(
        &self,
        raw_name: &str,
    ) -> Result<(String, u64, tokio::fs::File), FileTransferError> {
        if !valid_download_name(raw_name) {
            return Err(FileTransferError::InvalidFileName);
        }
        let safe_name = raw_name.to_owned();
        let path = self.root_dir.join(&safe_name);
        let meta = tokio::fs::symlink_metadata(&path)
            .await
            .map_err(|_| FileTransferError::FileNotFound)?;
        if !meta.is_file() {
            return Err(FileTransferError::FileNotFound);
        }
        let mut opts = tokio::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(windows)]
        opts.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
        let file = opts
            .open(&path)
            .await
            .map_err(|_| FileTransferError::FileNotFound)?;
        #[cfg(windows)]
        crate::storage::windows::regular_file_info(&file)
            .map_err(|_| FileTransferError::FileNotFound)?;
        Ok((safe_name, meta.len(), file))
    }
}

/// Encodes a UTF-8 filename for RFC 5987 `Content-Disposition: attachment; filename*=UTF-8''...`
pub fn encode_rfc5987_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len() * 3);
    for &b in name.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}
