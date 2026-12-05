#!/usr/bin/env python3
"""Read-only qualification observer, never an Ollama HTTP client/controller."""
import json

from browser_runtime import BENCH, CONFIG, RUNTIME, command

OBSERVER_VERSION = "ollama_gin_log_v1"


def counters():
    observer = CONFIG.get("peer_counter")
    if not isinstance(observer, dict) or set(observer) != {"kind", "root"}:
        raise ValueError("Configure peer_counter with kind and owned root")
    if observer["kind"] != OBSERVER_VERSION or not isinstance(observer["root"], str):
        raise ValueError("Unsupported peer counter observer")
    if not BENCH or not RUNTIME:
        raise ValueError("Configure bench and runtime before observing counters")
    code = """
import hashlib, json, os
from pathlib import Path
config = json.loads(CONFIG_JSON)
root = Path(config['root'])
runtime = Path(config['runtime'])
if not root.is_absolute() or root.is_symlink() or root.resolve() != root:
    raise ValueError('Observer root must be an absolute physical path')
if root == runtime or not root.is_relative_to(runtime):
    raise ValueError('Observer root must be inside the configured owned runtime')
owner_path, log_path = root / 'owner.json', root / 'server.log'
if owner_path.is_symlink() or log_path.is_symlink():
    raise ValueError('Observer files must not be symlinks')
owner = json.loads(owner_path.read_text())
pid = owner['pid']
if isinstance(pid, bool) or not isinstance(pid, int) or pid <= 0:
    raise ValueError('Invalid peer PID')
proc = Path('/proc') / str(pid)
def identity():
    # comm can contain spaces; parse fields after its closing parenthesis.
    tail = (proc / 'stat').read_text().rsplit(') ', 1)[1].split()
    if tail[0] == 'Z': raise ValueError('Peer is not alive')
    return tail[19], os.readlink(proc / 'exe')
start, exe = identity()
if start != owner['proc_start_ticks'] or exe != owner['exe']:
    raise ValueError('Peer process identity changed')
exe_hash = hashlib.sha256((proc / 'exe').read_bytes()).hexdigest()
if exe_hash != owner['executable_sha256']:
    raise ValueError('Peer executable digest changed')
data = log_path.read_bytes()
if identity() != (start, exe) or json.loads(owner_path.read_text()) != owner:
    raise ValueError('Peer ownership changed during observation')
count = sum(b'[GIN]' in line and b'POST' in line and b'/api/chat' in line
            for line in data.splitlines())
print(json.dumps({'pid':pid, 'proc_start_ticks':start, 'exe':exe,
    'executable_sha256':exe_hash, 'log_bytes':len(data),
    'log_sha256':hashlib.sha256(data).hexdigest(),
    'completed_api_chat_requests':count,
    'scope':'completed requests logged by this owned Ollama peer; not a network capture or proof of active provider execution',
    'observer_version':'ollama_gin_log_v1', 'provider_receipt_proven':False}))
"""
    source = "CONFIG_JSON=" + repr(json.dumps({"root": observer["root"], "runtime": RUNTIME})) + "\n" + code
    result = command(["docker", "exec", BENCH, "python3", "-c", source])
    return json.loads(result.stdout)


if __name__ == "__main__":
    print(json.dumps(counters(), indent=2))
