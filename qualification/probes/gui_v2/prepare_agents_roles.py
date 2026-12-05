#!/usr/bin/env python3
"""Publish explicit QA roles through the normal discovery and registry operations."""
import argparse
import json
from pathlib import Path
import uuid

from browser_runtime import CONFIG, ARTIFACTS, PROJECT, query, submit

STATE = Path(CONFIG.get("agents_setup", ARTIFACTS / "agents-role-preparation.json"))
ROLE_SOURCE = Path(CONFIG.get("role_source", ".claude/examples/leader-role.json"))
LEVELS = {"N+2": "strategy", "N+1": "coordination", "N": "execution"}


def save(state):
    STATE.write_text(json.dumps(state, ensure_ascii=False, indent=2)+"\n")


def prepare(socket, project=PROJECT):
    generation=query(socket,"GetDaemonStatus")["authority_generation"]
    state = json.loads(STATE.read_text()) if STATE.exists() else {"authority_generation":generation,"project_id":project,"roles":{},"exchanges":[]}
    if state.get("authority_generation") != generation:
        previous=STATE.with_name("agents-role-preparation-"+state["authority_generation"]+".json")
        previous.write_text(json.dumps(state,ensure_ascii=False,indent=2)+"\n")
        state={"authority_generation":generation,"project_id":project,"roles":{},"exchanges":[]}
    if state["project_id"] != project:
        raise RuntimeError("Preparation state belongs to another project")
    def command(name, aggregate, revision, payload):
        result = submit(socket, name, aggregate, revision, payload, project)
        state["exchanges"].append({"operation":name,"aggregate_id":aggregate,"payload":payload,"response":result})
        save(state)
        receipt=result["receipt"]
        if receipt["state"] not in ("accepted","completed"):
            raise RuntimeError(f"Unaccepted {name}: {receipt}")
        return receipt
    for level, suffix in LEVELS.items():
        name = f"role.qa-v2.agents.{suffix}"
        resources=query(socket,"SearchRoles",project,{"query":name,"status":"published"})
        existing=[item for item in resources["items"] if item["id"]==name]
        if existing:
            state["roles"][level]={"role_id":name,"version_id":existing[-1]["version_id"],"version":existing[-1]["version"],"publication":"observed"}
            save(state)
            continue
        partial=state["roles"].setdefault(level,{"role_id":name,"draft_id":str(uuid.uuid4())})
        save(state)
        if "discovery_receipt_id" not in partial:
            intent=command("DeclareWorkIntent",str(uuid.uuid4()),0,{"category":"technical_resource","objective":name,"mission_id":None,"constraints":[],"deadline_at":None})
            discovery=command("DiscoverResources",str(uuid.uuid4()),0,{"intent_id":intent["aggregate_id"],"intent_revision":intent["new_revision"],"resource_kinds":["technical_resource"],"query":name,"scope":{"project_id":project,"repo_ids":[],"source_binding_ids":[],"registry_scopes":["project"]},"consumer_context_ref":None,"include_unmerged":False,"required_freshness":"current","limit":20})
            details=query(socket,"GetCommandReceipt",project,{"command_id":discovery["command_id"],"result_ref":discovery["result_ref"]})
            decision=command("RecordDiscoveryDecision",str(uuid.uuid4()),0,{"intent_id":intent["aggregate_id"],"intent_revision":intent["new_revision"],"query_ids":[details["query_id"]],"purpose":"pre_creation","decision":"create","strategy":"new","candidate_ids":[],"justification":"Publier un rôle QA borné pour le parcours réel Agents V2","target_resource_id":None,"target_version_ref":None,"supersedes_receipt_id":None,"creation_use_id":None,"expected_catalog_revision":details["catalog_revision"]})
            partial["discovery_receipt_id"]=decision["result_ref"]
            save(state)
        if "draft_revision" not in partial:
            document=json.loads(ROLE_SOURCE.read_text())
            document.update({"role_id":name,"name":f"Vérifier la hiérarchie {level}","level":level,"version":1,"scope":{"kind":"project","owner_id":project},"objective":"Exercer les commandes Agents dans la campagne locale V2"})
            for ref in [*document["skills"],*document["contracts"],document["entry_skill"]]:
                ref["scope"]={"kind":"project","owner_id":project}
            document["provenance"]["author"]="qa-v2-local"
            document["provenance"]["discovery_receipt_id"]=partial["discovery_receipt_id"]
            content=json.dumps(document,ensure_ascii=False,indent=2)
            receipt=command("CreateRoleDraft",partial["draft_id"],0,{"role_id":name,"scope_kind":"project","scope_owner_key":project,"content":content,"discovery_receipt_id":partial["discovery_receipt_id"]})
            partial["draft_revision"]=receipt["new_revision"]
            partial["canonical_role"]=document
            save(state)
        if "evaluation_report_id" not in partial:
            receipt=command("ValidateRole",partial["draft_id"],partial["draft_revision"],{"draft_id":partial["draft_id"]})
            partial["evaluation_report_id"]=receipt["result_ref"].removeprefix("evaluation-report:")
            save(state)
        receipt=command("PublishRoleVersion",partial["draft_id"],partial["draft_revision"],{"draft_id":partial["draft_id"],"evaluation_report_id":partial["evaluation_report_id"],"discovery_receipt_id":partial["discovery_receipt_id"]})
        published=query(socket,"SearchRoles",project,{"query":name,"status":"published"})["items"]
        version=next(item for item in published if item["id"]==name)
        partial.update({"version_id":version["version_id"],"version":version["version"],"publication":receipt})
        save(state)
    return state


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--socket",required=True)
    parser.add_argument("--project",default=PROJECT)
    args=parser.parse_args()
    state=prepare(args.socket,args.project)
    print(json.dumps({level:role.get("version_id") for level,role in state["roles"].items()},indent=2))
