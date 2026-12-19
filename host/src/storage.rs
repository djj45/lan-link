//! Small state files are staged privately on the destination filesystem.
#[cfg(windows)]
pub(crate) mod windows;

use crate::crypto::{hex_encode, random_bytes};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(crate) struct StagedFile(pub PathBuf);

impl StagedFile {
    pub fn create(dir: &Path) -> io::Result<(Self, fs::File)> {
        let path = dir.join(format!(
            ".lan-control-{}.tmp",
            hex_encode(&random_bytes::<16>())
        ));
        #[cfg(windows)]
        let file = windows::create_private(&path)?;
        #[cfg(not(windows))]
        let file = {
            let mut opts = fs::OpenOptions::new();
            opts.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            opts.open(&path)?
        };
        Ok((Self(path), file))
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(crate) fn write_private_json(path: &Path, data: &impl serde::Serialize) -> io::Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let (temp, mut file) = StagedFile::create(dir)?;
    file.write_all(&serde_json::to_vec_pretty(data)?)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp.0, path)?;
    // Rename is the commit point. A failed directory sync cannot roll it
    // back, so surface the durability warning without reverting live state.
    #[cfg(unix)]
    if let Err(err) = fs::File::open(dir).and_then(|f| f.sync_all()) {
        eprintln!("Could not sync state directory after rename: {err}");
    }
    Ok(())
}

pub(crate) fn open_private(path: &Path) -> io::Result<fs::File> {
    #[cfg(windows)]
    {
        windows::open_private(path)
    }
    #[cfg(not(windows))]
    {
        let file = fs::File::open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if file.metadata()?.permissions().mode() & 0o7777 != 0o600 {
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
        }
        Ok(file)
    }
}
