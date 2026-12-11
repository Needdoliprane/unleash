#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Exemple 06 : Enregistrement et validation des 9 profils ADR-28 (+ probe live si clé env).

set -eu

EX_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$EX_DIR/../.." && pwd)
export REPO_ROOT

if [ -f "$REPO_ROOT/tools/make/common.sh" ]; then
    . "$REPO_ROOT/tools/make/common.sh"
fi

if [ "${1:-}" = "--check" ]; then
    python3 - "$EX_DIR" <<'PY'
import json, sys
from pathlib import Path
files = sorted(Path(sys.argv[1]).glob("*.json"))
assert len(files) == 9, f"9 fichiers JSON attendus, trouvés: {len(files)}"
for p in files:
    data = json.loads(p.read_text(encoding="utf-8"))
    assert "provider_kind" in data and "dialect" in data and "endpoint" in data, p
print(f"[example-06] --check OK ({len(files)} profils JSON ADR-28 syntaxiquement valides)")
PY
    exit 0
fi

python3 - "$REPO_ROOT" "$EX_DIR" <<'PY'
import json, os, sys, tempfile, time, urllib.request, uuid
from pathlib import Path

repo = Path(sys.argv[1])
ex_dir = Path(sys.argv[2])
sys.path.insert(0, str(repo / "tools" / "make"))
from unleash_ipc import DaemonSession  # noqa: E402
from demo import _try_optional_live_llm  # noqa: E402


def _try_optional_local_ollama(cli, project_id: str, ollama_template: dict) -> None:
    try:
        with urllib.request.urlopen("http://127.0.0.1:11434/api/tags", timeout=1.0) as r:
            tags = json.loads(r.read().decode("utf-8"))
        models = [m.get("name") for m in (tags.get("models") or []) if m.get("name")]
    except Exception:
        print("Ollama local non détecté sur 127.0.0.1:11434 (probe locale ignorée).")
        return
    if not models:
        print("Ollama local actif mais aucun modèle tiré (probe locale ignorée).")
        return

    chosen = "smollm2:135m" if "smollm2:135m" in models else models[0]
    prof = dict(ollama_template)
    prof["model"] = chosen
    pid = str(uuid.uuid4())
    with tempfile.NamedTemporaryFile("w", suffix=".json", delete=False) as tf:
        json.dump(prof, tf)
        tf_path = tf.name
    try:
        set_out = cli.run_json(
            "provider", "set",
            "--profile-id", pid,
            "--project-id", project_id,
            "--file", tf_path,
            "--expected-revision", "0",
        )
        cfg_rcpt_id = str(set_out.get("receipt", set_out)["receipt_id"])
        cli.run_json(
            "provider", "validate",
            "--profile-id", pid,
            "--project-id", project_id,
            "--profile-version", "1",
            "--probe-id", str(uuid.uuid4()),
            "--configuration-receipt-id", cfg_rcpt_id,
        )
    finally:
        os.unlink(tf_path)

    conv_id = str(uuid.uuid4())
    cli.run_json(
        "conversation", "send",
        "--conversation-id", conv_id,
        "--project-id", project_id,
        "--expected-revision", "0",
        "--body", "Réponds en un mot : OK.",
        "--profile-id", pid,
        "--profile-version", "1",
        "--max-output-tokens", "32",
    )
    reply_state = "accepted"
    reply_reason = ""
    preview = ""
    deadline = time.monotonic() + 20.0
    while time.monotonic() < deadline:
        view = cli.query("GetConversation", {"conversation_id": conv_id}, project_id=project_id)
        turns = view.get("assistant_turns") or []
        if turns:
            reply_state = str(turns[0].get("state", reply_state))
            reply_reason = str(turns[0].get("reason", ""))
            if reply_state in {"succeeded", "failed", "cancelled"}:
                msgs = [m for m in (view.get("messages") or []) if m.get("author") == "assistant"]
                if msgs:
                    preview = str(msgs[-1].get("body", "")).strip().replace("\n", " ")[:80]
                break
        time.sleep(0.2)
    if reply_state == "failed" and reply_reason == "inference_locality_unknown":
        print(
            f"Probe Ollama local ({chosen}) : listener :11434 non strictement loopback/UID "
            f"(garde fail-closed Q09 : inference_locality_unknown)."
        )
        return
    assert reply_state == "succeeded", f"Tour Ollama local non réussi (state={reply_state}, reason={reply_reason})"
    print(f"Probe live Ollama local réussie ({chosen}) : conversation {conv_id} -> {reply_state} ({preview})")

profile_files = sorted(ex_dir.glob("*.json"))
run_tag = uuid.uuid4().hex[:6]
with tempfile.TemporaryDirectory(prefix="ul-ex06-certs-") as cert_dir_str, DaemonSession() as cli:
    cert_dir = Path(cert_dir_str)
    # Prépare des fichiers PEM factices lisibles localement pour la validation de self-hosted-mtls.json.
    for fname in ("ca.pem", "client.pem", "client.key"):
        (cert_dir / fname).write_text("-----BEGIN PLACEHOLDER-----\nTEST\n-----END PLACEHOLDER-----\n", encoding="utf-8")

    proj_id = cli.create_project("Exemple 06 - Providers ADR-28")
    for idx, p in enumerate(profile_files, start=1):
        data = json.loads(p.read_text(encoding="utf-8"))
        if p.name == "self-hosted-mtls.json":
            data["tls"] = {
                "ca_cert_file": str(cert_dir / "ca.pem"),
                "client_cert_file": str(cert_dir / "client.pem"),
                "client_key_file": str(cert_dir / "client.key"),
            }
        pid = str(uuid.uuid4())
        if data.get("auth", {}).get("kind") == "secret_ref":
            # Suffixe éphémère par exécution pour rester idempotent sur un daemon actif (unicité opaque_secret_ref).
            sref = f"{data['auth']['secret_ref']}-{run_tag}"
            data["auth"]["secret_ref"] = sref
            cli.command(
                "BeginSecretImport",
                str(uuid.uuid4()),
                0,
                {
                    "namespace": "provider",
                    "purpose": "api_key",
                    "secret_kind": "api_key",
                    "target_kind": "provider_profile",
                    "target_id": pid,
                    "scope_kind": "project",
                    "scope_id": proj_id,
                },
                project_id=proj_id,
            )
            cli.command(
                "SetSecretReference",
                str(uuid.uuid4()),
                0,
                {
                    "secret_ref_id": f"ex06-{idx}-{uuid.uuid4().hex[:6]}",
                    "opaque_secret_ref": sref,
                    "target_kind": "provider_profile",
                    "target_id": pid,
                    "scope_kind": "project",
                    "scope_id": proj_id,
                    "reason": f"Référence opaque ADR-28 pour {p.name}",
                },
                project_id=proj_id,
            )
        with tempfile.NamedTemporaryFile("w", suffix=".json", delete=False) as tf:
            json.dump(data, tf)
            tf_path = tf.name
        try:
            set_out = cli.run_json(
                "provider", "set",
                "--profile-id", pid,
                "--project-id", proj_id,
                "--file", tf_path,
                "--expected-revision", "0",
            )
            cfg_rcpt_obj = set_out.get("receipt", set_out)
            cfg_rcpt_id = str(cfg_rcpt_obj["receipt_id"])
            val_out = cli.run_json(
                "provider", "validate",
                "--profile-id", pid,
                "--project-id", proj_id,
                "--profile-version", "1",
                "--probe-id", str(uuid.uuid4()),
                "--configuration-receipt-id", cfg_rcpt_id,
            )
            val_rcpt_obj = val_out.get("receipt", val_out)
            print(f"{idx}/9 {p.name:24s} -> set + validate OK (état={val_rcpt_obj.get('state', 'completed')})")
        finally:
            os.unlink(tf_path)

    listed = cli.run_json("provider", "list", "--project-id", proj_id)
    listed_body = listed.get("result", listed) if isinstance(listed, dict) else {}
    profiles_list = listed_body if isinstance(listed_body, list) else listed_body.get("profiles", listed_body.get("items", []))
    print(f"Liste des profils enregistrés : {len(profiles_list)} entrées")

    _try_optional_local_ollama(cli, proj_id, json.loads((ex_dir / "local-ollama.json").read_text(encoding="utf-8")))
    _try_optional_live_llm(cli, proj_id)
print("[OK] Exemple 06 terminé avec succès.")
PY
