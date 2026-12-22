use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::RegistryError;

/// Writes `contents` to a temporary sibling, fsyncs it, renames it over `path`, then fsyncs the directory.
pub fn write_atomic(path: &Path, contents: &[u8], mode: u32) -> Result<(), RegistryError> {
    let io_err = |what: &'static str| move |source| RegistryError::Io { what, source };
    let dir = path.parent().ok_or_else(|| RegistryError::Io {
        what: "atomic write",
        source: std::io::Error::other("path has no parent directory"),
    })?;
    let tmp: PathBuf = path.with_extension("tmp");
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    let mut file = options.open(&tmp).map_err(io_err("open temporary file"))?;
    file.write_all(contents)
        .map_err(io_err("write temporary file"))?;
    file.sync_all().map_err(io_err("fsync temporary file"))?;
    drop(file);
    fs::rename(&tmp, path).map_err(io_err("rename temporary file"))?;
    fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(io_err("fsync directory"))
}

/// Runs blocking file I/O off the async runtime and maps a join failure to a registry error.
pub async fn run_blocking<T, F>(what: &'static str, job: F) -> Result<T, RegistryError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, RegistryError> + Send + 'static,
{
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|e| RegistryError::Io {
            what,
            source: std::io::Error::other(e),
        })?
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::write_atomic;

    #[test]
    fn replaces_file_and_leaves_no_temporary() {
        let dir = std::env::temp_dir().join(format!("dns-reg-atomic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("db.test");
        write_atomic(&path, b"first", 0o644).expect("write");
        write_atomic(&path, b"second", 0o644).expect("write");
        assert_eq!(std::fs::read(&path).expect("read"), b"second");
        assert!(!dir.join("db.tmp").exists());
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
