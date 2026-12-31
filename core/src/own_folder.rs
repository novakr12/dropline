use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

// On Windows, skip the app's own folder when searching PATH so a file dropped beside the exe
// can't hijack external tools like tailscale.exe.
pub fn installed_program(name: &str) -> io::Result<PathBuf> {
    if !cfg!(windows) {
        return Ok(PathBuf::from(name));
    }
    let own = own_folder()?;
    let search = std::env::var_os("PATH").unwrap_or_default();
    find_program(&format!("{name}.exe"), &search, &own)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{name} is not installed")))
}

// Used on Windows to refuse saving received files into Dropline's own folder (prevents DLL planting).
pub(crate) fn is_in_own_folder(target: &Path) -> bool {
    cfg!(windows) && own_folder().is_ok_and(|own| is_inside(&own, target))
}

fn own_folder() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    exe.parent().unwrap_or(&exe).canonicalize()
}

fn find_program(file_name: &str, search: &OsStr, own: &Path) -> Option<PathBuf> {
    std::env::split_paths(search)
        .filter(|dir| dir.is_absolute() && !is_inside(own, dir))
        .map(|dir| dir.join(file_name))
        .find(|program| program.is_file())
}

fn is_inside(folder: &Path, target: &Path) -> bool {
    target
        .ancestors()
        .find_map(|path| path.canonicalize().ok())
        .is_some_and(|path| path.starts_with(folder))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_run_from_or_saved_into_the_own_folder() {
        let root = std::env::temp_dir().join(format!("dropline-own-{}", std::process::id()));
        let (own, system) = (root.join("app"), root.join("system"));
        for dir in [&own, &system] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("tool.exe"), "").unwrap();
        }
        let own = own.canonicalize().unwrap();

        let both = std::env::join_paths([&own, &system]).unwrap();
        assert_eq!(
            find_program("tool.exe", &both, &own),
            Some(system.join("tool.exe"))
        );
        assert_eq!(find_program("tool.exe", own.as_os_str(), &own), None);

        assert!(is_inside(&own, &root.join("app/new.dll")));
        assert!(is_inside(&own, &root.join("app/not/there/yet.dll")));
        assert!(!is_inside(&own, &root.join("app-files/new.dll")));
        assert!(!is_inside(&own, &root.join("photo.jpg")));
        let _ = std::fs::remove_dir_all(&root);
    }
}
