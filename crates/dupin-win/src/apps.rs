use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const MAX_DEPTH: usize = 12;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct App {
    pub name: String,
    pub shortcut: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LaunchError {
    code: usize,
}

impl LaunchError {
    pub fn code(self) -> usize {
        self.code
    }
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ShellExecuteW failed with code {}", self.code)
    }
}

impl std::error::Error for LaunchError {}

pub fn discover() -> io::Result<Vec<App>> {
    let roots = [
        std::env::var_os("ProgramData").map(PathBuf::from),
        std::env::var_os("APPDATA").map(PathBuf::from),
    ]
    .into_iter()
    .flatten()
    .map(|root| root.join("Microsoft/Windows/Start Menu/Programs"));

    discover_from(roots)
}

pub fn discover_from(roots: impl IntoIterator<Item = PathBuf>) -> io::Result<Vec<App>> {
    let mut apps = Vec::new();
    let mut seen = HashSet::new();

    for root in roots {
        visit(&root, 0, &mut seen, &mut apps)?;
    }

    apps.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.shortcut.cmp(&right.shortcut))
    });
    Ok(apps)
}

impl App {
    pub fn launch(&self) -> Result<(), LaunchError> {
        let operation: Vec<u16> = OsStr::new("open").encode_wide().chain(Some(0)).collect();
        let path: Vec<u16> = self.shortcut.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: Both strings are NUL-terminated and live through the call; unused arguments are null.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                path.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        let code = result as usize;
        if code <= 32 {
            Err(LaunchError { code })
        } else {
            Ok(())
        }
    }
}

fn visit(directory: &Path, depth: usize, seen: &mut HashSet<String>, apps: &mut Vec<App>) -> io::Result<()> {
    if depth > MAX_DEPTH {
        return Ok(());
    }

    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };

    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            visit(&path, depth + 1, seen, apps)?;
        } else if kind.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("lnk"))
        {
            let key = path.to_string_lossy().to_lowercase();
            if seen.insert(key) {
                if let Some(name) = path.file_stem().and_then(OsStr::to_str) {
                    apps.push(App {
                        name: name.to_owned(),
                        shortcut: path,
                    });
                }
            }
        }
    }

    Ok(())
}
