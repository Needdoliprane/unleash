"""Validate persisted report identity and replay arguments without starting a browser."""

import copy
import inspect
import unittest

from journey_csv_resume import (
    assert_validation_binding as verify,
    catalog_has_version,
    exercise,
)


from read_csv_validation_tui import visible_field_value


class ResumeQualificationOracle(unittest.TestCase):
    def setUp(self):
        self.revision = {
            "data_revision_id": "dr-295b31c7c6e8fae369777ce7b2b949ae82ed5241c7551c2f24b02a07b9d457e1",
            "validation_report_id": "aer-data-e3ea45f106d8185efd0108559d6aebad0ad19c71ebf3c99d7135f9066538ece3",
        }
        self.report = {
            "schema_version": 1,
            "evaluation_report_id": "aer-data-e3ea45f106d8185efd0108559d6aebad0ad19c71ebf3c99d7135f9066538ece3",
            "subject_kind": "automation_data_revision",
            "subject_id": "dr-295b31c7c6e8fae369777ce7b2b949ae82ed5241c7551c2f24b02a07b9d457e1",
            "result": "valid",
            "judge_policy": "deterministic.csv.v1",
            "content_hash": "sha256:" + "3" * 64,
            "created_at_ms": 1796457459668,
            "validated_binding": {
                "schema_version": 1,
                "automation_version_id": "version-fixture",
                "automation_mode": "replay",
                "model_policy": "forbidden",
            },
        }

    def test_exact_durable_binding_is_accepted(self):
        verify(self.revision, self.report, "version-fixture", "replay", "forbidden")

    def test_mismatched_report_subject_result_and_judge_are_rejected(self):
        for field in (
            "schema_version",
            "evaluation_report_id",
            "subject_kind",
            "subject_id",
            "result",
            "judge_policy",
            "content_hash",
            "created_at_ms",
        ):
            with self.subTest(field=field), self.assertRaises(AssertionError):
                verify(
                    self.revision,
                    {**self.report, field: "different"},
                    "version-fixture",
                    "replay",
                    "forbidden",
                )

    def test_mismatched_version_mode_and_policy_are_rejected(self):
        for field in ("automation_version_id", "automation_mode", "model_policy"):
            report = copy.deepcopy(self.report)
            report["validated_binding"][field] = "different"
            with self.subTest(field=field), self.assertRaises(AssertionError):
                verify(self.revision, report, "version-fixture", "replay", "forbidden")

    def test_missing_and_malformed_proofs_are_rejected(self):
        with self.assertRaises(AssertionError):
            verify(
                {**self.revision, "validation_report_id": None},
                self.report,
                "version-fixture",
                "replay",
                "forbidden",
            )
        for report in (
            None,
            {**self.report, "validated_binding": None},
            {
                **self.report,
                "validated_binding": {
                    **self.report["validated_binding"],
                    "schema_version": 2,
                },
            },
        ):
            with self.subTest(report=report), self.assertRaises(AssertionError):
                verify(self.revision, report, "version-fixture", "replay", "forbidden")

    def test_runner_defaults_to_no_run_and_requires_explicit_identities(self):
        arguments = inspect.signature(exercise).parameters
        self.assertIs(arguments["create_run"].default, False)
        for key in (
            "data_revision_id",
            "automation_version_id",
            "mission_id",
            "entry_id",
            "entry_version",
            "automation_digest",
            "expected_summary",
        ):
            self.assertIs(arguments[key].default, inspect.Parameter.empty)

    def test_catalog_readiness_requires_exact_published_version(self):
        def response(items):
            return {
                "command": "op_search_automations",
                "response": {"ok": True, "value": {"result": {"items": items}}},
            }

        exact = {"automation_id": "exact", "version": 2, "status": "published"}
        self.assertFalse(catalog_has_version([], "exact", 2))
        self.assertFalse(
            catalog_has_version(
                [
                    response(
                        [
                            {**exact, "automation_id": "other"},
                            {**exact, "version": 1},
                            {**exact, "status": "draft"},
                        ]
                    )
                ],
                "exact",
                2,
            )
        )
        self.assertFalse(
            catalog_has_version(
                [{"command": "op_search_automations", "response": {"ok": False}}],
                "exact",
                2,
            )
        )
        self.assertTrue(
            catalog_has_version([response([]), response([exact])], "exact", 2)
        )


class CsvTuiFormReadbackTests(unittest.TestCase):
    def test_only_the_focused_field_proves_the_visible_value(self):
        self.assertEqual(
            visible_field_value("> Digest*: sha256:abc  │", "Digest", "sha256:abc"),
            "sha256:abc",
        )
        self.assertEqual(
            visible_field_value(
                "> Révision: <1234\nchamp suivant", "Révision", "dr-1234"
            ),
            "<1234",
        )
        for text in (
            "> Révision: <différent",
            "> Révision: dr-B",
            "> Révision: \ndr-1234",
            "Révision: dr-1234",
        ):
            with self.subTest(text=text), self.assertRaises(AssertionError):
                visible_field_value(text, "Révision", "dr-1234")


if __name__ == "__main__":
    unittest.main()
