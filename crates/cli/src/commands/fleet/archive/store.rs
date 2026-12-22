//! A private, flat object store. The caller controls its parent directory.
//! Addresses always come from file contents. A second writer may add an
//! identical object, but may never replace one, even to repair corruption.
use super::{Result, bytes};
use sha2::{Digest as _, Sha256};
use std::{
    fs,
    io::{ErrorKind, Write as _},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub(super) struct Store {
    root: PathBuf,
}

pub(super) fn hash(data: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(data))
}

impl Store {
    pub(super) fn open(root: &Path) -> Result<Self> {
        if !fs::symlink_metadata(root)?.is_dir() {
            return Err("rollback store must be a private directory".into());
        }
        Ok(Self {
            root: root.canonicalize()?,
        })
    }

    fn path(&self, digest: &str) -> Result<PathBuf> {
        let address = digest
            .strip_prefix("sha256:")
            .ok_or("invalid object address")?;
        if address.len() != 64
            || !address
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err("invalid rollback object address".into());
        }
        Ok(self.root.join(address))
    }

    pub(super) fn get(&self, digest: &str, limit: usize) -> Result<Vec<u8>> {
        let data = bytes(&self.path(digest)?, limit)?;
        if hash(&data) != digest {
            return Err("rollback object failed integrity check".into());
        }
        Ok(data)
    }

    pub(super) fn put(&self, data: &[u8], expected: &str) -> Result<()> {
        if hash(data) != expected {
            return Err("rollback input changed while archiving".into());
        }
        let path = self.path(expected)?;
        let mut file = NamedTempFile::new_in(&self.root)?;
        file.write_all(data)?;
        file.as_file().sync_all()?;
        if let Err(err) = file.persist_noclobber(path)
            && err.error.kind() != ErrorKind::AlreadyExists
        {
            return Err(err.error.into());
        }
        self.get(expected, data.len())?;
        Ok(())
    }

    pub(super) fn flush(&self) -> Result<()> {
        #[cfg(unix)]
        fs::File::open(&self.root)?.sync_all()?;
        Ok(())
    }
}

/// Only normal, relative path components are allowed inside a fresh private
/// restore directory. Check this before any file creation or source lookup.
pub(super) fn path(root: &Path, name: &str) -> Result<PathBuf> {
    if name.is_empty()
        || !name.is_ascii()
        || name.len() > 512
        || name.contains(['\\', ':'])
        || name.bytes().any(|c| c.is_ascii_control())
        || name
            .split('/')
            .any(|c| matches!(c, "" | "." | "..") || c.ends_with(['.', ' ']))
    {
        return Err("unsafe rollback file name".into());
    }
    Ok(root.join(name))
}

pub(super) fn write(root: &Path, name: &str, data: &[u8]) -> Result<()> {
    let file = path(root, name)?;
    fs::create_dir_all(file.parent().ok_or("invalid rollback path")?)?;
    fs::File::create_new(file)?.write_all(data)?;
    Ok(())
}

pub(super) fn fresh(root: &Path) -> Result<()> {
    match fs::symlink_metadata(root) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        _ => Err("rollback output must be a fresh path".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_existing_objects_are_never_repaired_in_place() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        let digest = hash(b"good");
        store.put(b"good", &digest)?;
        store.put(b"good", &digest)?;
        assert!(store.get(&digest, 3).is_err());
        assert!(store.get("sha256:../bad", 1).is_err());
        assert!(store.put(b"evil", &digest).is_err());
        let address = store.path(&digest)?;
        fs::write(&address, b"bad")?;
        assert!(store.put(b"good", &digest).is_err());
        assert_eq!(fs::read(address)?, b"bad");
        Ok(())
    }

    #[test]
    fn no_paths_from_an_archive_can_escape() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        for name in [
            "", "/a", "a/../b", "a/./b", "a//b", "a\\b", "a:", "x/.. ", "x\0y",
        ] {
            assert!(path(root, name).is_err());
        }
        write(root, "lib/sub.ts", b"fixture")?;
        assert!(write(root, "lib/sub.ts", b"other").is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn existing_links_are_never_followed() -> Result<()> {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let store = Store::open(root)?;
        let digest = hash(b"target");
        write(root, "file", b"target")?;
        symlink(root.join("file"), store.path(&digest)?)?;
        symlink(root, root.join("linked-store"))?;
        assert!(Store::open(&root.join("linked-store")).is_err());
        assert!(store.put(b"target", &digest).is_err());
        assert!(store.get(&digest, 4096).is_err());
        Ok(())
    }
}
