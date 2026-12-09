// SPDX-License-Identifier: Apache-2.0
//! T-F005-003 / AC-F005-003 / REQ-WF-003 — gardes à trois valeurs et types stricts.

#![expect(
    clippy::expect_used,
    reason = "Les entrées des gardes sont des valeurs de fixture"
)]

use serde_json::{Value, json};
use unleash_harness::ast::{Guard, GuardOp};
use unleash_harness::engine::guard::{
    GuardTruth::{self, False, True, Unknown},
    GuardTypeError, ProjectionRead, evaluate_guard,
};
use unleash_harness::values::{ProjectionPath, SafeInteger, Scalar};

fn path(raw: &str) -> ProjectionPath {
    raw.parse().expect("pointeur de projection de fixture")
}

fn exists(raw: &str) -> Guard {
    Guard::Exists { path: path(raw) }
}

fn integer(value: i64) -> SafeInteger {
    SafeInteger::try_from(value).expect("entier sûr de fixture")
}

fn evaluate_present(guard: &Guard, value: &Value) -> Result<GuardTruth, GuardTypeError> {
    evaluate_guard(guard, &|_: &ProjectionPath| ProjectionRead::Present(value))
}

#[test]
fn t_f005_003_distinguishes_present_null_confirmed_absence_and_unknown() {
    let null = Value::Null;
    let payload = json!({"verified": false});
    let read = |path: &ProjectionPath| match path.as_str() {
        "/facts/null" => ProjectionRead::Present(&null),
        "/facts/payload" => ProjectionRead::Present(&payload),
        "/facts/absent" => ProjectionRead::Absent,
        _ => ProjectionRead::Unknown,
    };
    for (raw, existence, comparison) in [
        ("/facts/null", True, True),
        ("/facts/absent", False, Unknown),
        ("/facts/masked", Unknown, Unknown),
    ] {
        assert_eq!(
            evaluate_guard(&exists(raw), &read),
            Ok(existence),
            "exists {raw}"
        );
        let guard = Guard::Eq {
            path: path(raw),
            value: Scalar::Null,
        };
        assert_eq!(
            evaluate_guard(&guard, &read),
            Ok(comparison),
            "eq null à {raw}"
        );
    }
    assert_eq!(evaluate_guard(&exists("/facts/payload"), &read), Ok(True));
}

fn truth_leaf(truth: GuardTruth) -> Guard {
    exists(match truth {
        True => "/facts/observed",
        False => "/facts/absent",
        Unknown => "/facts/unobserved",
    })
}

#[test]
fn t_f005_003_preserves_three_value_truth_tables() {
    let observed = json!(false);
    let read = |path: &ProjectionPath| match path.as_str() {
        "/facts/observed" => ProjectionRead::Present(&observed),
        "/facts/absent" => ProjectionRead::Absent,
        _ => ProjectionRead::Unknown,
    };
    for (left, right, all, any) in [
        (True, True, True, True),
        (True, False, False, True),
        (True, Unknown, Unknown, True),
        (False, True, False, True),
        (False, False, False, False),
        (False, Unknown, False, Unknown),
        (Unknown, True, Unknown, True),
        (Unknown, False, False, Unknown),
        (Unknown, Unknown, Unknown, Unknown),
    ] {
        let terms = vec![truth_leaf(left), truth_leaf(right)];
        let conjunction = Guard::All {
            terms: terms.clone(),
        };
        assert_eq!(
            evaluate_guard(&conjunction, &read),
            Ok(all),
            "all({left:?}, {right:?})"
        );
        assert_eq!(
            evaluate_guard(&Guard::Any { terms }, &read),
            Ok(any),
            "any({left:?}, {right:?})"
        );
    }
    for (truth, negated) in [(True, False), (False, True), (Unknown, Unknown)] {
        let guard = Guard::Not {
            term: Box::new(truth_leaf(truth)),
        };
        assert_eq!(evaluate_guard(&guard, &read), Ok(negated), "not({truth:?})");
    }
}

#[test]
fn t_f005_003_compares_scalars_and_homogeneous_membership() {
    let path = path("/facts/value");
    let text = Guard::Eq {
        path: path.clone(),
        value: Scalar::Text("7".parse().expect("texte de fixture")),
    };
    let different = Guard::Ne {
        path: path.clone(),
        value: Scalar::Bool(false),
    };
    let member = Guard::In {
        path,
        values: vec![Scalar::Integer(integer(1)), Scalar::Integer(integer(7))],
    };
    for (guard, value, expected) in [
        (&text, json!("7"), True),
        (&text, json!("8"), False),
        (&different, json!(true), True),
        (&different, json!(false), False),
        (&member, json!(7), True),
        (&member, json!(8), False),
    ] {
        assert_eq!(
            evaluate_present(guard, &value),
            Ok(expected),
            "{:?} avec {value}",
            guard.op()
        );
    }
}

#[test]
fn t_f005_003_compares_safe_integers_at_the_order_boundary() {
    let path = path("/facts/count");
    let value = integer(7);
    let lt = Guard::Lt {
        path: path.clone(),
        value,
    };
    let lte = Guard::Lte {
        path: path.clone(),
        value,
    };
    let gt = Guard::Gt {
        path: path.clone(),
        value,
    };
    let gte = Guard::Gte { path, value };
    for (guard, below, equal, above) in [
        (lt, True, False, False),
        (lte, True, True, False),
        (gt, False, False, True),
        (gte, False, True, True),
    ] {
        for (count, expected) in [(6, below), (7, equal), (8, above)] {
            assert_eq!(
                evaluate_present(&guard, &json!(count)),
                Ok(expected),
                "{:?} avec {count}",
                guard.op()
            );
        }
    }
}

#[test]
fn t_f005_003_preserves_the_type_error_under_negation() {
    let path = path("/results/merge/outputs/revision");
    let value = integer(7);
    let eq = Guard::Eq {
        path: path.clone(),
        value: Scalar::Integer(value),
    };
    let ne = Guard::Ne {
        path: path.clone(),
        value: Scalar::Bool(false),
    };
    let lt = Guard::Lt {
        path: path.clone(),
        value,
    };
    let member = Guard::In {
        path: path.clone(),
        values: vec![Scalar::Integer(value)],
    };
    for (guard, observed, operator) in [
        (eq, json!("7"), GuardOp::Eq),
        (ne, json!(0), GuardOp::Ne),
        (lt.clone(), json!(7.5), GuardOp::Lt),
        (lt, json!(9_007_199_254_740_992_i64), GuardOp::Lt),
        (member, json!([7]), GuardOp::In),
    ] {
        let negated = Guard::Not {
            term: Box::new(guard),
        };
        assert_eq!(
            evaluate_present(&negated, &observed),
            Err(GuardTypeError {
                path: path.clone(),
                operator,
            }),
            "type incompatible pour {operator:?} avec {observed}"
        );
    }
}
