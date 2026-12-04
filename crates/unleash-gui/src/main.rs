// SPDX-License-Identifier: Apache-2.0
//! Point d'entrée binaire de l'hôte desktop OVPT Unleash (`unleash-gui`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::io::Write;
use std::path::PathBuf;
use unleash_client::ClientConfig;
use unleash_platform::{SOCKET_FILENAME, canonical_rendezvous_dir};
use unleash_protocol::ClientKind;

fn default_client_config() -> Option<ClientConfig> {
    let dir: PathBuf = canonical_rendezvous_dir().ok()?;
    let sock = dir.join(SOCKET_FILENAME);
    Some(ClientConfig::new(
        sock,
        ClientKind::Gui,
        env!("CARGO_PKG_VERSION"),
    ))
}

fn wants_version_flag<I>(args: I) -> bool
where
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    for arg in args {
        let token = arg.as_ref();
        if token == "--" {
            break;
        }
        if token == "--version" || token == "-V" {
            return true;
        }
    }
    false
}

fn main() -> Result<(), unleash_gui::GuiError> {
    if wants_version_flag(std::env::args().skip(1)) {
        writeln!(
            std::io::stdout(),
            "unleash-gui {}",
            env!("CARGO_PKG_VERSION")
        )
        .map_err(|err| unleash_gui::GuiError::Tauri(err.to_string()))?;
        return Ok(());
    }
    unleash_gui::run(default_client_config())
}

#[cfg(test)]
mod tests {
    use super::wants_version_flag;

    #[test]
    fn upd_001_detects_version_flags_before_tauri_init() {
        assert!(wants_version_flag(["--version"]));
        assert!(wants_version_flag(["-V"]));
        assert!(!wants_version_flag(["--", "--version"]));
        assert!(!wants_version_flag(["--other"]));
        assert!(!wants_version_flag(std::iter::empty::<&str>()));
    }
}
