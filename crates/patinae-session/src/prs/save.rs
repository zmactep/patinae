//! Publish completed PRS files in the destination directory.

use std::fs::{File, Permissions};
use std::io::{self, BufWriter, ErrorKind};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use patinae_scene::Session;
use tempfile::NamedTempFile;

use super::{load_prs_document, write_prs, PrsError, PRS_FORMAT_VERSION};

/// Atomically replace a PRS file, following symbolic links. Open readers and
/// other hard links continue to refer to the previous file.
///
/// # Errors
/// Returns an error if the session cannot be encoded, synced or published.
pub fn save_prs(session: &Session, path: &Path) -> Result<(), PrsError> {
    let (target, permissions) = destination(path)?;
    let replace = permissions.is_some();
    let temporary = stage(session, &target, permissions)?;
    if replace {
        temporary.persist(target).map_err(|e| e.error)?;
    } else {
        temporary.persist_noclobber(target).map_err(|e| e.error)?;
    }
    Ok(())
}

// Resolve the final component even if the symlink points at a new file.
fn destination(path: &Path) -> io::Result<(PathBuf, Option<Permissions>)> {
    let mut target = path.to_owned();
    for _ in 0..40 {
        let metadata = match target.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok((target, None)),
            Err(error) => return Err(error),
        };
        if metadata.is_symlink() {
            let link = target.read_link()?;
            target.pop();
            target.push(link);
            continue;
        }
        if !metadata.is_file() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "expected a regular file",
            ));
        }
        // Rename only checks directory access. Check write access to the
        // existing file (including ACLs) without truncating it.
        let file = File::options().write(true).open(&target)?;
        return Ok((target, Some(file.metadata()?.permissions())));
    }
    Err(io::Error::new(
        ErrorKind::InvalidInput,
        "too many symbolic links",
    ))
}

/// Publish a new PRS only after reloading and checking the written document.
///
/// # Errors
/// Returns an error on write or verification failure, or if the path is taken.
pub fn create_verified_prs(session: &Session, path: &Path) -> Result<(), PrsError> {
    // Avoid serializing and reloading a potentially large scene for a known
    // conflict. Only persist_noclobber decides the race with other writers.
    if path.symlink_metadata().is_ok() {
        return Err(PrsError::Io(ErrorKind::AlreadyExists.into()));
    }
    let temporary = stage(session, path, None)?;
    let version = load_prs_document(temporary.path())?.prs_format_version;
    if version != PRS_FORMAT_VERSION {
        return Err(PrsError::InvalidData(format!(
            "verification returned PRS format v{version}, expected v{PRS_FORMAT_VERSION}"
        )));
    }
    temporary.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

fn stage(
    session: &Session,
    path: &Path,
    permissions: Option<Permissions>,
) -> Result<NamedTempFile, PrsError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut builder = tempfile::Builder::new();
    builder.prefix(".prs-");
    #[cfg(unix)]
    if permissions.is_none() {
        // Match File::create, including the process umask.
        builder.permissions(Permissions::from_mode(0o666));
    }
    let temporary = builder.tempfile_in(parent)?;
    let file = temporary.as_file();
    write_prs(session, BufWriter::new(file))?;
    if let Some(permissions) = permissions {
        #[cfg(unix)]
        let permissions = Permissions::from_mode(permissions.mode() & 0o777);
        file.set_permissions(permissions)?;
    }
    file.sync_all()?;
    Ok(temporary)
}

#[cfg(unix)]
#[test]
fn save_follows_relative_symlinks_and_preserves_file_mode() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("scene.prs");
    let link = dir.path().join("alias.prs");
    symlink("scene.prs", &link).unwrap();
    let mut scene = Session::new();
    save_prs(&scene, &link).unwrap();
    std::fs::set_permissions(&target, Permissions::from_mode(0o640)).unwrap();
    scene.clear_color = [0.2, 0.3, 0.4];
    save_prs(&scene, &link).unwrap();
    assert_eq!(link.read_link().unwrap(), Path::new("scene.prs"));
    assert_eq!(
        target.metadata().unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(
        super::load_prs(&target).unwrap().clear_color,
        scene.clear_color
    );
}

#[test]
fn verification_failure_leaves_the_output_directory_empty() {
    use patinae_scene::{GroupObject, Object};

    let dir = tempfile::tempdir().unwrap();
    let mut scene = Session::new();
    let mut group = GroupObject::new("invalid");
    // An empty instance table can be serialized but fails validation on load.
    group.state_mut().instances = Some(Default::default());
    scene.registry.add(group);
    let error = create_verified_prs(&scene, &dir.path().join("output.prs")).unwrap_err();
    assert!(error.to_string().contains("instance"), "{error}");
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}
