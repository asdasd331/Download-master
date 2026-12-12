//! Launching files / folders with the operating system shell.
use std::io;
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::Command;

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Starts `cmd` and reaps it on a helper thread, so short-lived launchers such as `xdg-open`
/// and `open` do not stay behind as zombie processes for the rest of the session.
#[cfg(not(windows))]
fn launch(mut cmd: Command) -> io::Result<()> {
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Opens a file (or folder) with its default application.
///
/// On Windows this calls `ShellExecuteW` directly instead of `cmd /C start "" <path>`:
/// file names can come from a server, and `cmd` would interpret characters such as `&`
/// or `%VAR%` in them. `ShellExecuteW` does no command-line parsing at all.
#[cfg(windows)]
pub fn open_path(path: &Path) -> io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show_cmd: i32,
        ) -> isize;
    }
    const SW_SHOWNORMAL: i32 = 1;

    let path = absolute(path);
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let verb: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
    // SAFETY: both strings are NUL-terminated UTF-16 buffers that outlive the call; null
    // is allowed for the window, parameters and directory arguments.
    let code = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            wide.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Values above 32 mean success; anything else is an error code.
    if code > 32 {
        Ok(())
    } else {
        Err(io::Error::other(format!("ShellExecuteW failed with code {code}")))
    }
}

#[cfg(not(windows))]
pub fn open_path(path: &Path) -> io::Result<()> {
    let path = absolute(path);
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(not(target_os = "macos"))]
    let program = "xdg-open";
    let mut cmd = Command::new(program);
    cmd.arg(&path);
    launch(cmd)
}

/// Opens the containing folder with the file highlighted where the platform supports it.
pub fn reveal(path: &Path) -> io::Result<()> {
    let path = absolute(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // explorer needs `/select,"<path>"` as one raw argument; Windows file names
        // cannot contain a double quote, so plain quoting is sufficient.
        // If the file is gone, fall back to opening the folder itself.
        if path.exists() {
            std::process::Command::new("explorer")
                .raw_arg(format!("/select,\"{}\"", path.display()))
                .spawn()
                .map(|_| ())
        } else {
            open_path(path.parent().unwrap_or(&path))
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("open");
        cmd.arg("-R").arg(&path);
        launch(cmd)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        open_path(path.parent().unwrap_or(&path))
    }
}
