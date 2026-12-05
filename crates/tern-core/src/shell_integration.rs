//! Shell integration: scripts that have a shell tell the terminal when each
//! command line starts to run (OSC 133;C) and when it has finished, with
//! its exit status (OSC 133;D). The app reports these to its listener as
//! [crate::SessionEvents::command_started] and
//! [crate::SessionEvents::command_finished].
//!
//! The scripts are part of the binary. [install] writes them to a folder,
//! from where bash and fish users source them and zsh loads them by itself:
//! a session given the folder's `zsh` subfolder in
//! [crate::SessionConfig::zsh_dotdir] starts zsh with ZDOTDIR set to it.
//! The `.zshenv` there puts the user's ZDOTDIR back (passed on in
//! `TERN_ZSH_ZDOTDIR` when it was set), reads the user's own `.zshenv`,
//! and loads the integration, after which zsh reads the user's other
//! startup files as it always does.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The scripts, by the name they are written under in the folder.
pub const FILES: [(&str, &str); 4] = [
    ("tern.zsh", include_str!("../shell-integration/tern.zsh")),
    ("tern.bash", include_str!("../shell-integration/tern.bash")),
    ("tern.fish", include_str!("../shell-integration/tern.fish")),
    (
        "zsh/.zshenv",
        include_str!("../shell-integration/zsh/.zshenv"),
    ),
];

/// The variable a zsh started with the integration finds the user's own
/// ZDOTDIR in; unset when the user had none.
pub const USER_ZDOTDIR: &str = "TERN_ZSH_ZDOTDIR";

/// The script for a shell: "zsh", "bash" or "fish".
pub fn script(shell: &str) -> Option<&'static str> {
    let name = format!("tern.{shell}");
    FILES
        .iter()
        .find(|(file, _)| *file == name)
        .map(|(_, text)| *text)
}

/// Where the app writes the scripts: a folder in the user's private
/// temporary folder, named after the scripts' contents, so that different
/// versions of the app never share one.
pub fn default_dir() -> Option<PathBuf> {
    let base = user_temp_dir()?;
    Some(base.join(format!("tern-shell-integration-{:016x}", fingerprint())))
}

/// Writes the scripts into dir, making it (private to the user) if it is
/// missing. Files already as they should be are left alone. A folder that
/// is not the user's own, or that others may write to, is refused: a shell
/// runs what is in it.
pub fn install(dir: &Path) -> io::Result<()> {
    for sub in [dir.to_path_buf(), dir.join("zsh")] {
        match fs::DirBuilder::new().mode(0o700).create(&sub) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let meta = fs::symlink_metadata(&sub)?;
        // SAFETY: getuid has no preconditions.
        let me = unsafe { libc::getuid() };
        if !meta.is_dir() || meta.uid() != me || meta.mode() & 0o022 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} is not a folder only this user can change",
                    sub.display()
                ),
            ));
        }
    }
    for (name, text) in FILES {
        let path = dir.join(name);
        if fs::read(&path).is_ok_and(|have| have == text.as_bytes()) {
            continue;
        }
        // Written beside it and renamed over it, so a shell starting now
        // reads the old file or the new one, never half of one.
        let tmp = dir.join(format!(
            ".{}.{}",
            name.replace('/', "-"),
            std::process::id()
        ));
        let written = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut f| io::Write::write_all(&mut f, text.as_bytes()))
            .and_then(|()| fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)))
            .and_then(|()| fs::rename(&tmp, &path));
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    }
    Ok(())
}

/// The user's own temporary folder, which only the user can open.
fn user_temp_dir() -> Option<PathBuf> {
    let mut buf = vec![0u8; 1024];
    // SAFETY: confstr writes at most buf.len() bytes, NUL included.
    let n = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if n == 0 || n > buf.len() {
        return None;
    }
    buf.truncate(n - 1);
    let dir = PathBuf::from(OsStr::from_bytes(&buf));
    dir.is_absolute().then_some(dir)
}

/// FNV-1a over every script, names included.
fn fingerprint() -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (name, text) in FILES {
        for &b in name.as_bytes().iter().chain(&[0]).chain(text.as_bytes()) {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_are_found_by_shell() {
        assert!(script("zsh").unwrap().contains("133;C"));
        assert!(script("bash").unwrap().contains("133;D"));
        assert!(script("fish").unwrap().contains("fish_postexec"));
        assert_eq!(script("tcsh"), None);
        assert_eq!(script("zsh/.zshenv"), None);
    }

    #[test]
    fn the_default_folder_is_private_and_named_for_its_contents() {
        let dir = default_dir().expect("a temporary folder");
        assert!(dir.is_absolute());
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(
            name,
            format!("tern-shell-integration-{:016x}", fingerprint())
        );
    }

    #[test]
    fn installing_writes_every_script_and_refuses_a_shared_folder() {
        let base = std::env::temp_dir().join(format!("tern-si-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let dir = base.join("ok");
        install(&dir).expect("install");
        for (name, text) in FILES {
            assert_eq!(fs::read_to_string(dir.join(name)).unwrap(), text, "{name}");
        }
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        // Again: nothing to change.
        install(&dir).expect("install again");
        // A changed file is put right.
        fs::write(dir.join("tern.zsh"), "echo changed").unwrap();
        install(&dir).expect("repair");
        assert_eq!(
            fs::read_to_string(dir.join("tern.zsh")).unwrap(),
            FILES[0].1
        );
        // A folder others can write to is not used.
        let shared = base.join("shared");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(install(&shared).is_err());
        assert!(!shared.join("tern.zsh").exists());
        fs::remove_dir_all(&base).unwrap();
    }
}
