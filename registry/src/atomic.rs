use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use crate::error::RegistryError;

/// Writes `contents` to a hidden temporary sibling, fsyncs it, renames it over `path`, then fsyncs the directory.
/// The temporary name is `.<file name>.tmp`, so it never equals `path` whatever the file name.
pub fn write_atomic(path: &Path, contents: &[u8], mode: u32) -> Result<(), RegistryError> {
    let io_err = |what: &'static str| move |source| RegistryError::Io { what, source };
    let dir = path.parent().ok_or_else(|| RegistryError::Io {
        what: "atomic write",
        source: std::io::Error::other("path has no parent directory"),
    })?;
    let name = path.file_name().ok_or_else(|| RegistryError::Io {
        what: "atomic write",
        source: std::io::Error::other("path has no file name"),
    })?;
    let mut tmp_name = OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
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
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("dns-reg-atomic-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    #[test]
    fn replaces_file_and_leaves_no_temporary() {
        let dir = scratch("replace");
        let path = dir.join("db.test");
        write_atomic(&path, b"first", 0o644).expect("write");
        write_atomic(&path, b"second", 0o644).expect("write");
        assert_eq!(std::fs::read(&path).expect("read"), b"second");
        assert!(!dir.join(".db.test.tmp").exists());
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn failed_write_keeps_zone_whose_name_ends_in_tmp() {
        let dir = scratch("tmp-suffix");
        let path = dir.join("db.a.tmp");
        write_atomic(&path, b"first", 0o644).expect("write");
        std::fs::create_dir(dir.join(".db.a.tmp.tmp")).expect("block temporary");
        assert!(write_atomic(&path, b"second", 0o644).is_err());
        assert_eq!(std::fs::read(&path).expect("read"), b"first");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
