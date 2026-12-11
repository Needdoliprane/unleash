// SPDX-License-Identifier: Apache-2.0
//! Audit W3B / SEC-001 : adaptateur natif OS Keyring (`OsNativeKeyring`), exécution via stdin
//! sans fuite d'argument CLI (`argv`), `Debug` sans fuite et tests multiplateformes injectables.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]

use secrecy::ExposeSecret as _;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use unleash_domain::SecretRef;
use unleash_platform::keyring::{
    KeyringBackendKind, KeyringCommandOutput, KeyringCommandRunner, KeyringError, KeyringPort,
    OsNativeKeyring, SecretStatus, SecretString,
};
use zeroize::Zeroizing;

#[derive(Debug, Clone)]
struct RecordedCall {
    program: String,
    args: Vec<String>,
    stdin_text: String,
    env: BTreeMap<String, String>,
}

struct MockOsKeyringRunner {
    calls: Mutex<Vec<RecordedCall>>,
    entries: Mutex<BTreeMap<String, Vec<u8>>>,
    locked: Mutex<bool>,
    access_denied: Mutex<bool>,
    unavailable: Mutex<bool>,
    emit_binary_fail: Mutex<bool>,
    fail_u_when_exists: Mutex<bool>,
    fail_next_add_as_duplicate: Mutex<bool>,
}

impl MockOsKeyringRunner {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            entries: Mutex::new(BTreeMap::new()),
            locked: Mutex::new(false),
            access_denied: Mutex::new(false),
            unavailable: Mutex::new(false),
            emit_binary_fail: Mutex::new(false),
            fail_u_when_exists: Mutex::new(false),
            fail_next_add_as_duplicate: Mutex::new(false),
        }
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().unwrap().clone()
    }

    fn set_locked(&self, locked: bool) {
        *self.locked.lock().unwrap() = locked;
    }

    fn set_access_denied(&self, denied: bool) {
        *self.access_denied.lock().unwrap() = denied;
    }

    fn set_fail_u_when_exists(&self, fail: bool) {
        *self.fail_u_when_exists.lock().unwrap() = fail;
    }

    fn set_fail_next_add_as_duplicate(&self, fail: bool) {
        *self.fail_next_add_as_duplicate.lock().unwrap() = fail;
    }
}

fn decode_hex(hex_str: &str) -> Vec<u8> {
    let bytes = hex_str.as_bytes();
    assert!(bytes.len().is_multiple_of(2), "even hex length expected");
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = char::from(pair[0]).to_digit(16).expect("valid hex digit");
        let lo = char::from(pair[1]).to_digit(16).expect("valid hex digit");
        out.push(u8::try_from((hi << 4) | lo).expect("byte fits"));
    }
    out
}

fn parse_flag_value(tokens: &[&str], flag: &str) -> Option<String> {
    tokens
        .windows(2)
        .find(|pair| pair[0] == flag)
        .map(|pair| pair[1].to_owned())
}

fn parse_attr_value(args: &[String], key: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == key)
        .map(|pair| pair[1].clone())
}

impl KeyringCommandRunner for MockOsKeyringRunner {
    fn run_command(
        &self,
        program: &str,
        args: &[&str],
        stdin_bytes: Option<&[u8]>,
        required_env: &[(&str, &str)],
    ) -> Result<KeyringCommandOutput, std::io::Error> {
        let stdin_text =
            stdin_bytes.map_or_else(String::new, |b| String::from_utf8_lossy(b).into_owned());
        let owned_args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let env_map: BTreeMap<String, String> = required_env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        self.calls.lock().unwrap().push(RecordedCall {
            program: program.to_owned(),
            args: owned_args.clone(),
            stdin_text: stdin_text.clone(),
            env: env_map,
        });

        if *self.emit_binary_fail.lock().unwrap() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "binary not installed",
            ));
        }
        if *self.unavailable.lock().unwrap() {
            return Ok(KeyringCommandOutput {
                exit_code: Some(1),
                stdout: Zeroizing::new(Vec::new()),
                stderr: b"Cannot autolaunch D-Bus without X11 $DISPLAY".to_vec(),
            });
        }
        if *self.access_denied.lock().unwrap() {
            return Ok(KeyringCommandOutput {
                exit_code: Some(1),
                stdout: Zeroizing::new(Vec::new()),
                stderr: b"errSecDenied: access denied to item".to_vec(),
            });
        }
        if *self.locked.lock().unwrap() {
            let code = if program == "/usr/bin/security" {
                36
            } else {
                1
            };
            return Ok(KeyringCommandOutput {
                exit_code: Some(code),
                stdout: Zeroizing::new(Vec::new()),
                stderr: b"The specified keychain is locked (User interaction is not allowed)."
                    .to_vec(),
            });
        }

        if program == "/usr/bin/security" {
            let tokens: Vec<&str> = stdin_text.split_whitespace().collect();
            let subcmd = tokens.first().copied().unwrap_or("");
            let service = parse_flag_value(&tokens, "-s").unwrap_or_default();
            let account = parse_flag_value(&tokens, "-a").unwrap_or_default();
            let composite = format!("{service}::{account}");
            match subcmd {
                "add-generic-password" => {
                    let hex_pw = parse_flag_value(&tokens, "-X").expect("macos must use -X hex");
                    let raw = decode_hex(&hex_pw);
                    assert!(
                        raw.starts_with(b"ovpt-b64v1:"),
                        "macOS Keychain payload must use pure-ASCII ovpt-b64v1: prefix"
                    );
                    assert!(
                        raw.iter().all(|b| (0x21..=0x7e).contains(b)),
                        "macOS Keychain payload must stay single-line printable ASCII to prevent Apple security -w hex mode"
                    );
                    let mut entries = self.entries.lock().unwrap();
                    let mut once_dup = self.fail_next_add_as_duplicate.lock().unwrap();
                    if *once_dup
                        || (*self.fail_u_when_exists.lock().unwrap()
                            && entries.contains_key(&composite))
                    {
                        *once_dup = false;
                        return Ok(KeyringCommandOutput {
                            exit_code: Some(45),
                            stdout: Zeroizing::new(Vec::new()),
                            stderr: b"security: SecKeychainItemSetAccess: User canceled the operation.\nadd-generic-password: returned -25299\n".to_vec(),
                        });
                    }
                    entries.insert(composite, raw);
                    Ok(KeyringCommandOutput {
                        exit_code: Some(0),
                        stdout: Zeroizing::new(Vec::new()),
                        stderr: Vec::new(),
                    })
                }
                "find-generic-password" => {
                    let want_pw = tokens.contains(&"-w");
                    let guard = self.entries.lock().unwrap();
                    if let Some(raw_val) = guard.get(&composite) {
                        let out = if want_pw {
                            // Fidèle à `/usr/bin/security find-generic-password -w` : si des sauts de ligne,
                            // caractères de contrôle ou octets non-ASCII sont stockés, `security` bascule en hex brut.
                            let triggers_apple_hex =
                                raw_val.iter().any(|&b| !(0x20..=0x7e).contains(&b));
                            if triggers_apple_hex {
                                let mut hex_out = String::with_capacity(raw_val.len() * 2 + 1);
                                for &b in raw_val {
                                    use std::fmt::Write as _;
                                    let _ = write!(&mut hex_out, "{b:02x}");
                                }
                                hex_out.push('\n');
                                hex_out.into_bytes()
                            } else {
                                let mut ascii_out = raw_val.clone();
                                ascii_out.push(b'\n');
                                ascii_out
                            }
                        } else {
                            format!("class: \"genp\"\n\"acct\"<blob>=\"{account}\"\n").into_bytes()
                        };
                        Ok(KeyringCommandOutput {
                            exit_code: Some(0),
                            stdout: Zeroizing::new(out),
                            stderr: Vec::new(),
                        })
                    } else {
                        Ok(KeyringCommandOutput {
                            exit_code: Some(44),
                            stdout: Zeroizing::new(Vec::new()),
                            stderr: b"security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.".to_vec(),
                        })
                    }
                }
                "delete-generic-password" => {
                    let removed = self.entries.lock().unwrap().remove(&composite);
                    if removed.is_some() {
                        Ok(KeyringCommandOutput {
                            exit_code: Some(0),
                            stdout: Zeroizing::new(Vec::new()),
                            stderr: Vec::new(),
                        })
                    } else {
                        Ok(KeyringCommandOutput {
                            exit_code: Some(44),
                            stdout: Zeroizing::new(Vec::new()),
                            stderr:
                                b"security: The specified item could not be found in the keychain."
                                    .to_vec(),
                        })
                    }
                }
                _ => Ok(KeyringCommandOutput {
                    exit_code: Some(2),
                    stdout: Zeroizing::new(Vec::new()),
                    stderr: b"unknown security command".to_vec(),
                }),
            }
        } else if program == "/usr/bin/secret-tool" || program == "/bin/secret-tool" {
            let subcmd = owned_args.first().map_or("", String::as_str);
            let service = parse_attr_value(&owned_args, "service").unwrap_or_default();
            let account = parse_attr_value(&owned_args, "account").unwrap_or_default();
            let composite = format!("{service}::{account}");
            match subcmd {
                "store" => {
                    self.entries
                        .lock()
                        .unwrap()
                        .insert(composite, stdin_text.into_bytes());
                    Ok(KeyringCommandOutput {
                        exit_code: Some(0),
                        stdout: Zeroizing::new(Vec::new()),
                        stderr: Vec::new(),
                    })
                }
                "lookup" => {
                    if let Some(mut val) = self.entries.lock().unwrap().get(&composite).cloned() {
                        val.push(b'\n');
                        Ok(KeyringCommandOutput {
                            exit_code: Some(0),
                            stdout: Zeroizing::new(val),
                            stderr: Vec::new(),
                        })
                    } else {
                        Ok(KeyringCommandOutput {
                            exit_code: Some(1),
                            stdout: Zeroizing::new(Vec::new()),
                            stderr: Vec::new(),
                        })
                    }
                }
                "search" => {
                    if self.entries.lock().unwrap().contains_key(&composite) {
                        Ok(KeyringCommandOutput {
                            exit_code: Some(0),
                            stdout: Zeroizing::new(
                                format!("[/org/freedesktop/secrets/item/1]\nattribute.account = {account}\n")
                                    .into_bytes(),
                            ),
                            stderr: Vec::new(),
                        })
                    } else {
                        Ok(KeyringCommandOutput {
                            exit_code: Some(1),
                            stdout: Zeroizing::new(Vec::new()),
                            stderr: Vec::new(),
                        })
                    }
                }
                "clear" => {
                    self.entries.lock().unwrap().remove(&composite);
                    Ok(KeyringCommandOutput {
                        exit_code: Some(0),
                        stdout: Zeroizing::new(Vec::new()),
                        stderr: Vec::new(),
                    })
                }
                _ => Ok(KeyringCommandOutput {
                    exit_code: Some(2),
                    stdout: Zeroizing::new(Vec::new()),
                    stderr: b"unknown secret-tool subcommand".to_vec(),
                }),
            }
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "unexpected binary",
            ))
        }
    }
}

#[test]
fn t_audit_w3b_macos_security_uses_interactive_stdin_zero_argv_secrets_and_roundtrips() {
    const CANARY: &str = "sk-CANARY-MACOS-STDIN \"with quotes\" & newline\npart2";
    let runner = Arc::new(MockOsKeyringRunner::new());
    let keyring = OsNativeKeyring::for_macos_with_runner(Arc::clone(&runner) as Arc<_>);
    assert_eq!(keyring.backend_kind(), KeyringBackendKind::MacosKeychain);

    let sref = SecretRef::new("guard/hmac-key-01").unwrap();
    assert_eq!(keyring.status(&sref).unwrap(), SecretStatus::Missing);
    assert!(matches!(keyring.load(&sref), Err(KeyringError::NotFound)));

    keyring
        .store(&sref, SecretString::from(CANARY.to_owned()))
        .expect("store succeeds");
    assert_eq!(keyring.status(&sref).unwrap(), SecretStatus::Present);

    let loaded = keyring.load(&sref).expect("load succeeds");
    assert_eq!(loaded.expose_secret(), CANARY);

    let dbg = format!("{keyring:?}");
    assert!(!dbg.contains(CANARY));
    assert!(!dbg.contains("guard/hmac-key-01"));

    // Locked / access denied states never expose secret
    runner.set_locked(true);
    assert_eq!(keyring.status(&sref).unwrap(), SecretStatus::Locked);
    let locked_err = keyring.load(&sref).unwrap_err();
    assert!(matches!(locked_err, KeyringError::Locked));
    assert!(!locked_err.to_string().contains(CANARY));
    runner.set_locked(false);

    runner.set_access_denied(true);
    let denied_err = keyring.load(&sref).unwrap_err();
    assert!(matches!(denied_err, KeyringError::AccessDenied { .. }));
    assert!(!denied_err.to_string().contains(CANARY));
    runner.set_access_denied(false);

    keyring.delete(&sref).expect("delete succeeds");
    assert_eq!(keyring.status(&sref).unwrap(), SecretStatus::Missing);
    assert!(matches!(keyring.delete(&sref), Err(KeyringError::NotFound)));

    // Verify EVERY OS invocation used `security -i` and ZERO args carried secret bytes
    let calls = runner.calls();
    assert!(!calls.is_empty());
    for call in &calls {
        assert_eq!(call.program, "/usr/bin/security");
        assert_eq!(call.args, vec!["-i"]);
        assert!(!call.args.iter().any(|a| a.contains(CANARY)));
    }
    // Status query MUST NOT request `-w` or `-g`
    assert!(calls.iter().any(|c| {
        c.stdin_text.starts_with("find-generic-password")
            && !c.stdin_text.contains(" -w")
            && !c.stdin_text.contains(" -g")
    }));

    // Roundtrip tricky payloads that trigger macOS `/usr/bin/security -w` hex output:
    // multiline, non-ASCII UTF-8, and hex-shaped HMAC keys must all survive lossless.
    for (idx, tricky) in [
        "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG\n-----END PRIVATE KEY-----",
        "clé-secrète-éàü-🔑-passphrase",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    ]
    .iter()
    .enumerate()
    {
        let ref_item = SecretRef::new(format!("guard/tricky-{idx}")).unwrap();
        keyring
            .store(&ref_item, SecretString::from((*tricky).to_owned()))
            .expect("store tricky payload");
        let back = keyring.load(&ref_item).expect("load tricky payload");
        assert_eq!(back.expose_secret(), *tricky);
        keyring.delete(&ref_item).unwrap();
    }
}

#[test]
fn t_audit_w3b_linux_secret_tool_stdin_dbus_required_and_roundtrip() {
    const CANARY: &str = "sk-CANARY-LINUX-STDIN-998877";
    let runner = Arc::new(MockOsKeyringRunner::new());
    let keyring = OsNativeKeyring::for_linux_with_runner(
        "unix:path=/run/user/1000/bus",
        Arc::clone(&runner) as Arc<_>,
    );
    assert_eq!(
        keyring.backend_kind(),
        KeyringBackendKind::LinuxSecretService
    );

    let sref = SecretRef::new("provider/openai-api-key").unwrap();
    assert_eq!(keyring.status(&sref).unwrap(), SecretStatus::Missing);

    keyring
        .store(&sref, SecretString::from(CANARY.to_owned()))
        .expect("store succeeds");
    assert_eq!(keyring.status(&sref).unwrap(), SecretStatus::Present);
    assert_eq!(keyring.load(&sref).unwrap().expose_secret(), CANARY);

    for call in runner.calls() {
        assert!(
            call.program == "/usr/bin/secret-tool" || call.program == "/bin/secret-tool",
            "binaire secret-tool non absolu : {}",
            call.program
        );
        assert!(!call.args.iter().any(|a| a.contains(CANARY)));
        assert_eq!(
            call.env.get("DBUS_SESSION_BUS_ADDRESS").map(String::as_str),
            Some("unix:path=/run/user/1000/bus")
        );
    }

    keyring.delete(&sref).expect("delete succeeds");
    assert_eq!(keyring.status(&sref).unwrap(), SecretStatus::Missing);
    assert!(matches!(keyring.delete(&sref), Err(KeyringError::NotFound)));

    // Missing D-Bus address fails closed before running any external process
    let runner_no_dbus = Arc::new(MockOsKeyringRunner::new());
    let no_dbus_keyring =
        OsNativeKeyring::for_linux_with_runner("   ", Arc::clone(&runner_no_dbus) as Arc<_>);
    assert!(matches!(
        no_dbus_keyring.store(&sref, SecretString::from(CANARY.to_owned())),
        Err(KeyringError::Unavailable { .. })
    ));
    assert!(runner_no_dbus.calls().is_empty());
}

#[test]
fn t_audit_w3b_rejects_control_chars_in_secret_ref_for_native_keyring() {
    let runner = Arc::new(MockOsKeyringRunner::new());
    let mac = OsNativeKeyring::for_macos_with_runner(Arc::clone(&runner) as Arc<_>);
    for bad_ref in [
        "bad\ninjection",
        "-leading-dash-flag",
        "quote\"escape",
        "space inside",
        "non_ascii_é",
    ] {
        let bad = SecretRef::new(bad_ref).unwrap();
        assert!(
            matches!(
                mac.store(&bad, SecretString::from("val".to_owned())),
                Err(KeyringError::InvalidReference(_))
            ),
            "expected InvalidReference for '{bad_ref}'"
        );
    }
    assert!(runner.calls().is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn t_audit_w3b_detect_default_on_headless_linux_fails_closed_without_dbus() {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS")
        .as_deref()
        .is_none_or(std::ffi::OsStr::is_empty)
    {
        let detected = OsNativeKeyring::detect_default();
        assert_eq!(detected.backend_kind(), KeyringBackendKind::Unavailable);
        let sref = SecretRef::new("sec-headless").unwrap();
        let err = detected
            .store(&sref, SecretString::from("canary".to_owned()))
            .unwrap_err();
        assert!(matches!(err, KeyringError::Unavailable { .. }));
        let msg = err.to_string();
        assert!(msg.contains("indisponible") || msg.contains("EXT-DIST"));
        assert!(!msg.contains("canary"));
    }
}

#[test]
fn t_aud_unl_015_macos_store_strips_security_default_acl_and_pins_current_exe() {
    let runner = Arc::new(MockOsKeyringRunner::new());
    let keyring = OsNativeKeyring::for_macos_with_runner(Arc::clone(&runner) as Arc<_>);
    let sref = SecretRef::new("sec-aud-unl-015-acl").unwrap();
    keyring
        .store(&sref, SecretString::from("canary-aud-015-value".to_owned()))
        .expect("macos store succeeds with mock runner");

    let calls = runner.calls.lock().unwrap();
    let store_call = calls
        .iter()
        .find(|c| c.stdin_text.starts_with("add-generic-password "))
        .expect("add-generic-password script recorded");
    assert!(
        store_call.stdin_text.contains(r#"-T """#),
        "must pass -T \"\" to strip /usr/bin/security default ACL: {}",
        store_call.stdin_text
    );
    let current_exe = std::env::current_exe().unwrap().canonicalize().unwrap();
    let expected_exe_flag = format!("-T \"{}\"", current_exe.display());
    assert!(
        store_call.stdin_text.contains(&expected_exe_flag),
        "must pin current_exe via {expected_exe_flag}: {}",
        store_call.stdin_text
    );
    assert!(
        !store_call.stdin_text.contains(" -A "),
        "must never allow arbitrary apps via -A"
    );
}

#[test]
fn t_aud_unl_015_macos_store_rotates_existing_item_on_err_sec_duplicate() {
    let runner = Arc::new(MockOsKeyringRunner::new());
    runner.set_fail_u_when_exists(true);
    let keyring = OsNativeKeyring::for_macos_with_runner(Arc::clone(&runner) as Arc<_>);
    let sref = SecretRef::new("sec-aud-unl-015-rotate").unwrap();

    keyring
        .store(&sref, SecretString::from("first-secret-v1".to_owned()))
        .expect("initial hardened macOS store succeeds");
    // Simulate concurrent insert / -25299 race on add-generic-password -U:
    runner.set_fail_next_add_as_duplicate(true);
    keyring
        .store(&sref, SecretString::from("rotated-secret-v2".to_owned()))
        .expect("second store must rotate cleanly by deleting and recreating ACL-hardened item");

    let loaded = keyring.load(&sref).expect("load rotated secret");
    assert_eq!(loaded.expose_secret(), "rotated-secret-v2");

    let calls = runner.calls();
    assert!(
        calls
            .iter()
            .any(|c| c.stdin_text.starts_with("delete-generic-password ")),
        "rotation on -25299 must delete existing item before recreating"
    );
    let add_calls: Vec<_> = calls
        .iter()
        .filter(|c| c.stdin_text.starts_with("add-generic-password "))
        .collect();
    assert!(add_calls.len() >= 2);
    for call in add_calls {
        assert!(call.stdin_text.contains(r#"-T """#));
    }
}
