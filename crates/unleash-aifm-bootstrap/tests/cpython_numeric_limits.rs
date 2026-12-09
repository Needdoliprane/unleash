// SPDX-License-Identifier: Apache-2.0
//! Compare the wire task digest to the AIFM C12 `CPython` encoder.
use unleash_aifm_bootstrap::WorkerReviewTask;
use unleash_protocol::from_json_str_strict;

#[test]
fn cpython_review_digest_includes_adjacent_floats_unicode_and_u64_max()
-> Result<(), Box<dyn std::error::Error>> {
    // Python math.nextafter on either side of powers of ten, including notation thresholds.
    let json = r#"{"agent_role":"reviewer","inputs":["\u0627"],"limits":{"high":18446744073709551615,"rounding":[9.999999999999999e-301,1.0000000000000002e-300,9.999999999999999e-51,1.0000000000000001e-50,9.999999999999999e-16,1.0000000000000003e-15,9.999999999999999e-05,0.00010000000000000002,999999999999999.9,1000000000000000.1,9999999999999998.0,1.0000000000000002e+16,9.999999999999999e+49,1.0000000000000003e+50,9.999999999999999e+299,1.0000000000000002e+300],"zero":-0.0},"objective":"V\u00e9rifier \ud83d\udc69\u200d\ud83d\udcbb","tools":["observe"]}"#;
    let task: WorkerReviewTask = from_json_str_strict(json)?;
    let actual = task.canonical_ascii_bytes()?;
    assert_eq!(std::str::from_utf8(&actual)?, json);
    assert_eq!(
        task.canonical_ascii_digest()?,
        "sha256:9f26b097011102636bcf098b96b17b1a9174a07d039f061bf54a1f733b118ee8"
    );
    Ok(())
}
