# SPDX-License-Identifier: Apache-2.0
"""T-F019-005/016: closed retained CSV validation projection, not runtime proof."""

import copy
import json
import unittest
from pathlib import Path
from jsonschema import Draft202012Validator, FormatChecker, ValidationError
from referencing import Registry, Resource

CLAUDE = Path(__file__).resolve().parents[2] / ".claude"


class CsvValidationContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        schemas = [
            json.loads(p.read_text())
            for p in (CLAUDE / "schemas").glob("*.schema.json")
        ]
        registry = Registry().with_resources(
            (s["$id"], Resource.from_contents(s)) for s in schemas
        )
        cls.validator = Draft202012Validator(
            {
                "$ref": "urn:ovpt:unleash:ipc-query-response:1#/$defs/automation_data_revision_response"
            },
            registry=registry,
            format_checker=FormatChecker(),
        )

    def document(self, unvalidated=False):
        return json.loads(
            (
                CLAUDE
                / "examples"
                / (
                    "ipc-automation-data-unvalidated-response.json"
                    if unvalidated
                    else "ipc-automation-data-validated-response.json"
                )
            ).read_text()
        )

    def test_complete_envelopes_validated_and_null(self):
        self.validator.validate(self.document())
        self.validator.validate(self.document(True))

    def test_native_string_id_and_nonvalid_verdict_are_preserved(self):
        d = self.document()
        d["result"]["validation_report"]["result"] = "invalid"
        d["result"]["validation_report"]["validated_binding"]["automation_mode"] = (
            "supervised"
        )
        self.validator.validate(d)

    def test_missing_null_field_and_unknown_nested_fields_rejected(self):
        for path, key in [
            ((), "validation_report"),
            (("validation_report",), "headers"),
            (("validation_report", "validated_binding"), "parameters"),
        ]:
            d = self.document()
            target = d["result"]
            for field in path:
                target = target[field]
            if not path:
                target.pop(key)
            else:
                target[key] = {}
            with self.subTest(path=path), self.assertRaises(ValidationError):
                self.validator.validate(d)

    def test_invalid_binding_identity_digest_and_types_rejected(self):
        for path, value in [
            (("schema_version",), 2),
            (("subject_kind",), "skill"),
            (("judge_policy",), "invented"),
            (("content_hash",), "sha256:no"),
            (("evaluation_report_id",), 17),
            (("result",), ""),
            (("result",), "   "),
            (("result",), "x" * 1025),
            (("created_at_ms",), "now"),
            (("validated_binding", "schema_version"), 2),
            (("validated_binding", "automation_mode"), "automatic"),
            (("validated_binding", "model_policy"), "allowed_bounded"),
        ]:
            d = self.document()
            target = d["result"]["validation_report"]
            for field in path[:-1]:
                target = target[field]
            target[path[-1]] = value
            with self.subTest(path=path), self.assertRaises(ValidationError):
                self.validator.validate(d)


if __name__ == "__main__":
    unittest.main()
