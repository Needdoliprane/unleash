# SPDX-License-Identifier: Apache-2.0
import json
import unittest
from pathlib import Path

from jsonschema import Draft202012Validator, FormatChecker, ValidationError


CLAUDE = Path(__file__).resolve().parents[2] / ".claude"
MAX_TEXT_CHARACTERS = 1_048_576


def read_json(relative_path):
    return json.loads((CLAUDE / relative_path).read_text(encoding="utf-8"))


class WorkflowDraftSaveContractTests(unittest.TestCase):
    def setUp(self):
        schema = read_json("schemas/ipc-command.schema.json")
        self.validator = Draft202012Validator(schema, format_checker=FormatChecker())
        self.command = read_json("examples/ipc-save-workflow-draft.json")

    def test_t_f006_010_fixture_updates_the_first_manual_revision(self):
        self.validator.validate(self.command)
        create = read_json("examples/ipc-create-workflow-text-draft.json")
        self.assertEqual(self.command["command_type"], "SaveWorkflowDraft")
        self.assertEqual(self.command["project_id"], create["project_id"])
        self.assertEqual(self.command["aggregate_id"], create["aggregate_id"])
        self.assertEqual(self.command["expected_revision"], 1)
        self.assertEqual(self.command["payload"], {"text": '  {\r\n    "titre": "Révision 🌱",\r\n'})

    def test_t_f006_010_accepts_empty_text(self):
        self.validator.validate({**self.command, "payload": {"text": ""}})

    def test_t_f006_010_requires_a_project_uuid(self):
        for project_id in (None, "project.fixture"):
            with self.subTest(project_id=project_id), self.assertRaises(ValidationError):
                self.validator.validate({**self.command, "project_id": project_id})

    def test_t_f006_010_requires_a_draft_uuid(self):
        with self.assertRaises(ValidationError):
            self.validator.validate({**self.command, "aggregate_id": "draft.fixture"})

    def test_t_f006_010_requires_a_positive_expected_revision(self):
        with self.assertRaises(ValidationError):
            self.validator.validate({**self.command, "expected_revision": 0})

    def test_t_f006_010_requires_a_closed_text_payload(self):
        for payload in ({}, {"text": None}, {"text": "", "normalize": True}):
            with self.subTest(payload=payload), self.assertRaises(ValidationError):
                self.validator.validate({**self.command, "payload": payload})

    def test_t_f006_010_limits_the_character_count(self):
        text = "a" * MAX_TEXT_CHARACTERS
        self.validator.validate({**self.command, "payload": {"text": text}})
        with self.assertRaises(ValidationError):
            self.validator.validate({**self.command, "payload": {"text": text + "a"}})


if __name__ == "__main__":
    unittest.main()
