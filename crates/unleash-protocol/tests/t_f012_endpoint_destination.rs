// SPDX-License-Identifier: Apache-2.0
//! REQ-MODEL-013 : dérivation syntaxique uniquement, sans DNS ni réseau.
#![expect(
    clippy::unwrap_used,
    reason = "Payloads synthétiques et assertions de contrat"
)]

use serde_json::{Value, json};
use unleash_protocol::{SetProviderProfilePayload, canonical_sha256};

fn wire(endpoint: &str) -> Value {
    json!({"provider_kind":"lmstudio","dialect":{"kind":"openai_chat_completions","version":1},"endpoint":endpoint,"model":"synthetic-endpoint","locality":"local_only","server_management":"user_managed","auth":{"kind":"none"},"limits":{"max_inflight":1,"connect_timeout_ms":2000,"queue_timeout_ms":1000,"load_timeout_ms":180_000,"first_token_timeout_ms":60000,"generation_timeout_ms":60000},"declared_capabilities":["text"],"pricing":{"kind":"none_local"}})
}

fn payload(endpoint: &str) -> SetProviderProfilePayload {
    serde_json::from_value(wire(endpoint)).unwrap()
}

fn payload_remote(endpoint: &str) -> SetProviderProfilePayload {
    let mut w = wire(endpoint);
    if let Some(obj) = w.as_object_mut() {
        obj.insert(String::from("locality"), json!("approved_remote"));
    }
    serde_json::from_value(w).unwrap()
}

#[test]
fn endpoint_destination_default_and_explicit_ports() {
    for (endpoint, is_remote, scheme, host, port) in [
        ("http://127.0.0.1/v1", false, "http", "127.0.0.1", 80),
        ("https://localhost/v1", false, "https", "localhost", 443),
        ("http://127.0.0.1:8080/v1", false, "http", "127.0.0.1", 8080),
        (
            "https://example.invalid:9443/v1",
            true,
            "https",
            "example.invalid",
            9443,
        ),
    ] {
        let p = if is_remote {
            payload_remote(endpoint)
        } else {
            payload(endpoint)
        };
        let derived = p.endpoint_destination().unwrap();
        assert_eq!(
            (derived.scheme(), derived.host(), derived.port()),
            (scheme, host, port)
        );
    }
}

#[test]
fn endpoint_destination_ipv4_and_ipv6_are_literals_not_dns_proof() {
    for (endpoint, host) in [
        ("http://127.0.0.1:8080/v1", "127.0.0.1"),
        ("https://[::1]:9443/v1", "::1"),
    ] {
        let derived = payload(endpoint).endpoint_destination().unwrap();
        assert_eq!(derived.host(), host);
        assert!(derived.is_loopback_literal());
    }
    let local_name = payload("https://localhost/v1")
        .endpoint_destination()
        .unwrap();
    assert!(
        !local_name.is_loopback_literal(),
        "a name is not an observed address"
    );
}

#[test]
fn endpoint_destination_keeps_original_wire_digest_and_path() {
    let original = payload("http://LOCALHOST:80/v1/a%20b");
    let before = canonical_sha256(&original).unwrap();
    let derived = original.endpoint_destination().unwrap();
    assert_eq!(derived.normalized_endpoint(), "http://localhost/v1/a%20b");
    assert_eq!(derived.host(), "localhost");
    assert_eq!(derived.port(), 80);
    assert_eq!(original.endpoint(), "http://LOCALHOST:80/v1/a%20b");
    assert_eq!(canonical_sha256(&original).unwrap(), before);
}

#[test]
fn endpoint_destination_does_not_relax_endpoint_rejections() {
    for endpoint in [
        "http://user:password@localhost/v1",
        "https://localhost/v1?key=value",
        "https://localhost/v1#fragment",
        "ftp://localhost/v1",
        "https://localhost:0/v1",
        "https://169.254.169.254/latest/meta-data",
        "https://169.254.0.1/v1",
        "https://[fe80::1]/v1",
        "https://[::ffff:169.254.169.254]/v1",
        "https://224.0.0.1/v1",
        "https://[ff02::1]/v1",
        "https://255.255.255.255/v1",
        "https://0.0.0.0/v1",
        "https://[::]/v1",
    ] {
        assert!(
            serde_json::from_value::<SetProviderProfilePayload>(wire(endpoint)).is_err(),
            "endpoint interdit accepté : {endpoint}"
        );
    }
}

#[test]
fn sec_p2_3_approved_remote_forbids_imds_link_local_multicast_unspecified() {
    let mut remote_wire = wire("https://api.example.com/v1");
    remote_wire
        .as_object_mut()
        .unwrap()
        .insert(String::from("locality"), json!("approved_remote"));
    assert!(serde_json::from_value::<SetProviderProfilePayload>(remote_wire).is_ok());

    for bad in [
        "https://169.254.169.254/v1",
        "https://[fe80::1]/v1",
        "https://[::ffff:169.254.169.254]/v1",
        "https://224.0.0.1/v1",
        "https://[ff02::1]/v1",
        "https://0.0.0.0/v1",
        "https://[::]/v1",
        "https://255.255.255.255/v1",
    ] {
        let mut bad_wire = wire(bad);
        bad_wire
            .as_object_mut()
            .unwrap()
            .insert(String::from("locality"), json!("approved_remote"));
        assert!(
            serde_json::from_value::<SetProviderProfilePayload>(bad_wire).is_err(),
            "ApprovedRemote ne doit pas accepter {bad}"
        );
    }
}

#[test]
fn ollama_chat_endpoint_uses_only_the_exact_local_origin() {
    for (endpoint, expected) in [
        ("http://127.0.0.1:80/", Some("http://127.0.0.1/api/chat")),
        ("http://[::1]:11434/", Some("http://[::1]:11434/api/chat")),
        (
            "http://127.0.0.1:11434/api/chat",
            Some("http://127.0.0.1:11434/api/chat"),
        ),
        ("http://127.0.0.1:11434/other/api/chat", None),
        ("http://localhost:11434/", None),
        ("https://127.0.0.1:11434/", None),
    ] {
        let destination = payload(endpoint).endpoint_destination().unwrap();
        assert_eq!(destination.ollama_chat_endpoint().as_deref(), expected);
    }
}

#[test]
fn local_only_without_placement_rejects_remote_endpoint() {
    for endpoint in [
        "https://api.openai.com/v1",
        "http://api.openai.com/v1",
        "https://example.invalid:9443/v1",
        "https://10.0.0.5:8443/v1",
        "https://[::ffff:192.0.2.1]/v1",
    ] {
        let raw = json!({
            "provider_kind": "lmstudio",
            "dialect": { "kind": "openai_chat_completions", "version": 1 },
            "endpoint": endpoint,
            "model": "local-test-model",
            "locality": "local_only",
            "server_management": "user_managed",
            "auth": { "kind": "none" },
            "limits": {
                "max_inflight": 1,
                "connect_timeout_ms": 2000,
                "queue_timeout_ms": 1000,
                "load_timeout_ms": 180_000,
                "first_token_timeout_ms": 60000,
                "generation_timeout_ms": 60000
            },
            "declared_capabilities": ["text"],
            "pricing": { "kind": "none_local" }
        });
        assert!(
            serde_json::from_value::<SetProviderProfilePayload>(raw).is_err(),
            "AUD-UNL-008: locality=local_only without placement_class must fail closed for remote endpoint {endpoint}"
        );
    }

    // Valid loopback variants without explicit placement_class continue to succeed
    for loopback in [
        "http://127.0.0.1:11434/v1",
        "http://localhost:8080/v1",
        "https://[::1]:8443/v1",
    ] {
        let mut ok_wire = wire(loopback);
        ok_wire.as_object_mut().unwrap().remove("placement_class");
        assert!(
            serde_json::from_value::<SetProviderProfilePayload>(ok_wire).is_ok(),
            "AUD-UNL-008: loopback {loopback} under local_only must remain allowed"
        );
    }
}
