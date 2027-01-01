//! The blob store on a filesystem.

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use tokio::io::AsyncWriteExt as _;

use super::{BlobKey, BlobStore, BlobStoreError};

/// A [`BlobStore`] in a directory of a filesystem.
///
/// Each client and each worker must see the same directory, for example on a
/// shared mount. The store never removes a blob. The path of a blob is
/// `<root>/<first 2 characters of the key>/<key>`.
///
/// A `put` syncs the file, then renames it. On unix it then syncs the
/// 2-character directory and then the root, so that the new entries stay after
/// a crash.
///
/// A `put` that is cut off (a timeout of the codec, or a crash) can leave a file
/// with the name `.tmp-<uuid>` in a 2-character directory. The file is
/// harmless. Your lifetime rule by age must also remove these files.
///
/// A store call that the time limit of the codec cuts off leaves its file
/// operation running on a blocking thread. On a mount that hangs (for example a
/// hard NFS mount), each attempt can hold one more thread, until the blocking
/// pool is full. Use a mount with its own I/O timeout.
///
/// On unix, the store creates a directory with the mode `0700` and a file with
/// the mode `0600`. Each client and each worker must thus run as the same user.
#[derive(Debug, Clone)]
pub struct FsBlobStore {
    root: PathBuf,
}

impl FsBlobStore {
    /// A store in the directory `root`.
    ///
    /// The store never creates `root`, so a root that does not exist gives an
    /// error here. This does not find each missing mount: a mount point with no
    /// mount is usually an empty directory that exists. Thus use a subdirectory
    /// inside the mount as the root, and call
    /// [`ClaimCheckCodec::verify_store`](super::ClaimCheckCodec::verify_store)
    /// at start.
    ///
    /// # Errors
    ///
    /// Fails if `root` is not a directory that exists.
    pub fn open(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        if !std::fs::metadata(&root)?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "the root of a blob store must be a directory",
            ));
        }
        Ok(Self { root })
    }

    /// The 2-character directory of `key`.
    fn dir(&self, key: &BlobKey) -> PathBuf {
        self.root.join(&key.as_str()[..2])
    }
}

#[async_trait::async_trait]
impl BlobStore for FsBlobStore {
    async fn put(&self, key: &BlobKey, bytes: &[u8]) -> Result<(), BlobStoreError> {
        let dir = self.dir(key);
        create_dir(&dir).await.map_err(other)?;

        // A reader sees only the renamed file, so it never sees a part of a blob.
        let temp = dir.join(format!(".tmp-{}", uuid::Uuid::new_v4()));
        let destination = dir.join(key.as_str());
        if let Err(error) = write_new(&temp, bytes).await {
            remove_temp(&temp).await;
            return Err(other(error));
        }
        if let Err(error) = tokio::fs::rename(&temp, &destination).await {
            // On Windows a rename can fail while a reader has the destination open.
            let stored = refresh_if_equal(&destination, bytes).await;
            remove_temp(&temp).await;
            if !stored {
                return Err(other(error));
            }
        }

        #[cfg(unix)]
        {
            sync_dir(&dir).await.map_err(other)?;
            // Also if `dir` was there: a concurrent `put` may have created it
            // and not yet synced the root.
            sync_dir(&self.root).await.map_err(other)?;
        }
        Ok(())
    }

    async fn get(&self, key: &BlobKey) -> Result<Vec<u8>, BlobStoreError> {
        tokio::fs::read(self.dir(key).join(key.as_str()))
            .await
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => BlobStoreError::NotFound,
                _ => other(error),
            })
    }
}

fn other(error: io::Error) -> BlobStoreError {
    BlobStoreError::Other(Box::new(error))
}

/// Create `dir`, but not its parent. A directory that exists is a success.
async fn create_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let builder = {
        let mut builder = tokio::fs::DirBuilder::new();
        builder.mode(0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = tokio::fs::DirBuilder::new();
    match builder.create(dir).await {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

/// Write `bytes` to the new file `path` and sync it.
async fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path).await?;
    file.write_all(bytes).await?;
    // `sync_all` does not report a write that failed in the background.
    file.flush().await?;
    file.sync_all().await
}

/// If the file at `path` holds exactly `bytes`, set its modification time to
/// now. Return `true` only if the two steps succeed.
async fn refresh_if_equal(path: &Path, bytes: &[u8]) -> bool {
    if !matches!(tokio::fs::read(path).await, Ok(stored) if stored == bytes) {
        return false;
    }
    match tokio::fs::OpenOptions::new().write(true).open(path).await {
        Ok(file) => file
            .into_std()
            .await
            .set_modified(SystemTime::now())
            .is_ok(),
        Err(_) => false,
    }
}

/// Remove a temporary file, if it is there.
async fn remove_temp(path: &Path) {
    // The result of the `put` does not change if the removal fails.
    let _ = tokio::fs::remove_file(path).await;
}

/// Sync `dir`, so that a new entry in it stays after a crash.
#[cfg(unix)]
async fn sync_dir(dir: &Path) -> io::Result<()> {
    tokio::fs::File::open(dir).await?.sync_all().await
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn key() -> BlobKey {
        BlobKey::of(b"blob")
    }

    fn path(root: &Path, key: &BlobKey) -> PathBuf {
        root.join(&key.as_str()[..2]).join(key.as_str())
    }

    fn names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn open_fails_for_a_missing_path_and_for_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        assert!(FsBlobStore::open(dir.path().join("no")).is_err());
        assert!(FsBlobStore::open(&file).is_err());
        assert!(!dir.path().join("no").exists());
    }

    #[tokio::test]
    async fn two_instances_on_one_directory_share_a_blob() {
        let dir = tempfile::tempdir().unwrap();
        let a = FsBlobStore::open(dir.path()).unwrap();
        let b = FsBlobStore::open(dir.path()).unwrap();
        a.put(&key(), b"blob").await.unwrap();
        assert_eq!(b.get(&key()).await.unwrap(), b"blob");
        assert!(path(dir.path(), &key()).is_file());
    }

    #[tokio::test]
    async fn a_second_put_makes_the_file_newer() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsBlobStore::open(dir.path()).unwrap();
        store.put(&key(), b"blob").await.unwrap();
        let file = path(dir.path(), &key());
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
        store.put(&key(), b"blob").await.unwrap();
        let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
        assert!(modified.elapsed().unwrap_or_default() < Duration::from_secs(60));
    }

    #[tokio::test]
    async fn a_put_repairs_a_file_with_wrong_content() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsBlobStore::open(dir.path()).unwrap();
        let file = path(dir.path(), &key());
        std::fs::create_dir(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"bad").unwrap();
        store.put(&key(), b"blob").await.unwrap();
        assert_eq!(store.get(&key()).await.unwrap(), b"blob");
    }

    #[tokio::test]
    async fn get_of_a_missing_key_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsBlobStore::open(dir.path()).unwrap();
        assert!(matches!(
            store.get(&key()).await,
            Err(BlobStoreError::NotFound)
        ));
    }

    #[tokio::test]
    async fn no_temporary_file_stays() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsBlobStore::open(dir.path()).unwrap();
        store.put(&key(), b"blob").await.unwrap();
        let sub = dir.path().join(&key().as_str()[..2]);
        assert_eq!(names(&sub), [key().as_str()]);
    }

    #[tokio::test]
    async fn a_failed_rename_is_an_error_and_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsBlobStore::open(dir.path()).unwrap();
        // A file cannot be renamed onto a directory.
        std::fs::create_dir_all(path(dir.path(), &key())).unwrap();
        assert!(matches!(
            store.put(&key(), b"blob").await,
            Err(BlobStoreError::Other(_))
        ));
        let sub = dir.path().join(&key().as_str()[..2]);
        assert_eq!(names(&sub), [key().as_str()]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn puts_of_one_key_at_the_same_time_all_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsBlobStore::open(dir.path()).unwrap();
        let tasks: Vec<_> = (0..16)
            .map(|_| {
                let store = store.clone();
                tokio::spawn(async move { store.put(&key(), b"blob").await })
            })
            .collect();
        for task in tasks {
            task.await.unwrap().unwrap();
        }
        assert_eq!(store.get(&key()).await.unwrap(), b"blob");
        let sub = dir.path().join(&key().as_str()[..2]);
        assert_eq!(names(&sub), [key().as_str()]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_modes_are_0700_and_0600() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let store = FsBlobStore::open(dir.path()).unwrap();
        store.put(&key(), b"blob").await.unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let file = path(dir.path(), &key());
        assert_eq!(mode(file.parent().unwrap()), 0o700);
        assert_eq!(mode(&file), 0o600);
    }
}
