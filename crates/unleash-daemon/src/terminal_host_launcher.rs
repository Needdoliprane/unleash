// SPDX-License-Identifier: Apache-2.0
//! Typed host launch seam. The product implementation preserves the packaged
//! sibling binary and a cleared environment. Test injection is Rust-only.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;
use std::process::{Child, Command, Stdio};

/// Private file (`0600`) in the host runtime directory capturing its startup `stderr`
/// diagnostic so a refusal (such as `PROTOCOL_INCOMPATIBLE`) remains observable without
/// losing it to `/dev/null` and without keeping an open pipe.
pub const HOST_STDERR_FILENAME: &str = "host-stderr.log";

const MAX_HOST_STDERR_READ_BYTES: u64 = 512;
const MAX_HOST_STDERR_LINE_CHARS: usize = 256;

/// Reads the first non-empty bounded line from the host's private startup `stderr` file
/// (`0600`, non-symlink), stripping control characters. Returns `None` if absent, empty,
/// or unreadable.
#[must_use]
pub fn read_host_stderr_first_line(runtime_dir: &Path) -> Option<String> {
    let path = runtime_dir.join(HOST_STDERR_FILENAME);
    if unleash_platform::assert_not_under_claude(&path).is_err() {
        return None;
    }
    let meta = fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink()
        || !meta.is_file()
        || (meta.permissions().mode() & 0o7777) != 0o600
    {
        return None;
    }
    let file = File::open(&path).ok()?;
    let mut bytes = Vec::new();
    let mut limited = file.take(MAX_HOST_STDERR_READ_BYTES);
    limited.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let first = text.lines().find(|line| !line.trim().is_empty())?;
    let sanitized: String = first
        .trim()
        .chars()
        .filter(|ch| !ch.is_control() || *ch == '\t')
        .map(|ch| if ch == '\t' { ' ' } else { ch })
        .take(MAX_HOST_STDERR_LINE_CHARS)
        .collect();
    let trimmed = sanitized.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn open_private_host_stderr(bootstrap: &Path) -> io::Result<Stdio> {
    let Some(parent) = bootstrap.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(Stdio::null());
    };
    let path = parent.join(HOST_STDERR_FILENAME);
    unleash_platform::assert_not_under_claude(&path)
        .map_err(|err| io::Error::new(io::ErrorKind::PermissionDenied, err))?;
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "host stderr path must not be a symlink",
            ));
        }
        Ok(_) => fs::remove_file(&path)?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    Ok(Stdio::from(file))
}

/// Starts the host only after the caller consumed its durable dispatch permit.
/// The caller retains responsibility for identity capture and registration.
pub trait TerminalHostLauncher: Send + Sync {
    /// Launch the already selected packaged executable with its private bootstrap.
    /// The returned child must already be the leader of its own OS session.
    /// Neither argument carries a control secret value.
    ///
    /// # Errors
    /// Returns the operating system spawn failure; it does not retry or fall back.
    fn spawn(&self, executable: &Path, bootstrap: &Path) -> io::Result<Child>;
}

/// Default product launcher, with the same environment and stdio as the direct
/// launch path. It exposes no IPC or environment-controlled injection mechanism.
#[derive(Debug, Default)]
pub struct PackagedTerminalHostLauncher;

impl TerminalHostLauncher for PackagedTerminalHostLauncher {
    fn spawn(&self, executable: &Path, bootstrap: &Path) -> io::Result<Child> {
        if !executable.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "packaged process-host binary absent",
            ));
        }
        let stderr = open_private_host_stderr(bootstrap)?;
        let mut command = Command::new(executable);
        command
            .args([std::ffi::OsStr::new("--bootstrap"), bootstrap.as_os_str()])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr);
        // Capture the owned process after its session exists, before observing a
        // socket whose peer must match that exact native identity.
        unleash_process_host::configure_setsid_pre_exec(&mut command);
        command.spawn()
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::{
        HOST_STDERR_FILENAME, PackagedTerminalHostLauncher, TerminalHostLauncher,
        read_host_stderr_first_line,
    };

    #[test]
    fn t_f011_003_packaged_host_identity_starts_in_its_own_session()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = unleash_testkit::local_test_dir("packaged-host-session")?;
        let program = dir.path().join("host-without-setsid");
        // This fixture stays live and never changes its own group after exec.
        std::fs::write(&program, b"#!/bin/sh\nexec /bin/sleep 60\n")?;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700))?;

        let mut child = PackagedTerminalHostLauncher.spawn(&program, &dir.path().join("unused"))?;
        let pid = child.id();
        let observed = unleash_platform::inspect_process_identity(pid);
        let stopped = child.kill();
        child.wait()?;
        stopped?;
        let identity = observed?;
        assert_eq!(identity.pid, pid);
        assert_eq!(identity.pgid, pid);
        Ok(())
    }

    #[test]
    fn t_f011_003_packaged_host_preserves_first_stderr_line_in_private_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = unleash_testkit::local_test_dir("packaged-host-stderr")?;
        let program = dir.path().join("host-refuses-bootstrap");
        let expected =
            "unleash-process-host error: Contrat bootstrap non respecté (PROTOCOL_INCOMPATIBLE)";
        let script = format!("#!/bin/sh\nprintf '%s\\nsecond line\\n' '{expected}' >&2\nexit 1\n");
        std::fs::write(&program, script.as_bytes())?;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700))?;

        let mut child =
            PackagedTerminalHostLauncher.spawn(&program, &dir.path().join("bootstrap.json"))?;
        let status = child.wait()?;
        assert!(!status.success());

        let stderr_path = dir.path().join(HOST_STDERR_FILENAME);
        let meta = std::fs::symlink_metadata(&stderr_path)?;
        assert_eq!(meta.permissions().mode() & 0o7777, 0o600);
        assert_eq!(
            read_host_stderr_first_line(dir.path()).as_deref(),
            Some(expected)
        );
        Ok(())
    }
}
