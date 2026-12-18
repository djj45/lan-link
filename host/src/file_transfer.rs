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

/// Sanitizes an untrusted filename into a safe single-segment basename.
/// Rejects empty strings, hidden dotfiles (`.DS_Store`, `.env`), and path traversal (`..`).
pub fn sanitize_file_name(raw: &str) -> Result<String, FileTransferError> {
    let trimmed = raw.trim().replace('\\', "/");
    let base = trimmed
        .rsplit('/')
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control() && *c != '\0')
        .collect::<String>();
    let cleaned = base.trim().trim_start_matches('.').trim();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return Err(FileTransferError::InvalidFileName);
    }
    // Truncate excessively long names while preserving extension
    if cleaned.len() > 200 {
        let (stem, ext) = split_stem_and_ext(cleaned);
        let short_stem: String = stem.chars().take(160).collect();
        return Ok(match ext {
            Some(e) => format!("{short_stem}.{e}"),
            None => short_stem,
        });
    }
    Ok(cleaned.to_string())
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
    if !initial.exists() {
        return initial;
    }
    let (stem, ext) = split_stem_and_ext(safe_name);
    for idx in 1..10_000 {
        let candidate_name = match ext {
            Some(e) => format!("{stem} ({idx}).{e}"),
            None => format!("{stem} ({idx})"),
        };
        let candidate = dir.join(candidate_name);
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}_{}", crate::pairing::unix_now_sec()))
}

pub fn default_transfer_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("LAN_CONTROL_FILES_DIR") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let downloads = PathBuf::from(home).join("Downloads");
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

        let final_path = resolve_unique_dest_path(&self.root_dir, &safe_name);
        let final_name = final_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&safe_name)
            .to_string();

        let part_name = format!(
            ".uploading_{}_{}.part",
            std::process::id(),
            crate::pairing::unix_now_sec()
        );
        let temp_path = self.root_dir.join(part_name);

        let mut file = tokio::fs::File::create(&temp_path)
            .await
            .map_err(|e| FileTransferError::Io(e.to_string()))?;

        let mut total_bytes: u64 = 0;
        while let Some(chunk_res) = stream.next().await {
            let chunk = match chunk_res {
                Ok(c) => c,
                Err(err) => {
                    let _ = tokio::fs::remove_file(&temp_path).await;
                    return Err(FileTransferError::Io(err.to_string()));
                }
            };
            let bytes = chunk.as_ref();
            total_bytes = total_bytes.saturating_add(bytes.len() as u64);
            if total_bytes > MAX_UPLOAD_BYTES {
                let _ = tokio::fs::remove_file(&temp_path).await;
                return Err(FileTransferError::PayloadTooLarge);
            }
            if let Err(err) = file.write_all(bytes).await {
                let _ = tokio::fs::remove_file(&temp_path).await;
                return Err(FileTransferError::Io(err.to_string()));
            }
        }

        if let Err(err) = file.flush().await {
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err(FileTransferError::Io(err.to_string()));
        }
        drop(file);

        // Re-check destination uniqueness right before atomic rename in case of concurrent uploads
        let target_path = if final_path.exists() {
            resolve_unique_dest_path(&self.root_dir, &final_name)
        } else {
            final_path
        };
        let saved_name = target_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&final_name)
            .to_string();

        tokio::fs::rename(&temp_path, &target_path)
            .await
            .map_err(|e| FileTransferError::Io(e.to_string()))?;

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
            if name_str.starts_with('.') {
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
        items.sort_by(|a, b| b.modified_sec.cmp(&a.modified_sec).then_with(|| a.name.cmp(&b.name)));
        Ok(items)
    }

    pub async fn open_for_download(
        &self,
        raw_name: &str,
    ) -> Result<(String, u64, tokio::fs::File), FileTransferError> {
        let safe_name = sanitize_file_name(raw_name)?;
        if safe_name != raw_name.trim() {
            return Err(FileTransferError::InvalidFileName);
        }
        let path = self.root_dir.join(&safe_name);
        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|_| FileTransferError::FileNotFound)?;
        if !meta.is_file() {
            return Err(FileTransferError::FileNotFound);
        }
        let file = tokio::fs::File::open(&path)
            .await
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
