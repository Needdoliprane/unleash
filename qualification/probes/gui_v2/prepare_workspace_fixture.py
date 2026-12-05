#!/usr/bin/env python3
"""Prepare two real public workspace projections before qualification journeys.

No SQL, Git mutation, OAuth, or application source mutation. The exact daemon
binary and runtime are checked before the first project mutation. Repeated use
only reuses already adopted roots; an uncertain CLI result requires inspection.
"""
import argparse
import json
from pathlib import Path
import time

from browser_runtime import CONFIG, ARTIFACTS, BENCH, PROJECT, RUNTIME, command, query, runtime_evidence, submit

FIELDS = ("name", "description", "weight", "primary_root_path", "sources", "repositories", "settings_json")
BETA = CONFIG.get("second_project", "0de5eed0-0000-4000-8000-000000000002")
REPO_ID = "v2-workspace-repo"


def workspace_rows(socket, project):
    response = query(socket, "ListWorkspaces", project, {"page_size": 200})
    if response.get("next_cursor"):
        raise RuntimeError("Unexpected workspace pagination during bounded preparation")
    return response["items"]


def prepare(socket, repo_root, directory_root, expected_binary_sha256, out):
    out = Path(out)
    if not out.resolve().is_relative_to(ARTIFACTS):
        raise ValueError("Preparation receipt must stay in the authorized artifact directory")
    out.mkdir(parents=True, exist_ok=True)
    receipt = {"started_epoch": time.time(), "socket": socket, "commands": [], "status": "preparing"}

    def save():
        (out / "result.json").write_text(json.dumps(receipt, ensure_ascii=False, indent=2) + "\n")

    def adopt(root, repository):
        existing = [row for row in workspace_rows(socket, PROJECT)
                    if row["root_path"] == root and row["status"] == "active"]
        if len(existing) > 1:
            raise RuntimeError("Multiple active workspace identities for the expected root")
        if existing:
            workspace_id = existing[0]["workspace_id"]
        else:
            project = query(socket, "GetProject", PROJECT)
            payload = {field: project[field] for field in FIELDS}
            if repository:
                declarations = [item for item in payload["repositories"] if item["repo_id"] == REPO_ID]
                expected = {"repo_id": REPO_ID, "root_path": root, "default_branch": "main"}
                if declarations and declarations != [expected]:
                    raise RuntimeError("The fixture repository ID is already bound to another declaration")
                if not declarations:
                    payload["repositories"] = [*payload["repositories"], expected]
            elif not any(item["kind"] == "directory" and item["path_or_uri"] == root
                         for item in payload["sources"]):
                payload["sources"] = [*payload["sources"], {"kind": "directory", "path_or_uri": root,
                    "label": "Documents de qualification", "read_only": True}]
            payload["adopt_workspace"] = {"root_path": root}
            operation = {"name": "ReviseProject", "aggregate_id": PROJECT,
                         "expected_revision": project["revision"], "payload": payload}
            receipt["commands"].append(operation)
            save()
            result = submit(socket, "ReviseProject", PROJECT, project["revision"], payload, PROJECT)
            operation["response"] = result
            save()
            accepted = result["receipt"]
            if accepted["state"] not in ("accepted", "completed"):
                raise RuntimeError("Public workspace adoption was not accepted")
            reference = accepted.get("result_ref", "")
            if not reference.startswith("workspace:"):
                raise RuntimeError("Adoption receipt has no exact workspace identity")
            workspace_id = reference.removeprefix("workspace:")
        workspace = query(socket, "GetWorkspace", PROJECT, {"workspace_id": workspace_id})
        if (workspace["project_id"] != PROJECT or workspace["root_path"] != root
                or workspace["status"] != "active"):
            raise RuntimeError("Adopted workspace does not match the requested project and root")
        if repository and workspace.get("repo_id") != REPO_ID:
            raise RuntimeError("The Git workspace is not linked to the explicitly declared repository")
        if not repository and (workspace.get("repo_id") or workspace.get("worktree_id")):
            raise RuntimeError("The directory workspace unexpectedly has a Git identity")
        return workspace

    try:
        for root in (repo_root, directory_root):
            path = Path(root)
            if not path.is_absolute() or ".." in path.parts or ".claude" in path.parts or not path.is_relative_to(Path(RUNTIME)):
                raise ValueError("Fixture root is outside the authorized runtime")
        if repo_root == directory_root:
            raise ValueError("The two fixture roots must be distinct")
        receipt["runtime_before"] = runtime_evidence(socket)
        if receipt["runtime_before"]["served_binary_sha256"] != expected_binary_sha256:
            raise RuntimeError("The served daemon does not match the configured authorized binary")
        receipt["projects_before"] = {pid: query(socket, "GetProject", pid) for pid in (PROJECT, BETA)}
        receipt["workspaces_before"] = {pid: workspace_rows(socket, pid) for pid in (PROJECT, BETA)}
        allowed_roots = {repo_root, directory_root}
        if any(row["status"] == "active" and row["root_path"] not in allowed_roots
               for row in receipt["workspaces_before"][PROJECT]):
            raise RuntimeError("Unexpected pre-existing active Alpha workspace; reconcile before mutation")
        if any(row["status"] == "active" for row in receipt["workspaces_before"][BETA]):
            raise RuntimeError("Beta is expected to remain a project without an active workspace")
        save()
        # mkdir is bounded to this benign fixture. Preserve any existing content.
        command(["docker", "exec", BENCH, "python3", "-c",
                 "from pathlib import Path; import sys; p=Path(sys.argv[1]); p.mkdir(parents=True,exist_ok=True); f=p/'README.md'; f.exists() or f.write_text('Documents de qualification V2\\n')",
                 directory_root])
        receipt["git_head"] = command(["docker", "exec", BENCH, "git", "-C", repo_root, "rev-parse", "HEAD"]).stdout.strip()
        receipt["git_workspace"] = adopt(repo_root, True)
        receipt["directory_workspace"] = adopt(directory_root, False)
        receipt["project_frozen"] = query(socket, "GetProject", PROJECT)
        receipt["beta_frozen"] = query(socket, "GetProject", BETA)
        if receipt["beta_frozen"] != receipt["projects_before"][BETA]:
            raise RuntimeError("Beta changed during preparation")
        for field in FIELDS:
            if field not in ("sources", "repositories") and receipt["project_frozen"][field] != receipt["projects_before"][PROJECT][field]:
                raise RuntimeError(f"Alpha field changed unexpectedly: {field}")
        receipt["workspaces_frozen"] = {pid: workspace_rows(socket, pid) for pid in (PROJECT, BETA)}
        active = [row for row in receipt["workspaces_frozen"][PROJECT] if row["status"] == "active"]
        if len(active) != 2 or {row["root_path"] for row in active} != allowed_roots:
            raise RuntimeError("Preparation must result in exactly the two requested active Alpha roots")
        receipt["runtime_after"] = runtime_evidence(socket)
        if receipt["runtime_before"]["process_start_identity"] != receipt["runtime_after"]["process_start_identity"]:
            raise RuntimeError("Daemon identity changed during preparation")
        receipt["status"] = "frozen"
        receipt["finished_epoch"] = time.time()
        save()
        return receipt
    except Exception as error:
        receipt["status"] = "failed_requires_inspection"
        receipt["error"] = repr(error)
        save()
        raise


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--socket", required=True)
    parser.add_argument("--repo-root", required=True)
    parser.add_argument("--directory-root", required=True)
    parser.add_argument("--expected-binary-sha256", required=True)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    result = prepare(args.socket, args.repo_root, args.directory_root, args.expected_binary_sha256, args.out)
    print(json.dumps({"status": result["status"], "project_revision": result["project_frozen"]["revision"],
                      "git_workspace": result["git_workspace"], "directory_workspace": result["directory_workspace"]}, ensure_ascii=False, indent=2))
