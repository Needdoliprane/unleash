# SPDX-License-Identifier: Apache-2.0
"""Closed V2 IPC contracts for conversation, workspace adoption and run observations."""
import copy
import json
import unittest
from pathlib import Path

from jsonschema import Draft202012Validator, FormatChecker, ValidationError
from referencing import Registry, Resource


CLAUDE = Path(__file__).resolve().parents[2] / ".claude"


def read_document(name):
    return json.loads((CLAUDE / name).read_text(encoding="utf-8"))


class GuiV2ContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # Include the existing local registry for inherited schema references.
        schemas = [
            json.loads(path.read_text(encoding="utf-8"))
            for path in (CLAUDE / "schemas").glob("*.schema.json")
        ]
        registry = Registry().with_resources(
            (schema["$id"], Resource.from_contents(schema))
            for schema in schemas
            if "$id" in schema
        )
        cls.command = Draft202012Validator(
            read_document("schemas/ipc-command.schema.json"),
            registry=registry,
            format_checker=FormatChecker(),
        )
        response_id = read_document("schemas/ipc-query-response.schema.json")["$id"]
        cls.responses = {
            name: Draft202012Validator(
                {"$ref": f"{response_id}#/$defs/{name}"},
                registry=registry,
                format_checker=FormatChecker(),
            )
            for name in (
                "conversation_detail_response", "workflow_run_response", "agent_projection_response",
                "read_settings_chat_default_response", "agent_list_response",
                "provider_profile_detail_response", "list_workflows_response",
                "registry_version_response",
            )
        }

    def assert_rejected(self, validator, document, patch):
        invalid = copy.deepcopy(document)
        patch(invalid)
        with self.assertRaises(ValidationError):
            validator.validate(invalid)

    def test_assistant_request_requires_exact_profile_and_bounded_closed_policy(self):
        message = read_document("examples/ipc-send-assistant-question.json")
        self.command.validate(message)
        for key in ("profile_id", "profile_version", "model_policy"):
            with self.subTest(missing=key):
                self.assert_rejected(self.command, message, lambda doc: doc["payload"]["assistant_request"].pop(key))
        for key, value in (
            ("model_policy", "cloud_fallback"),
            ("profile_version", 0),
            ("profile_version", 9007199254740992),
            ("max_output_tokens", 0),
            ("max_output_tokens", 4097),
            ("timeout_ms", 0),
            ("timeout_ms", 60001),
            ("execute_directly", True),
        ):
            with self.subTest(key=key, value=value):
                self.assert_rejected(
                    self.command, message,
                    lambda doc: doc["payload"]["assistant_request"].update({key: value}),
                )
        for request in (None, {"profile_id": message["payload"]["assistant_request"]["profile_id"], "profile_version": 1, "model_policy": "forbidden"}):
            document = copy.deepcopy(message)
            document["payload"]["assistant_request"] = request
            self.command.validate(document)
        message["payload"].pop("assistant_request")
        self.command.validate(message)

    def test_conversation_preserves_observed_provenance_and_unknown_outcomes(self):
        document = read_document("examples/ipc-conversation-assistant-response.json")
        validator = self.responses["conversation_detail_response"]
        validator.validate(document)
        for state in ("queued", "running", "succeeded", "failed", "cancelled", "outcome_unknown"):
            with self.subTest(state=state):
                turn = copy.deepcopy(document)
                turn["result"]["assistant_turns"][0]["state"] = state
                validator.validate(turn)
        for patch in (
            lambda doc: doc["result"].pop("assistant_turns"),
            lambda doc: doc["result"]["assistant_turns"][0].update(state="complete"),
            lambda doc: doc["result"]["assistant_turns"][0].update(local_only=True),
            lambda doc: doc["result"]["assistant_turns"][0].update(profile_version=0),
            lambda doc: doc["result"]["assistant_turns"][0].update(observed_locality="loopback_assumed"),
            lambda doc: doc["result"]["assistant_turns"][0].update(output_tokens=-1),
            lambda doc: doc["result"]["messages"][1].update(trusted_html="<script/>"),
        ):
            self.assert_rejected(validator, document, patch)
        for key in ("observed_locality", "input_tokens", "output_tokens", "attempt_id"):
            document["result"]["assistant_turns"][0].pop(key)
        validator.validate(document)

    def test_workspace_adoption_is_explicit_and_closed(self):
        document = read_document("examples/ipc-revise-project-adopt-workspace.json")
        self.command.validate(document)
        for payload in ({}, {"root_path": "/fixture/project", "trusted": True}, {"root_path": 3}):
            self.assert_rejected(
                self.command, document,
                lambda doc: doc["payload"].update(adopt_workspace=payload),
            )
        document["payload"]["adopt_workspace"] = None
        self.command.validate(document)
        document["payload"].pop("adopt_workspace")
        self.command.validate(document)

    def test_run_step_coordinates_and_coverage_are_closed_and_bounded(self):
        document = read_document("examples/ipc-get-run-steps-response.json")
        validator = self.responses["workflow_run_response"]
        validator.validate(document)
        for state in ("ready", "queued", "running", "waiting_evidence", "awaiting_decision", "blocked", "succeeded", "failed", "cancelled"):
            with self.subTest(state=state):
                state_document = copy.deepcopy(document)
                state_document["result"]["steps"][0]["state"] = state
                validator.validate(state_document)
        for patch in (
            lambda doc: doc["result"].pop("steps"),
            lambda doc: doc["result"].pop("steps_coverage"),
            lambda doc: doc["result"]["steps_coverage"].update(limit=999),
            lambda doc: doc["result"]["steps_coverage"].update(status="unknown"),
            lambda doc: doc["result"]["steps"][0].update(step_attempt=0),
            lambda doc: doc["result"]["steps"][0].update(iteration_vector=[-1]),
            lambda doc: doc["result"]["steps"][0].update(iteration_vector=[4294967296]),
            lambda doc: doc["result"]["steps"][0].update(state="active"),
            lambda doc: doc["result"]["steps"][0].update(revision=9007199254740992),
            lambda doc: doc["result"]["steps"][0].update(estimated_duration_ms=10),
            lambda doc: doc["result"].update(steps=doc["result"]["steps"] * 1001),
        ):
            self.assert_rejected(validator, document, patch)
        document["result"]["steps_coverage"]["status"] = "truncated"
        document["result"]["steps"] = []
        validator.validate(document)
        observation = {
            "event_id": document["result"]["run_id"], "event_type": "RunTerminated",
            "definition_node_id": "stop", "state": "failed", "observed_at_ms": 1800000000000,
            "revision": 4, "code": "FIXTURE_STOP", "message": "Arrêt explicite",
        }
        document["result"]["terminal_observation"] = observation
        validator.validate(document)
        for patch in (
            lambda doc: doc["result"]["terminal_observation"].update(state="running"),
            lambda doc: doc["result"]["terminal_observation"].update(event_type="StepCompleted"),
            lambda doc: doc["result"]["terminal_observation"].update(step_id=doc["result"]["run_id"]),
        ):
            self.assert_rejected(validator, document, patch)

    def test_run_step_accommodates_only_exact_optional_facts(self):
        document = read_document("examples/ipc-get-run-steps-response.json")
        validator = self.responses["workflow_run_response"]
        step = document["result"]["steps"][0]
        step.update(state="failed", duration_ms=0, failure_code="CONTRACT_VIOLATION")
        validator.validate(document)
        for key, value in (
            ("duration_ms", -1),
            ("duration_ms", 9007199254740992),
            ("duration_ms", None),
            ("duration_ms", 1.5),
            ("state", "succeeded"),
            ("failure_code", " "),
            ("failure_code", None),
        ):
            with self.subTest(key=key, value=value):
                self.assert_rejected(validator, document, lambda doc: doc["result"]["steps"][0].update({key: value}))
        step.pop("duration_ms")
        step.pop("failure_code")
        step.update(state="waiting_evidence", approval_required=True)
        validator.validate(document)
        for value in (False, None, "true", 1):
            with self.subTest(approval_required=value):
                self.assert_rejected(validator, document, lambda doc: doc["result"]["steps"][0].update(approval_required=value))

    def test_bootstrap_agent_requires_its_closed_human_authority_payload(self):
        document = read_document("examples/ipc-bootstrap-project-leader.json")
        self.command.validate(document)
        for patch in (
            lambda doc: doc["payload"].update(level="N"),
            lambda doc: doc["payload"].update(parent_agent_id=doc["aggregate_id"]),
            lambda doc: doc["payload"].pop("objective"),
            lambda doc: doc["payload"].update(role_binding_ref="local-admin"),
            lambda doc: doc.update(project_id=None),
            lambda doc: doc.update(expected_revision=1),
        ):
            self.assert_rejected(self.command, document, patch)

    def test_human_agent_delegation_retains_mission_scope_and_provenance(self):
        document = read_document("examples/ipc-operator-agent-delegation.json")
        self.command.validate(document)
        for key in ("mission_id", "mission_revision", "organization_parent_id", "owner_agent_id", "scope_ref", "role_binding_ref", "objective"):
            with self.subTest(missing=key):
                self.assert_rejected(self.command, document, lambda doc: doc["payload"].pop(key))
        for patch in (
            lambda doc: doc["payload"].update(level="N+3"),
            lambda doc: doc["payload"].update(evidence_bundle_id="human-fabricated-proof"),
            lambda doc: doc["payload"].update(mission_revision=-1),
            lambda doc: doc["payload"].update(mode="automatic_delegation"),
        ):
            self.assert_rejected(self.command, document, patch)
        document["payload"]["organization_parent_id"] = "agent:" + document["payload"]["organization_parent_id"]
        document["payload"]["scope_revision"] = 1
        self.command.validate(document)

    def test_agent_governance_has_its_own_revision_and_global_constraint(self):
        uid = "00000000-0000-4000-8000-000000000022"
        governance = {
            "status": "suspended", "scope_kind": "project", "scope_id": uid,
            "revision": 7, "reason": "Révision humaine", "guard_propagation_state": None,
        }
        document = {
            "request_id": uid, "watermark": {"stream_id": uid, "sequence": 12},
            "result": {
                "agent_id": uid, "project_id": uid, "level": "N", "state": "dormant",
                "revision": 3, "role_version_id": None, "session_id": None, "organization_parent_id": None,
                "created_by_agent_id": None, "governance": governance,
                "global_governance": None,
            },
        }
        validator = self.responses["agent_projection_response"]
        validator.validate(document)
        for patch in (
            lambda doc: doc["result"].pop("governance"),
            lambda doc: doc["result"]["governance"].update(status="resumed"),
            lambda doc: doc["result"]["governance"].update(can_write=True),
            lambda doc: doc["result"]["governance"].update(revision=-1),
            lambda doc: doc["result"].update(global_governance={"status": "active"}),
        ):
            self.assert_rejected(validator, document, patch)
        document["result"]["global_governance"] = dict(governance, scope_kind="global")
        validator.validate(document)

    def test_default_profile_is_a_closed_exact_version_preference(self):
        document = read_document("examples/ipc-set-chat-default-profile.json")
        self.command.validate(document)
        for preference in (
            {"operation": "set", "profile_id": "x", "profile_version": 1},
            {"operation": "set", "profile_id": document["project_id"], "profile_version": 0},
            {"operation": "set", "profile_id": document["project_id"], "profile_version": 9007199254740992},
            {"operation": "clear", "profile_id": document["project_id"]},
            {"operation": "reset"},
        ):
            self.assert_rejected(
                self.command, document,
                lambda doc: doc["payload"]["patch"].update(chat_default_profile=preference),
            )
        document["payload"]["patch"]["chat_default_profile"] = {"operation": "clear"}
        self.command.validate(document)
        response = read_document("examples/ipc-read-chat-default-profile-response.json")
        validator = self.responses["read_settings_chat_default_response"]
        validator.validate(response)
        for patch in (
            lambda doc: doc["result"].pop("chat_default_profile"),
            lambda doc: doc["result"]["chat_default_profile"].pop("configuration_digest"),
            lambda doc: doc["result"]["chat_default_profile"].update(qualified=True),
        ):
            self.assert_rejected(validator, response, patch)
        response["result"]["chat_default_profile"] = None
        validator.validate(response)

    def test_agent_list_keeps_exact_role_identity_or_explicit_unknown(self):
        document = read_document("examples/ipc-list-agents-v2-response.json")
        validator = self.responses["agent_list_response"]
        validator.validate(document)
        for patch in (
            lambda doc: doc["result"]["items"][0].pop("role_version_id"),
            lambda doc: doc["result"]["items"][0].update(role_version_id="operator"),
            lambda doc: doc["result"]["items"][0].update(model_policy="local"),
            lambda doc: doc["result"]["items"][0].pop("governance"),
        ):
            self.assert_rejected(validator, document, patch)
        document["result"]["items"][0]["role_version_id"] = None
        validator.validate(document)

    def test_leader_delegation_requires_its_evidence_without_human_mode(self):
        document = read_document("examples/ipc-leader-agent-delegation.json")
        self.command.validate(document)
        for patch in (
            lambda doc: doc["payload"].pop("evidence_bundle_id"),
            lambda doc: doc["payload"].update(mode="operator_delegation"),
            lambda doc: doc["payload"].update(evidence_bundle_id=""),
        ):
            self.assert_rejected(self.command, document, patch)
        task = read_document("examples/ipc-operator-agent-delegation.json")
        task["payload"] = {
            "mission_id": task["project_id"], "mission_revision": 1,
            "task_id": task["aggregate_id"], "task_revision": 1,
        }
        self.command.validate(task)

    def test_run_action_node_identity_is_optional_and_explicit(self):
        document = read_document("examples/ipc-get-run-steps-response.json")
        action = {
            "action_id": document["result"]["run_id"],
            "step_id": document["result"]["steps"][0]["step_id"],
            "replay_worker_id": document["result"]["run_id"],
            "action_type": "local_read", "provider_idempotency_key": "contains:no-node-evidence",
            "state": "observed_success", "fence": 1, "revision": 2,
        }
        document["result"]["replay_actions"] = [action]
        validator = self.responses["workflow_run_response"]
        validator.validate(document)
        action["definition_node_id"] = "observe_0"
        action["duration_ms"] = 0
        validator.validate(document)
        self.assert_rejected(validator, document, lambda doc: doc["result"]["replay_actions"][0].update(definition_node_id=""))
        self.assert_rejected(validator, document, lambda doc: doc["result"]["replay_actions"][0].update(node_inferred=True))
        for value in (None, -1, 9007199254740992):
            self.assert_rejected(validator, document, lambda doc: doc["result"]["replay_actions"][0].update(duration_ms=value))

    def test_list_workflows_catalogue_has_explicit_closed_execution_support(self):
        document = read_document("examples/ipc-get-run-steps-response.json")
        validator = self.responses["list_workflows_response"]
        document["result"] = {"items": []}
        validator.validate(document)
        catalogue = []
        document["result"]["action_catalogue"] = catalogue
        validator.validate(document)
        catalogue.append({
            "operation_id": "demo.data.observe",
            "operation_version": 1,
            "execution_support": "qualified_local_replay",
        })
        validator.validate(document)
        for key, value in (
            ("operation_id", ""),
            ("operation_id", "demo.data.observe\n"),
            ("operation_version", 0),
            ("execution_support", "unavailable"),
            ("unavailable_reason", "mode non disponible"),
            ("provider_override", True),
        ):
            with self.subTest(key=key, value=value):
                self.assert_rejected(
                    validator, document, lambda doc: doc["result"]["action_catalogue"][0].update({key: value}),
                )
        catalogue[0].update(execution_support="unavailable", unavailable_reason="Opération retirée")
        validator.validate(document)

    def test_registry_version_model_policy_is_closed_and_specific_to_a_retained_role(self):
        document = read_document("examples/ipc-get-run-steps-response.json")
        validator = self.responses["registry_version_response"]
        identity = document["result"]["run_id"]
        document["result"] = {
            "version_id": identity, "entry_kind": "role", "scope_kind": "project",
            "namespace": identity, "id": "role.fixture", "version": 1, "schema_version": 2,
            "content_hash": "sha256:" + "a" * 64, "status": "published",
            "author_principal_id": "uid:fixture", "discovery_receipt_id": identity,
            "evaluation_report_id": identity, "published_at_ms": 1800000000000,
        }
        validator.validate(document)
        document["result"]["model_policy"] = {
            "policy_ref": {"id": "native.fixture", "version": 1},
            "required_capabilities": [], "fallback_allowed": False,
        }
        validator.validate(document)
        for patch in (
            lambda doc: doc["result"].update(entry_kind="skill"),
            lambda doc: doc["result"].update(status="revoked"),
            lambda doc: doc["result"].update(model_policy=None),
            lambda doc: doc["result"]["model_policy"].update(provider_override=True),
            lambda doc: doc["result"]["model_policy"]["policy_ref"].update(version=0),
        ):
            self.assert_rejected(validator, document, patch)

    def test_profile_locality_is_declared_and_probe_failure_is_separate(self):
        document = read_document("examples/ipc-provider-profile-detail-v2-response.json")
        validator = self.responses["provider_profile_detail_response"]
        validator.validate(document)
        for patch in (
            lambda doc: doc["result"].pop("data_locality"),
            lambda doc: doc["result"].update(local_only=True),
            lambda doc: doc["result"].update(data_locality="loopback_verified"),
            lambda doc: doc["result"].update(qualification="qualified"),
            lambda doc: doc["result"].update(observations=[doc["result"]["latest_probe_outcome"]]),
            lambda doc: doc["result"]["latest_probe_outcome"].update(observation_confirmed=True),
        ):
            self.assert_rejected(validator, document, patch)
        document["result"]["data_locality"] = "approved_remote"
        document["result"].pop("latest_probe_outcome")
        validator.validate(document)

    def test_stop_process_and_terminal_control_release_have_distinct_payloads(self):
        document = read_document("examples/ipc-stop-process.json")
        self.command.validate(document)
        for patch in (
            lambda doc: doc["payload"].update(grace_timeout_ms=3600001),
            lambda doc: doc["payload"].update(grace_timeout_ms=-1),
            lambda doc: doc["payload"].update(capacity_released=True),
            lambda doc: doc.update(project_id=None),
        ):
            self.assert_rejected(self.command, document, patch)
        document["payload"]["grace_timeout_ms"] = 0
        self.command.validate(document)
        document["command_type"] = "ReleaseTerminal"
        document["payload"] = {
            "terminal_id": document["aggregate_id"],
            "process_run_uuid": document["aggregate_id"],
            "lease_id": document["aggregate_id"],
            "fence": 1,
        }
        self.command.validate(document)
        self.assert_rejected(self.command, document, lambda doc: doc["payload"].update(stop_process=True))

    def test_interruption_targets_existing_invocation_and_rejects_chat_aliases(self):
        document = read_document("examples/ipc-send-assistant-question.json")
        document.update(command_type="RequestInterruption", expected_revision=2)
        document["payload"] = {
            "target_kind": "invocation", "target_id": document["aggregate_id"],
            "reason": "Arrêt demandé",
        }
        self.command.validate(document)
        for patch in (
            lambda doc: doc["payload"].update(target_kind="conversation"),
            lambda doc: doc["payload"].update(turn_id=doc["aggregate_id"]),
        ):
            self.assert_rejected(self.command, document, patch)


    def test_run_observed_outputs_are_closed_and_preserve_exact_i128(self):
        document = read_document("examples/ipc-get-run-steps-response.json")
        outputs = json.loads("{\"report_complete\":true,\"report_content_hash\":\"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"report_digest\":\"sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\",\"left_source_digest\":\"sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc\",\"right_source_digest\":\"sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd\",\"data_revision_id\":\"dr-fixture-csv\",\"summary\":{\"left_row_count\":2,\"right_row_count\":2,\"matched_count\":1,\"missing_left_count\":0,\"missing_right_count\":0,\"mismatch_count\":1,\"duplicate_count\":0,\"amount_totals\":[{\"column\":\"amount\",\"left_total_minor\":\"170141183460469231731687303715884105727\",\"right_total_minor\":\"170141183460469231731687303715884105726\",\"delta_minor\":\"1\"}]},\"all_matched\":false,\"mutation_count\":0}")
        action = {
            "action_id": document["result"]["run_id"],
            "step_id": document["result"]["steps"][0]["step_id"],
            "replay_worker_id": document["result"]["run_id"],
            "action_type": "demo.data.reconcile", "state": "observed_success",
            "fence": 1, "revision": 2, "outputs": outputs,
        }
        document["result"]["replay_actions"] = [action]
        validator = self.responses["workflow_run_response"]
        validator.validate(document)
        for value in ("0", "170141183460469231731687303715884105727",
                      "-170141183460469231731687303715884105728"):
            outputs["summary"]["amount_totals"][0]["delta_minor"] = value
            validator.validate(document)
        for value in (1, 1.5, "1.5", "+1", "01", "-0", "1e2", "1\n", "\n1",
                      "170141183460469231731687303715884105728",
                      "-170141183460469231731687303715884105729"):
            with self.subTest(amount=value):
                self.assert_rejected(validator, document, lambda doc: doc["result"]["replay_actions"][0]["outputs"]["summary"]["amount_totals"][0].update(delta_minor=value))
        for patch in (
            lambda doc: doc["result"]["replay_actions"][0]["outputs"].update(artifact_ref="invented"),
            lambda doc: doc["result"]["replay_actions"][0]["outputs"].pop("report_digest"),
            lambda doc: doc["result"]["replay_actions"][0]["outputs"].update(report_complete=False),
            lambda doc: doc["result"]["replay_actions"][0]["outputs"].update(mutation_count=1),
            lambda doc: doc["result"]["replay_actions"][0]["outputs"]["summary"].update(mismatch_count=-1),
            lambda doc: doc["result"]["replay_actions"][0]["outputs"]["summary"].update(mismatch_count=9007199254740992),
            lambda doc: doc["result"]["replay_actions"][0]["outputs"]["summary"].update(estimated=True),
            lambda doc: doc["result"]["replay_actions"][0]["outputs"]["summary"]["amount_totals"][0].update(currency="EUR"),
            lambda doc: doc["result"]["replay_actions"][0].update(outputs=None),
        ):
            self.assert_rejected(validator, document, patch)
        action["action_type"] = "demo.data.observe"
        action["outputs"] = {"mutation_count": 0}
        validator.validate(document)
        for invalid_type in ("demo.observe", "demo.render", "demo.data.render", "demo.data.reconcile"):
            self.assert_rejected(validator, document, lambda doc: doc["result"]["replay_actions"][0].update(action_type=invalid_type))
        for patch in (
            lambda doc: doc["result"]["replay_actions"][0]["outputs"].update(safe_to_continue=True),
            lambda doc: doc["result"]["replay_actions"][0]["outputs"].update(effect_state="clear"),
            lambda doc: doc["result"]["replay_actions"][0]["outputs"].update(mutation_count=1),
            lambda doc: doc["result"]["replay_actions"][0]["outputs"].update(report_complete=True),
        ):
            self.assert_rejected(validator, document, patch)
        action.pop("outputs")
        validator.validate(document)



if __name__ == "__main__":
    unittest.main()
