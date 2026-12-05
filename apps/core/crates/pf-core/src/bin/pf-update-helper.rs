//! Update the installed or portable application after the desktop app exits.

#[cfg(windows)]
mod windows {
    use sha2::{Digest, Sha256};
    use std::{
        ffi::{c_void, OsString},
        fs::{self, File},
        io::{self, Read, Write},
        os::windows::{ffi::OsStrExt, process::CommandExt},
        path::{Path, PathBuf},
        process::Command,
        ptr, thread,
        time::{Duration, Instant},
    };

    const SYNCHRONIZE: u32 = 0x0010_0000;
    const INFINITE: u32 = u32::MAX;
    const REPLACEFILE_IGNORE_MERGE_ERRORS: u32 = 2;

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, timeout: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn ReplaceFileW(
            replaced: *const u16,
            replacement: *const u16,
            backup: *const u16,
            flags: u32,
            exclude: *mut c_void,
            reserved: *mut c_void,
        ) -> i32;
    }

    fn sibling(target: &Path, suffix: &str) -> PathBuf {
        let mut name = target.as_os_str().to_os_string();
        name.push(suffix);
        name.into()
    }

    fn wait_for_app(pid: u32) -> io::Result<()> {
        let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            let error = io::Error::last_os_error();
            // The app can exit before the worker obtains its handle.
            return if error.raw_os_error() == Some(87) {
                Ok(())
            } else {
                Err(error)
            };
        }
        let result = unsafe { WaitForSingleObject(handle, INFINITE) };
        let error = io::Error::last_os_error();
        unsafe { CloseHandle(handle) };
        if result == 0 {
            Ok(())
        } else {
            Err(error)
        }
    }

    fn verify(path: &Path, expected: &str) -> io::Result<()> {
        let mut file = File::open(path)?;
        let mut hash = Sha256::new();
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
        }
        if format!("{:x}", hash.finalize()) == expected {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "SHA256 mismatch",
            ))
        }
    }

    fn replace(target: &Path, expected: &str) -> io::Result<()> {
        let staged = sibling(target, ".pfnew");
        let backup = sibling(target, ".pfold");
        verify(&staged, expected)?;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let (target_wide, staged_wide, backup_wide) = (wide(target), wide(&staged), wide(&backup));
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let result = unsafe {
                ReplaceFileW(
                    target_wide.as_ptr(),
                    staged_wide.as_ptr(),
                    backup_wide.as_ptr(),
                    REPLACEFILE_IGNORE_MERGE_ERRORS,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if result != 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if !target.exists() && backup.exists() {
                fs::rename(&backup, target)?;
            }
            // The NSIS launcher can still be exiting after the desktop app closes.
            if Instant::now() >= deadline
                || !matches!(error.raw_os_error(), Some(5 | 32 | 33 | 1224))
            {
                return Err(error);
            }
            thread::sleep(Duration::from_millis(200));
        }
    }

    fn install(target: &Path, setup: &Path, expected: &str) -> io::Result<()> {
        verify(setup, expected)?;
        let directory = target.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "installation directory missing",
            )
        })?;
        // NSIS requires /D= as the last argument and reads the rest of the command line literally.
        let mut destination = OsString::from("/D=");
        destination.push(directory);
        let status = Command::new(setup)
            .args(["/S", "/UPDATE", "--updated"])
            .raw_arg(destination)
            .current_dir(directory)
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "NSIS installer exited with {status}"
            )))
        }
    }

    pub fn run() -> io::Result<()> {
        let mut args = std::env::args_os().skip(1);
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid update arguments");
        let first = args.next().ok_or_else(invalid)?;
        let (setup, target) = if first == "--install" {
            (
                Some(PathBuf::from(args.next().ok_or_else(invalid)?)),
                PathBuf::from(args.next().ok_or_else(invalid)?),
            )
        } else {
            (None, PathBuf::from(first))
        };
        let pid = args
            .next()
            .and_then(|n| n.into_string().ok())
            .and_then(|n| n.parse::<u32>().ok())
            .ok_or_else(invalid)?;
        let digest = args
            .next()
            .and_then(|s| s.into_string().ok())
            .ok_or_else(invalid)?;
        let restart = sibling(&target, &format!(".pfrestart-{pid}"));
        let failure = sibling(&target, ".pfupdate-error");
        let args = args.collect::<Vec<OsString>>();
        if !target.is_absolute()
            || setup.as_ref().is_some_and(|path| !path.is_absolute())
            || pid == 0
            || digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(invalid());
        }

        io::stdout().write_all(b"ready\n")?;
        io::stdout().flush()?;
        if let Err(error) = wait_for_app(pid).and_then(|()| match &setup {
            Some(setup) => install(&target, setup, &digest),
            None => replace(&target, &digest),
        }) {
            let _ = fs::write(&failure, error.to_string());
        }
        let restart_requested = restart.exists();
        if restart_requested {
            fs::remove_file(&restart)?;
        }
        if target.exists() && (setup.is_some() || restart_requested) {
            let dir = target.parent().ok_or_else(invalid)?;
            if let Err(error) = Command::new(&target).args(args).current_dir(dir).spawn() {
                fs::write(&failure, error.to_string())?;
                return Err(error);
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    windows::run()
}

#[cfg(not(windows))]
fn main() {}
