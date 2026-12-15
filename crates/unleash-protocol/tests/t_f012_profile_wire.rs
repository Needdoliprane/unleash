// SPDX-License-Identifier: Apache-2.0
//! T-F012-011/013/014/018 : configuration wire, sans effet ni preuve d'autorité.
use serde_json::{Value, json};
use unleash_protocol::{SetProviderProfilePayload, from_json_str_strict};

fn remote() -> Value {
    json!({"provider_kind":"openai", "dialect":{"kind":"openai_responses","version":1},
        "endpoint":"https://fixture.invalid/v1/responses", "model":"fixture-model",
        "locality":"approved_remote", "server_management":"user_managed",
        "auth":{"kind":"secret_ref", "secret_ref":"fixture:opaque"},
        "limits":{"max_inflight":1,"connect_timeout_ms":2000,"queue_timeout_ms":10000,
                  "load_timeout_ms":180_000,"first_token_timeout_ms":60000,"generation_timeout_ms":300_000},
        "declared_capabilities":["text","stream"],
        "pricing":{"kind":"catalog", "catalog_id":"fixture-catalog", "catalog_version":"1",
                   "catalog_digest":"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                   "entry_digest":"sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                   "stale_policy":"block"}})
}

fn entry() -> Value {
    json!({"currency":"USD","input_micros_per_million":123,"cached_input_micros_per_million":null,
        "cache_write_micros_per_million":null,"output_micros_per_million":456,
        "observed_at_ms":1,"valid_until_ms":2,"source_url":null})
}

fn set(value: &mut Value, key: &str, replacement: Value) {
    if let Some(object) = value.as_object_mut() {
        object.insert(key.into(), replacement);
    } else {
        assert!(value.is_object(), "fixture object");
    }
}

fn nested(value: &mut Value, parent: &str, key: &str, replacement: Value) {
    if let Some(object) = value.get_mut(parent) {
        set(object, key, replacement);
    } else {
        assert!(value.get(parent).is_some(), "fixture parent");
    }
}

fn decode(value: &Value) -> Result<SetProviderProfilePayload, serde_json::Error> {
    serde_json::from_value(value.clone())
}

#[test]
fn endpoint_normalization_is_an_explicit_copy_and_keeps_original_wire_digest() {
    let mut raw = remote();
    set(
        &mut raw,
        "endpoint",
        json!("https://FIXTURE.invalid:443/a%2Fb/v1/responses"),
    );
    let payload = decode(&raw).unwrap();
    let envelope = unleash_protocol::CommandEnvelope {
        protocol_version: unleash_protocol::ProtocolVersion,
        request_id: unleash_domain::RequestId::from_u128(1),
        command_id: unleash_domain::CommandId::from_u128(2),
        authority_generation: unleash_domain::AuthorityGeneration::from_u128(3),
        actor_ref: None,
        project_id: None,
        aggregate_id: uuid::Uuid::from_u128(4),
        expected_revision: unleash_domain::Revision::INITIAL,
        command_type: "SetProviderProfile".to_owned(),
        payload: raw.as_object().unwrap().clone(),
    };
    let before = unleash_protocol::compute_command_digest_v2(&envelope).unwrap();
    let normalized = payload.with_normalized_endpoint().unwrap();
    assert_eq!(
        normalized.endpoint(),
        "https://fixture.invalid/a%2Fb/v1/responses"
    );
    assert_eq!(
        payload.endpoint(),
        "https://FIXTURE.invalid:443/a%2Fb/v1/responses"
    );
    assert_eq!(serde_json::to_value(&payload).unwrap(), raw);
    assert_eq!(
        unleash_protocol::compute_command_digest_v2(&envelope).unwrap(),
        before
    );
    for forbidden in [
        "http://remote.invalid/v1",
        "https://name:synthetic@fixture.invalid/v1",
        "https://fixture.invalid/v1?secret=synthetic",
    ] {
        set(&mut raw, "endpoint", json!(forbidden));
        assert!(decode(&raw).is_err());
    }
}

#[test]
fn exact_remote_local_and_pricing_sources_round_trip() {
    let r = remote();
    assert_eq!(serde_json::to_value(decode(&r).unwrap()).unwrap(), r);
    let mut local = remote();
    set(&mut local, "provider_kind", json!("ollama"));
    set(
        &mut local,
        "dialect",
        json!({"kind":"ollama_chat","version":1}),
    );
    set(
        &mut local,
        "endpoint",
        json!("http://127.0.0.1:11434/api/chat"),
    );
    set(&mut local, "locality", json!("local_only"));
    set(&mut local, "auth", json!({"kind":"none"}));
    set(&mut local, "pricing", json!({"kind":"none_local"}));
    assert_eq!(
        serde_json::to_value(decode(&local).unwrap()).unwrap(),
        local
    );
    set(&mut local, "endpoint", json!("http://[::1]:11434/api/chat"));
    assert!(decode(&local).is_ok());
    for kind in ["user_import", "user_declared"] {
        let mut value = remote();
        set(
            &mut value,
            "pricing",
            json!({"kind":kind,"entry":entry(),"stale_policy":"warn"}),
        );
        assert_eq!(
            serde_json::to_value(decode(&value).unwrap()).unwrap(),
            value
        );
    }
}

#[test]
fn rejects_extra_fields_origin_secrets_and_bad_unions() {
    for field in [
        "profile_id",
        "profile_version",
        "actor",
        "principal_id",
        "scope",
        "state",
        "phase",
        "receipt_id",
        "profile_digest",
        "placement_observed",
        "unknown",
    ] {
        let mut value = remote();
        set(&mut value, field, json!("forged"));
        assert!(decode(&value).is_err(), "{field}");
    }
    for (parent, field) in [
        ("auth", "token"),
        ("auth", "value"),
        ("dialect", "endpoint"),
        ("limits", "authority"),
        ("pricing", "trusted"),
    ] {
        let mut value = remote();
        nested(&mut value, parent, field, json!("forged"));
        assert!(decode(&value).is_err(), "{parent}.{field}");
    }
    for bad in [
        json!({"kind":"none","secret_ref":"fixture:opaque"}),
        json!({"kind":"secret_ref","secret_ref":""}),
        json!({"kind":"bearer","secret":"fixture"}),
        json!({"kind":"other"}),
    ] {
        let mut value = remote();
        set(&mut value, "auth", bad);
        assert!(decode(&value).is_err());
    }
    let duplicate = remote().to_string().replace(
        "\"provider_kind\":\"openai\"",
        "\"provider_kind\":\"openai\",\"provider_kind\":\"ollama\"",
    );
    assert!(from_json_str_strict::<SetProviderProfilePayload>(&duplicate).is_err());
}

#[test]
fn rejects_invalid_pairs_endpoints_and_inexact_integers() {
    for (field, bad) in [
        ("provider_kind", json!("other")),
        ("endpoint", json!("https://user:pass@fixture.invalid/v1")),
        ("endpoint", json!("https://fixture.invalid/v1?token=secret")),
        ("endpoint", json!("file:///tmp/model")),
        ("model", json!("  ")),
    ] {
        let mut value = remote();
        set(&mut value, field, bad);
        assert!(decode(&value).is_err(), "{field}");
    }
    let mut value = remote();
    nested(&mut value, "dialect", "kind", json!("anthropic_messages"));
    assert!(decode(&value).is_err());
    for bad in [0_u64, 9_007_199_254_740_992] {
        let mut value = remote();
        nested(&mut value, "dialect", "version", json!(bad));
        assert!(decode(&value).is_err());
        let mut value = remote();
        nested(&mut value, "limits", "max_inflight", json!(bad));
        assert!(decode(&value).is_err());
    }
    let mut value = remote();
    set(
        &mut value,
        "pricing",
        json!({"kind":"user_declared","entry":{"currency":"USD","input_micros_per_million":9_007_199_254_740_992_u64,"cached_input_micros_per_million":null,"cache_write_micros_per_million":null,"output_micros_per_million":1,"observed_at_ms":1,"valid_until_ms":2,"source_url":null},"stale_policy":"block"}),
    );
    assert!(decode(&value).is_err());
}

#[test]
fn endpoint_accepts_valid_percent_encoding_and_rejects_malformed_escapes() {
    let mut value = remote();
    set(
        &mut value,
        "endpoint",
        json!("https://fixture.invalid/route%20part"),
    );
    assert!(decode(&value).is_ok());
    for path in ["/route%", "/route%2", "/route%zz"] {
        set(
            &mut value,
            "endpoint",
            json!(format!("https://fixture.invalid{path}")),
        );
        assert!(decode(&value).is_err(), "{path}");
    }
}

#[test]
fn all_supported_dialect_pairs_are_distinct_and_exact() {
    for (provider, dialect) in [
        ("openai", "openai_responses"),
        ("anthropic", "anthropic_messages"),
        ("lmstudio", "openai_chat_completions"),
        ("ollama", "ollama_chat"),
        ("llama_cpp", "openai_chat_completions"),
        ("openai_compatible", "openai_chat_completions"),
        ("openai_compatible", "openai_responses"),
    ] {
        let mut value = remote();
        set(&mut value, "provider_kind", json!(provider));
        nested(&mut value, "dialect", "kind", json!(dialect));
        assert!(decode(&value).is_ok(), "{provider}/{dialect}");
    }
}

#[test]
fn inline_tiers_are_rejected_and_unknown_rates_remain_null() {
    let mut value = remote();
    let mut price = entry();
    set(&mut price, "tiers", json!([{"threshold":1,"price":2}]));
    set(
        &mut value,
        "pricing",
        json!({"kind":"user_import","entry":price,"stale_policy":"block"}),
    );
    assert!(decode(&value).is_err());
    let mut unknown = entry();
    set(&mut unknown, "input_micros_per_million", Value::Null);
    set(
        &mut value,
        "pricing",
        json!({"kind":"user_declared","entry":unknown,"stale_policy":"block"}),
    );
    assert_eq!(
        serde_json::to_value(decode(&value).unwrap()).unwrap(),
        value
    );
}

#[test]
fn exact_integer_range_applies_to_each_wire_number() {
    const MAX: u64 = 9_007_199_254_740_991;
    for field in [
        "max_inflight",
        "connect_timeout_ms",
        "queue_timeout_ms",
        "load_timeout_ms",
        "first_token_timeout_ms",
        "generation_timeout_ms",
    ] {
        let mut value = remote();
        nested(&mut value, "limits", field, json!(MAX));
        assert!(decode(&value).is_ok(), "{field} maximum");
        nested(&mut value, "limits", field, json!(MAX + 1));
        assert!(decode(&value).is_err(), "{field} overflow");
    }
    for field in [
        "input_micros_per_million",
        "cached_input_micros_per_million",
        "cache_write_micros_per_million",
        "output_micros_per_million",
    ] {
        let mut price = entry();
        set(&mut price, field, json!(MAX));
        let mut value = remote();
        set(
            &mut value,
            "pricing",
            json!({"kind":"user_import","entry":price,"stale_policy":"block"}),
        );
        assert!(decode(&value).is_ok(), "{field} maximum");
        let mut price = entry();
        set(&mut price, field, json!(MAX + 1));
        set(
            &mut value,
            "pricing",
            json!({"kind":"user_import","entry":price,"stale_policy":"block"}),
        );
        assert!(decode(&value).is_err(), "{field} overflow");
    }
}

#[test]
fn unencrypted_remote_and_local_price_on_native_cloud_are_refused() {
    let mut value = remote();
    set(
        &mut value,
        "endpoint",
        json!("http://fixture.invalid/v1/responses"),
    );
    assert!(decode(&value).is_err());
    let mut value = remote();
    set(&mut value, "pricing", json!({"kind":"none_local"}));
    assert!(decode(&value).is_err());
}

#[test]
fn catalog_digest_object_rejects_unrecognized_fields() {
    let mut value = remote();
    nested(
        &mut value,
        "pricing",
        "catalog_digest",
        json!({
            "algorithm":"sha256", "hex":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "trusted":true
        }),
    );
    assert!(decode(&value).is_err());
}

#[test]
fn entry_digest_object_rejects_unrecognized_fields() {
    let mut value = remote();
    nested(
        &mut value,
        "pricing",
        "entry_digest",
        json!({
            "algorithm":"sha256", "hex":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "principal_id":"forged"
        }),
    );
    assert!(decode(&value).is_err());
}

#[test]
fn digest_string_and_closed_object_forms_are_accepted() {
    for field in ["catalog_digest", "entry_digest"] {
        for digest in [
            json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            json!("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            json!({"algorithm":"sha256", "hex":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}),
        ] {
            let mut value = remote();
            nested(&mut value, "pricing", field, digest);
            let decoded = decode(&value).unwrap();
            let normalized = serde_json::to_value(decoded).unwrap();
            assert_eq!(
                normalized.get("pricing").and_then(|p| p.get(field)),
                Some(&json!(
                    "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                ))
            );
        }
    }
}

#[test]
fn digest_rejects_bad_algorithm_missing_or_invalid_hex() {
    for field in ["catalog_digest", "entry_digest"] {
        for digest in [
            json!({"algorithm":"sha512", "hex":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}),
            json!({"algorithm":"sha256"}),
            json!({"algorithm":"sha256", "hex":"invalid"}),
            json!({"algorithm":"sha256", "hex":"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}),
        ] {
            let mut value = remote();
            nested(&mut value, "pricing", field, digest);
            assert!(decode(&value).is_err(), "{field}");
        }
    }
}

#[test]
fn opus_191_cloud_provider_cannot_declare_self_hosted_private() {
    for (kind, dialect) in [
        ("openai", "openai_responses"),
        ("anthropic", "anthropic_messages"),
        ("google_gemini", "google_gemini_native"),
        ("google_vertex", "google_gemini_native"),
        ("openrouter", "openai_chat_completions"),
        ("mistral", "openai_chat_completions"),
    ] {
        let mut raw = remote();
        set(&mut raw, "provider_kind", json!(kind));
        nested(&mut raw, "dialect", "kind", json!(dialect));
        set(&mut raw, "placement_class", json!("self_hosted_private"));
        assert!(
            decode(&raw).is_err(),
            "{kind} ne peut pas se déclarer self_hosted_private"
        );
        set(&mut raw, "placement_class", json!("external_cloud"));
        assert!(decode(&raw).is_ok(), "{kind} reste admis en external_cloud");
    }
    let mut raw = remote();
    set(&mut raw, "provider_kind", json!("vllm"));
    nested(
        &mut raw,
        "dialect",
        "kind",
        json!("openai_chat_completions"),
    );
    set(&mut raw, "placement_class", json!("self_hosted_private"));
    assert!(
        decode(&raw).is_ok(),
        "un fournisseur auto-hébergeable garde l'étiquette"
    );
}
