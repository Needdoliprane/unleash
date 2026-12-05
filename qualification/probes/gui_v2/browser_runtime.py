#!/usr/bin/env python3
"""Chromium against the production renderer and the real Rust GUI/daemon boundary.

No IPC result or application data is fabricated here. Only the Tauri native
transport is replaced with a stdio call into the production GuiAppState.
"""
import collections
import contextlib
import functools
import hashlib
import http.server
import itertools
import json
import os
from pathlib import Path
from queue import Queue
import subprocess
from threading import Lock, Thread
import time

# Configuration belongs to the qualification operator, never to the product.
CONFIG = json.loads(os.environ.get("UNLEASH_GUI_QA_CONFIG_JSON", "{}"))
if os.environ.get("UNLEASH_GUI_QA_CONFIG"):
    CONFIG = {**json.loads(Path(os.environ["UNLEASH_GUI_QA_CONFIG"]).read_text()), **CONFIG}
BINARY_MANIFEST = None
if CONFIG.get("binary_manifest"):
    manifest_path = Path(CONFIG["binary_manifest"])
    BINARY_MANIFEST = json.loads(manifest_path.read_text())
    manifest_bin = BINARY_MANIFEST["runtime_bin_dir"]
    if CONFIG.get("bin", manifest_bin) != manifest_bin:
        raise ValueError("Configured bin disagrees with binary_manifest")
    CONFIG["bin"] = manifest_bin
    if "bridge" not in CONFIG:
        CONFIG["bridge"] = str(Path(manifest_bin) / BINARY_MANIFEST["bridge_binary_relativepath"])
RTK = CONFIG.get("rtk", "/opt/homebrew/bin/rtk")
PATH = CONFIG.get("path", f"/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin:{Path.home()}/.local/bin")
BENCH = CONFIG.get("bench", "")
RUNTIME = CONFIG.get("runtime", "")
ARTIFACTS = Path(CONFIG.get("evidence_root", ".")).resolve()
DIST = Path(CONFIG.get("dist", "apps/gui-renderer/dist")).resolve()
BIN = CONFIG.get("bin", "")
BRIDGE = CONFIG.get("bridge", f"{BIN}/examples/gui_qualification_bridge")
PROJECT = CONFIG.get("project", "0de5eed0-0000-4000-8000-000000000001")

def require_runtime_config():
    missing = [key for key in ("bench", "bin", "runtime", "evidence_root") if not CONFIG.get(key)]
    if missing:
        raise RuntimeError("Qualification configuration missing: " + ", ".join(missing))


INIT = r"""(() => {
 const callbacks = new Map(); let id = 0; let poller;
 async function drain() {
   try {
     const res = await fetch('/.unleash-qa-events', {cache:'no-store'});
     for (const {channel, envelope} of await res.json()) callbacks.get(channel)?.(envelope);
   } finally {
     poller = callbacks.size ? setTimeout(drain, 100) : undefined;
   }
 }
 Object.defineProperty(window, '__TAURI_INTERNALS__', {value:{
   async invoke(command, args) {
     const raw = args?.channel?.toJSON?.() ?? args?.channel;
     const channel = typeof raw === 'string' ? Number(raw.split(':').at(-1)) : null;
     const response = await fetch('/.unleash-qa-ipc', {method:'POST',
       headers:{'Content-Type':'application/json'},
       body:JSON.stringify({command, input:args?.input ?? {}, channel})});
     const result = await response.json();
     if (!result.ok) throw result.error;
     return result.value;
   },
   transformCallback(callback) {
     callbacks.set(++id, callback);
     if (!poller) poller = setTimeout(drain, 10);
     return id;
   },
   unregisterCallback(id) { callbacks.delete(id); }
 }});
})();"""


def command(args, *, stdin=None, timeout=30, check=True):
    result = subprocess.run([RTK, "proxy", *map(str, args)],
        input=stdin, text=True, capture_output=True, timeout=timeout,
        env={**os.environ, "PATH": PATH})
    if check and result.returncode:
        raise RuntimeError(f"Command failed ({result.returncode}): {args}: {result.stderr[-1800:]}")
    return result


def cli(socket, *args, payload=None):
    require_runtime_config()
    argv = ["docker", "exec", "-i", BENCH, f"{BIN}/unleash", "--json", "--socket", socket, *args]
    if payload is not None:
        argv += ["--payload", "@/dev/stdin"]
    result = command(argv, stdin=json.dumps(payload) if payload is not None else None)
    return json.loads(result.stdout)


def query(socket, name, project=None, payload=None):
    args = ["op", "query", name]
    if project:
        args += ["--project", project]
    return cli(socket, *args, payload=payload or {})["result"]


def submit(socket, name, aggregate, revision, payload, project=None):
    args = ["op", "command", name, "--aggregate", aggregate,
            "--expected-revision", str(revision)]
    if project:
        args += ["--project", project]
    return cli(socket, *args, payload=payload)


class NativeBridge:
    def __init__(self, socket, log):
        require_runtime_config()
        self.socket = socket
        self.stderr = Path(log).open("w")
        self.proc = subprocess.Popen([RTK, "proxy", "docker", "exec", "-i", BENCH,
            BRIDGE, socket], stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=self.stderr, env={"PATH": PATH},
            text=True, bufsize=1)
        self.serial = itertools.count(1)
        self.responses = Queue()
        self.pending = collections.deque()
        self.calls = []
        self.notifications = []
        self.lock = Lock()
        self.request_lock = Lock()
        self.reader_error = None
        self.reader = Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        try:
            for line in self.proc.stdout:
                frame = json.loads(line)
                if "channel" in frame:
                    with self.lock:
                        self.pending.append(frame)
                        self.notifications.append(frame)
                else:
                    self.responses.put(frame)
        except Exception as error:
            self.reader_error = repr(error)
        finally:
            self.responses.put(None)

    def call(self, command_name, inputs=None, channel=None):
        with self.request_lock:
            call_id = next(self.serial)
            started = time.monotonic()
            self.proc.stdin.write(json.dumps({"id":call_id, "command":command_name,
                "input":inputs or {}, "channel":channel}) + "\n")
            self.proc.stdin.flush()
            frame = self.responses.get(timeout=40)
            if frame is None or frame.get("id") != call_id:
                raise RuntimeError(f"Bridge response missing/out of order for {call_id}: {self.reader_error}")
            self.calls.append({"command":command_name, "input":inputs or {},
                "elapsed_ms":round((time.monotonic()-started)*1000, 3), "response":frame})
            return frame

    def visit(self, route, base):
        request = route.request
        if request.url == base + ".unleash-qa-ipc" and request.method == "POST":
            args = request.post_data_json
            route.fulfill(json=self.call(args["command"], args.get("input"), args.get("channel")))
        elif request.url == base + ".unleash-qa-events":
            with self.lock:
                pending = list(self.pending)
                self.pending.clear()
            route.fulfill(json=pending)
        elif request.url.startswith(base):
            route.continue_()
        else:
            route.abort()

    def finish(self):
        try:
            self.proc.stdin.close()
        except BrokenPipeError:
            pass
        try:
            self.proc.wait(8)
        except subprocess.TimeoutExpired:
            self.proc.terminate()
            self.proc.wait(5)
        self.reader.join(1)
        self.stderr.close()


class QuietServer(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *_):
        pass


@contextlib.contextmanager
def serve(dist=DIST):
    if not (dist / "index.html").is_file():
        raise RuntimeError(f"Production bundle missing at {dist}")
    handler = functools.partial(QuietServer, directory=str(dist))
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    thread = Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}/"
    finally:
        server.shutdown()
        server.server_close()
        thread.join(2)


class BrowserSession:
    def __init__(self, browser, url, socket, out, *, width=1440, theme="light", scale=100, navigation_version="v2"):
        self.out = Path(out)
        self.out.mkdir(parents=True, exist_ok=True)
        self.context = browser.new_context(viewport={"width":width,"height":1000},
            color_scheme=theme, reduced_motion="reduce")
        self.bridge = NativeBridge(socket, self.out / "bridge.log")
        self.context.add_init_script(INIT)
        self.context.add_init_script(f"localStorage.setItem('unleash.gui.uiScale', '{scale}');")
        self.context.route("**/*", lambda route: self.bridge.visit(route, url))
        self.page = self.context.new_page()
        self.page.set_default_timeout(10000)
        self.errors = []
        self.console_errors = []
        self.page.on("pageerror", lambda e: self.errors.append(str(e)))
        self.page.on("console", lambda m: self.console_errors.append(m.text) if m.type == "error" else None)
        self.width, self.theme, self.scale = width, theme, scale
        self.navigation_version = navigation_version
        try:
            self.page.goto(url, wait_until="domcontentloaded")
            self.page.wait_for_function("() => document.body.innerText.includes('Connexion locale · connecté')")
            shell = self.page.locator(".app-shell")
            if shell.get_attribute("data-theme") != theme:
                self.page.get_by_test_id("theme-toggle").click()
            assert shell.get_attribute("data-theme") == theme
        except BaseException:
            self.close()
            raise

    def tab(self, key):
        if key == "automations" and self.navigation_version == "v2":
            self.tab("workflows")
            self.page.locator("main").get_by_role("button", name="Automatisations", exact=True).click()
            self.wait_view()
            return
        target = self.page.locator(f"#space-tab-{key}")
        if not target.is_visible():
            menu = self.page.get_by_role("button", name="Menu de navigation", exact=True)
            if menu.count():
                menu.click()
        target.focus()
        target.press("Enter")
        self.page.locator(f"#space-panel-{key}").wait_for(state="visible")
        self.wait_view()

    def wait_view(self):
        self.page.wait_for_function("""() => {
          const main=document.querySelector('main');
          return !!main?.innerText.trim()&&!/Ouverture de l[’']espace/.test(main.innerText);
        }""")
        self.page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")

    def capture_viewport(self, name):
        """Keep the current scroll position while recording the visible controls."""
        self.page.screenshot(path=str(self.out / f"{name}.png"), animations="disabled", full_page=False)

    def capture(self, name):
        scroll = self.page.evaluate("({x:scrollX,y:scrollY})")
        self.page.evaluate("window.scrollTo(0,0)")
        self.page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
        try:
            self.page.screenshot(path=str(self.out / f"{name}.png"), animations="disabled", full_page=True)
        finally:
            self.page.evaluate("point=>window.scrollTo(point.x,point.y)", scroll)

    def close(self):
        (self.out / "exchanges.json").write_text(json.dumps({"calls":self.bridge.calls,
            "notifications":self.bridge.notifications, "pageerrors":self.errors,
            "console_errors":self.console_errors}, ensure_ascii=False, indent=2)+"\n")
        try:
            self.context.close()
        finally:
            self.bridge.finish()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()


def dist_hashes(dist=DIST):
    return {str(p.relative_to(dist)):hashlib.sha256(p.read_bytes()).hexdigest()
        for p in sorted(dist.rglob("*")) if p.is_file()}


def runtime_evidence(socket):
    require_runtime_config()
    code = r'''import hashlib,json,pathlib,sys
root=pathlib.Path(sys.argv[1])
owner=json.loads((root/'owner.json').read_text())
ready=json.loads((root/'ready.json').read_text())
proc=pathlib.Path('/proc')/str(owner['pid'])
print(json.dumps({'owner':owner,'ready':ready,
 'served_binary_sha256':hashlib.sha256((proc/'exe').read_bytes()).hexdigest(),
 'disk_binary_sha256':hashlib.sha256(pathlib.Path(owner['binary']).read_bytes()).hexdigest(),
 'process_start_identity':{'pid':owner['pid'],
   'start_ticks':(proc/'stat').read_text().rsplit(')',1)[1].split()[19],
   'boot_id':pathlib.Path('/proc/sys/kernel/random/boot_id').read_text().strip()}}))
'''
    socket_path=Path(socket)
    if socket_path.name!="daemon.sock" or socket_path.parent.name!="rdv":
        raise RuntimeError("Unexpected qualification socket layout")
    runtime_root=socket_path.parent.parent
    if ".." in runtime_root.parts or not runtime_root.is_relative_to(Path(RUNTIME)):
        raise RuntimeError("Qualification socket is outside the owned runtime scope")
    data=json.loads(command(["docker","exec",BENCH,"python3","-c",code,str(runtime_root)]).stdout)
    if data["ready"]["socket_path"]!=socket:
        raise RuntimeError("Requested socket does not belong to the recorded runtime")
    data["observed_status"]=query(socket,"GetDaemonStatus")
    if data["observed_status"]["daemon_instance_id"]!=data["ready"]["daemon_instance_id"]:
        raise RuntimeError("Recorded runtime instance has changed, reconcile ownership")
    data["binary_manifest"] = BINARY_MANIFEST
    data["qualification_inputs"] = {"bench": BENCH, "bin": BIN, "bridge": BRIDGE, "runtime": RUNTIME}
    hash_code = "import hashlib,json,pathlib,sys; print(json.dumps({p:hashlib.sha256(pathlib.Path(p).read_bytes()).hexdigest() for p in sys.argv[1:]}))"
    data["tool_binary_sha256"] = json.loads(command(["docker","exec",BENCH,"python3","-c",hash_code,f"{BIN}/unleash",BRIDGE]).stdout)
    if BINARY_MANIFEST is not None:
        expected = BINARY_MANIFEST["binary_sha256"]
        actual = {"unleashd": data["served_binary_sha256"], "unleash": data["tool_binary_sha256"][f"{BIN}/unleash"]}
        bridge_relative = str(Path(BRIDGE).relative_to(BIN))
        actual[bridge_relative] = data["tool_binary_sha256"][BRIDGE]
        if any(expected.get(name) != digest for name,digest in actual.items()):
            raise RuntimeError("Served daemon, CLI or bridge does not match binary_manifest")
    return data


def close_browser(browser, timeout=15):
    """Close this owned Chromium through CDP and observe transport disconnection."""
    import asyncio
    if not browser.is_connected():
        return {"status":"already_disconnected","browser_disconnected":True}
    async def close():
        session=await browser._impl_obj.new_browser_cdp_session()
        processes=await session.send("SystemInfo.getProcessInfo")
        pid=next((int(p["id"]) for p in processes["processInfo"] if p["type"]=="browser"),None)
        error=None
        try:
            await session.send("Browser.close")
        except Exception as failure:
            error=repr(failure)
        while browser.is_connected():
            await asyncio.sleep(.02)
        return {"status":"closed","method":"CDP Browser.close","browser_disconnected":True,
                "browser_pid":pid,"close_request_error":error}
    try:
        result=browser._sync(asyncio.wait_for(close(),timeout=timeout))
    except TimeoutError:
        return {"status":"close_timeout","timeout_seconds":timeout,
                "note":"Measurement results remain separate from this browser cleanup failure."}
    if result["browser_pid"] is not None:
        deadline=time.monotonic()+2
        while time.monotonic()<deadline:
            probe=command(["/bin/ps","-p",str(result["browser_pid"]),"-o","pid="],check=False)
            if probe.returncode==1:
                result["os_process_absent"]=True
                break
            time.sleep(.025)
        else:
            result["os_process_absent"]=False
    return result


def observe_chat_dispatch(socket, conversation_id):
    """Read a durable broker dispatch for a running turn in an owned synthetic ledger.

    This is a test oracle for durable dispatch intent, not proof of provider receipt.
    It never reads decisions, prompts, model output or private capability material.
    """
    import uuid
    uuid.UUID(conversation_id)
    socket_path=Path(socket)
    root=socket_path.parent.parent
    if (socket_path.name!="daemon.sock" or socket_path.parent.name!="rdv" or
        ".." in root.parts or not root.is_relative_to(Path(RUNTIME))):
        raise RuntimeError("Dispatch observer is restricted to the owned fixture runtime")
    code=r'''import json,pathlib,sqlite3,sys,time
root=pathlib.Path(sys.argv[1]);conversation=sys.argv[2]
db=root/'data'/'unleash-authority.db'
if not db.resolve().is_relative_to(root.resolve()):raise SystemExit('Fixture database escaped owned root')
connection=sqlite3.connect('file:'+str(db)+'?mode=ro',uri=True)
connection.execute('pragma query_only=on');connection.row_factory=sqlite3.Row
row=connection.execute("""select t.turn_id,t.conversation_id,t.invocation_id,t.action_id,
    t.state,t.started_at_ms,b.dispatch_id,b.authority_generation,b.daemon_epoch,b.fence
    from conversation_turns t join broker_dispatches b on b.action_id=t.action_id
    where t.conversation_id=? and t.state='running' and t.cancel_requested=0
    order by t.created_at_ms desc limit 1""",(conversation,)).fetchone()
result=None if row is None else {**dict(row),'observed_at_ms':int(time.time()*1000),
    'observation_kind':'durable_broker_dispatch','provider_receipt_proven':False}
connection.close();print(json.dumps(result))
'''
    return json.loads(command(["docker","exec",BENCH,"python3","-c",code,str(root),conversation_id]).stdout)
