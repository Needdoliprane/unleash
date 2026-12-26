// SPDX-License-Identifier: Apache-2.0
//! T-F002-007. Publication atomique en échec puis reprise dans un autre processus.

use std::{env, fs, path::Path, process::Command};
use unleash_store::fs_sync::write_atomic_durable;

const PAYLOAD: &[u8] = b"contenu de reprise";

#[test]
fn publish_after_restart() -> Result<(), Box<dyn std::error::Error>> {
    const CHILD: &str = "UNLEASH_TEST_PUBLISH_RESTART";
    if let Some(dir) = env::var_os(CHILD) {
        let dest = Path::new(&dir).join("export");
        if dest.is_dir() {
            assert!(write_atomic_durable(&dest, PAYLOAD, 0o600).is_err());
        } else {
            write_atomic_durable(&dest, PAYLOAD, 0o600)?;
        }
        return Ok(());
    }

    let dir = tempfile::tempdir()?;
    let dest = dir.path().join("export");
    let child = || -> std::io::Result<_> {
        Command::new(env::current_exe()?)
            .args(["--exact", "publish_after_restart"])
            .env(CHILD, dir.path())
            .status()
    };
    fs::create_dir(&dest)?;
    assert!(child()?.success());
    assert!(dest.is_dir());
    let after_error = fs::read_dir(dir.path())?.count();
    fs::remove_dir(&dest)?;
    let restart = child()?;
    assert_eq!((after_error, restart.success()), (1, true));
    assert_eq!(fs::read(&dest)?, PAYLOAD);
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);

    // Les fichiers d'une autre tentative ne nous appartiennent pas.
    let other = dir.path().join(".export.1.tmp");
    fs::write(&other, b"autre tentative")?;
    fs::write(&dest, b"ancienne version")?;
    assert!(child()?.success());
    assert_eq!(fs::read(other)?, b"autre tentative");
    assert_eq!(fs::read(dest)?, PAYLOAD);
    assert_eq!(fs::read_dir(dir.path())?.count(), 2);
    Ok(())
}
