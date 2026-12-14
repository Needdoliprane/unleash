// SPDX-License-Identifier: Apache-2.0
//! OPUS-024 : `unleash web serve --auth-mode none` (loopback) remet le jeton de lancement dans un
//! fichier `0600` et ne l'affiche jamais sur `stderr` lorsque ce fichier est demandé.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use unleash_testkit::{OwnedChild, local_test_dir};

#[test]
fn t_opus_024_cli_none_launch_token_file_is_0600_and_never_on_stderr() {
    let dir = local_test_dir("web-cli-launch-token").expect("local temp dir");
    let token_file = dir.path().join("launch-token");

    let bin = env!("CARGO_BIN_EXE_unleash");
    let mut child = OwnedChild::new(
        Command::new(bin)
            .args([
                "--socket",
                dir.path().join("unused.sock").to_str().expect("sock"),
                "web",
                "serve",
                "--listen",
                "127.0.0.1:0",
                "--auth-mode",
                "none",
                "--launch-token-file",
                token_file.to_str().expect("token path"),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn unleash web serve"),
    );
    let mut stderr_pipe = child.stderr.take().expect("stderr pipe");
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    while !token_file.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        token_file.is_file(),
        "le jeton de lancement doit être écrit au démarrage"
    );
    std::thread::sleep(Duration::from_millis(150));
    let mode = std::fs::metadata(&token_file)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "fichier de jeton en 0600");
    let token = std::fs::read_to_string(&token_file)
        .expect("read token")
        .trim()
        .to_owned();
    assert_eq!(token.len(), 43, "256 bits base64url sans padding");

    let _ = child.kill();
    let _ = child.wait();
    drop(child);
    let stderr_str = reader.join().expect("stderr reader");
    assert!(
        stderr_str.contains("0600") && stderr_str.contains("launch-token"),
        "stderr doit confirmer l'écriture 0600 : {stderr_str}"
    );
    assert!(
        !stderr_str.contains(&token),
        "le jeton ne doit jamais figurer sur stderr quand --launch-token-file est fourni"
    );
}
