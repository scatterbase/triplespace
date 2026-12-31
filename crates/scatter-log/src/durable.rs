//! Files that are on the disk before their writer goes on: the instance's signing key
//! (01 §4.3; 0006 A82), the secrets of a backup and the files of a bundle (01 §8.2;
//! 0103 A24).
//!
//! A write that returned is in memory: a power cut may leave a file that is empty, or no
//! file at all, since the name is the directory's and is written on its own. What is done
//! here is done once both are forced out, the file and then the directory that names it.
//! A directory can be forced out on Unix alone; elsewhere only the files are.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::Path;

/// Makes the file `path`, which must not exist, holding `bytes`, readable on Unix by its
/// owner alone. What fails once the file is made removes it, so that half a secret is
/// never left where a whole one is looked for.
///
/// # Errors
///
/// A file that exists already, or the file system's.
pub fn create_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    or_nothing(path, || {
        file.write_all(bytes)?;
        file.sync_all()?;
        sync_name(path)
    })
}

/// Finishes the file `path`, just made, with `rest`; where that fails, removes it.
fn or_nothing(path: &Path, rest: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let done = rest();
    if done.is_err() {
        let _ = fs::remove_file(path);
    }
    done
}

/// Makes the directory `dir` and those above it that are not there, each one's name on the
/// disk: a tree forced out below a directory whose own name is not is lost with it.
///
/// # Errors
///
/// The file system's; what was made by then stays.
pub fn create_dir_all(dir: &Path) -> io::Result<()> {
    let mut missing = Vec::new();
    for at in dir.ancestors() {
        if at.as_os_str().is_empty() || at.is_dir() {
            break;
        }
        missing.push(at);
    }
    fs::create_dir_all(dir)?;
    missing.into_iter().try_for_each(sync_name)
}

/// Puts `bytes` at `path`, in place of what is there: written beside it, under the same
/// name with the extension `tmp`, and renamed, so that at no time is there less than one
/// whole file.
///
/// # Errors
///
/// The file system's; what was at `path` is then as it was, or replaced whole.
pub fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    sync_name(path)
}

/// Forces out every file and directory under `dir`, whoever wrote them, and `dir`'s own
/// name: the last step of a directory that is a copy of something.
///
/// # Errors
///
/// The file system's.
pub fn sync_tree(dir: &Path) -> io::Result<()> {
    fn inside(dir: &Path) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                inside(&entry.path())?;
            } else {
                File::open(entry.path())?.sync_all()?;
            }
        }
        sync_dir(dir)
    }
    inside(dir)?;
    sync_name(dir)
}

/// Forces out the name of `path`, which is its directory's.
fn sync_name(path: &Path) -> io::Result<()> {
    match path.parent() {
        // A name alone is one in the working directory.
        Some(dir) if dir.as_os_str().is_empty() => sync_dir(Path::new(".")),
        Some(dir) => sync_dir(dir),
        None => Ok(()),
    }
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // the Unix one can fail
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("durable-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 01 §4.3 (0006 A82): a secret is made once, for its owner alone, and never over a
    /// file that is there; one that cannot be made leaves nothing.
    #[test]
    fn a_secret_is_made_once_and_for_its_owner() {
        let dir = scratch("secret");
        let path = dir.join("a.key");
        create_private(&path, b"one\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"one\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let e = create_private(&path, b"two\n").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"one\n");
        let nowhere = dir.join("none/b.key");
        create_private(&nowhere, b"two\n").unwrap_err();
        assert!(!nowhere.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 01 §4.3 (0006 A82): what fails once the file is made, a full disk or one that cannot
    /// be forced out, leaves no file, so that the next try is not refused for half a secret.
    #[test]
    fn a_secret_that_was_not_finished_is_not_left() {
        let dir = scratch("half");
        let path = dir.join("a.key");
        fs::write(&path, b"ha").unwrap();
        let full = || Err(io::Error::from(io::ErrorKind::StorageFull));
        let e = or_nothing(&path, full).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::StorageFull);
        assert!(!path.exists());
        create_private(&path, b"one\n").unwrap();
        or_nothing(&path, || Ok(())).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"one\n");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 01 §8.2 (0103 A24): directories are made down to the one asked for, over what is
    /// there, and a file in the way is an error.
    #[test]
    fn a_directory_is_made_with_those_above_it() {
        let dir = scratch("above");
        create_dir_all(&dir.join("a/b/c")).unwrap();
        create_dir_all(&dir.join("a/b/c")).unwrap();
        create_dir_all(&dir.join("a/b/d")).unwrap();
        assert_eq!(fs::read_dir(dir.join("a/b")).unwrap().count(), 2);
        fs::write(dir.join("file"), "x").unwrap();
        create_dir_all(&dir.join("file/a")).unwrap_err();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 01 §8.2 (0103 A24): what is replaced is one whole file or the other, with nothing
    /// left beside it, and a file named alone is one in the working directory.
    #[test]
    fn a_file_is_replaced_whole() {
        let dir = scratch("replace");
        let path = dir.join("bundle.cbor");
        replace(&path, b"one").unwrap();
        replace(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::write(dir.join("a/b/c"), "three").unwrap();
        sync_tree(&dir).unwrap();
        assert!(sync_tree(&dir.join("none")).is_err());
        sync_name(Path::new("a-name-alone")).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
