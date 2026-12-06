// SPDX-License-Identifier: Apache-2.0
//! Point d'entrée binaire de l'hôte desktop OVPT Unleash (`unleash-gui`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::io::Write;
use std::path::PathBuf;
use unleash_client::ClientConfig;
use unleash_gui::GuiError;
use unleash_platform::{SOCKET_FILENAME, canonical_rendezvous_dir};
use unleash_protocol::ClientKind;

fn parse_socket_flag<I>(args: I) -> Result<Option<PathBuf>, GuiError>
where
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    let mut iter = args.into_iter();
    let mut socket: Option<PathBuf> = None;
    while let Some(arg) = iter.next() {
        let token = arg.as_ref();
        if token == "--" {
            break;
        }
        if let Some(raw) = token.strip_prefix("--socket=") {
            if raw.trim().is_empty() {
                return Err(GuiError::InvalidInput {
                    detail: String::from("--socket requiert un chemin non vide"),
                });
            }
            socket = Some(PathBuf::from(raw));
        } else if token == "--socket" {
            let Some(next) = iter.next() else {
                return Err(GuiError::InvalidInput {
                    detail: String::from("--socket requiert un chemin"),
                });
            };
            let raw = next.as_ref();
            if raw.trim().is_empty() || raw == "--" {
                return Err(GuiError::InvalidInput {
                    detail: String::from("--socket requiert un chemin non vide"),
                });
            }
            socket = Some(PathBuf::from(raw));
        }
    }
    Ok(socket)
}

fn resolve_socket_with_env<I>(
    args: I,
    env_socket: Option<std::ffi::OsString>,
) -> Result<Option<PathBuf>, GuiError>
where
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    if let Some(explicit) = parse_socket_flag(args)? {
        return Ok(Some(explicit));
    }
    if let Some(env_val) = env_socket
        && !env_val.is_empty()
    {
        return Ok(Some(PathBuf::from(env_val)));
    }
    Ok(canonical_rendezvous_dir()
        .ok()
        .map(|dir| dir.join(SOCKET_FILENAME)))
}

fn client_config_from_args<I>(
    args: I,
    env_socket: Option<std::ffi::OsString>,
) -> Result<Option<ClientConfig>, GuiError>
where
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    let Some(sock) = resolve_socket_with_env(args, env_socket)? else {
        return Ok(None);
    };
    Ok(Some(ClientConfig::new(
        sock,
        ClientKind::Gui,
        env!("CARGO_PKG_VERSION"),
    )))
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

fn main() -> Result<(), GuiError> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if wants_version_flag(args.iter().map(String::as_str)) {
        writeln!(
            std::io::stdout(),
            "unleash-gui {}",
            env!("CARGO_PKG_VERSION")
        )
        .map_err(|err| GuiError::Tauri(err.to_string()))?;
        return Ok(());
    }
    let config = client_config_from_args(
        args.iter().map(String::as_str),
        std::env::var_os("UNLEASH_SOCKET_PATH"),
    )?;
    unleash_gui::run(config)
}

#[cfg(test)]
mod tests {
    use super::{client_config_from_args, parse_socket_flag, wants_version_flag};
    use std::ffi::OsString;
    use std::path::PathBuf;

    #[test]
    fn upd_001_detects_version_flags_before_tauri_init() {
        assert!(wants_version_flag(["--version"]));
        assert!(wants_version_flag(["-V"]));
        assert!(!wants_version_flag(["--", "--version"]));
        assert!(!wants_version_flag(["--other"]));
        assert!(!wants_version_flag(std::iter::empty::<&str>()));
    }

    #[test]
    fn first_launch_gui_supports_socket_flag_and_env_before_canonical_rendezvous() {
        let from_arg = client_config_from_args(["--socket", "/tmp/custom-gui.sock"], None).unwrap();
        assert_eq!(
            from_arg.expect("config").socket_path,
            PathBuf::from("/tmp/custom-gui.sock")
        );

        let from_eq = client_config_from_args(
            ["--socket=/tmp/eq-gui.sock"],
            Some(OsString::from("/tmp/env-gui.sock")),
        )
        .unwrap();
        assert_eq!(
            from_eq.expect("config").socket_path,
            PathBuf::from("/tmp/eq-gui.sock")
        );

        let from_env = client_config_from_args(
            std::iter::empty::<&str>(),
            Some(OsString::from("/tmp/env.sock")),
        )
        .unwrap();
        assert_eq!(
            from_env.expect("config").socket_path,
            PathBuf::from("/tmp/env.sock")
        );

        assert!(parse_socket_flag(["--socket"]).is_err());
        assert!(parse_socket_flag(["--socket="]).is_err());
        assert_eq!(
            parse_socket_flag(["--", "--socket", "/ignored"]).unwrap(),
            None
        );
    }
}
