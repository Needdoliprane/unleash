#!/usr/bin/env python3
"""F-01/F-04 against the production renderer, Rust bridge, daemon and real PTY.

Run exercise with a fresh BrowserSession before other journeys load secondary
spaces. Runtime mutation is limited to this fixture's settings and terminal.
"""
import json
from pathlib import Path
import time
import uuid

from browser_runtime import BENCH, CONFIG, PROJECT, RUNTIME, command, query, submit

MISSION = CONFIG.get("mission", "0de5eed0-0000-4000-8000-000000000003")
WITNESS = "ÉTÉ été 2027\nAAAA BBBB\n0123456789\nTerminal V2\n" + "".join(f"Ligne {i:03d} ASCII\n" for i in range(40))
PRODUCER = """import sys,time,select
from pathlib import Path
sys.stdout.write(Path(sys.argv[1]).read_text());sys.stdout.flush()
deadline=time.monotonic()+3
counter=0
while True:
    if time.monotonic()>=deadline:
        counter+=1
        print(f"FluxAutoV2 {counter:03d} ÉTÉ",flush=True)
        deadline=time.monotonic()+1.5
    if select.select([sys.stdin],[],[],.1)[0]:
        line=sys.stdin.readline()
        if not line: break
        print("Retour "+line.rstrip(),flush=True)
"""


GEOMETRY = r"""() => {
 const host = document.querySelector('.terminal-emulator');
 if (!host) throw new Error('Production xterm host absent');
 const rows = [...host.querySelectorAll('.xterm-rows > div')];
 const canvas = document.createElement('canvas'), ctx = canvas.getContext('2d');
 const measurements = rows.filter(row => row.textContent.trim()).map(row => {
   const box = row.getBoundingClientRect();
   const glyphs = [];
   const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
   while (walker.nextNode()) {
     const node = walker.currentNode, parent = node.parentElement;
     const style = getComputedStyle(parent);
     ctx.font = `${style.fontStyle} ${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
     let offset = 0;
     for (const char of node.textContent) {
       const range = document.createRange();
       range.setStart(node, offset); offset += char.length; range.setEnd(node, offset);
       const rect = range.getBoundingClientRect(), ink = ctx.measureText(char);
       glyphs.push({char, left:rect.left, right:rect.right, top:rect.top,
         bottom:rect.bottom, fontSize:parseFloat(style.fontSize),
         inkHeight:ink.actualBoundingBoxAscent + ink.actualBoundingBoxDescent});
     }
   }
   return {text:row.textContent, left:box.left, right:box.right,
     top:box.top, bottom:box.bottom, height:box.height, glyphs};
 });
 const overlapRows = measurements.slice(1).flatMap((row, i) =>
   row.top < measurements[i].bottom - .75 ? [[i,i+1]] : []);
 const clippedGlyphs = measurements.flatMap((row, i) => row.glyphs.flatMap((g, j) =>
   g.top < row.top - .75 || g.bottom > row.bottom + .75 ||
   g.left < row.left - .75 || g.right > row.right + .75 || g.inkHeight > row.height + .75
     ? [{row:i,index:j,glyph:g,box:row}] : []));
 const overlappingGlyphs = measurements.flatMap((row, i) => row.glyphs.slice(1).flatMap((g,j) =>
   g.left < row.glyphs[j].right - .75 ? [{row:i,left:j,right:j+1}] : []));
 const style = getComputedStyle(host), hostBox = host.getBoundingClientRect();
 return {fontSize:parseFloat(style.fontSize), lineHeight:parseFloat(style.lineHeight),
   viewportWidth:innerWidth, documentWidth:document.documentElement.scrollWidth,
   host:{left:hostBox.left,right:hostBox.right,width:hostBox.width,
     clientWidth:host.clientWidth,scrollWidth:host.scrollWidth},
   measurements, overlapRows, clippedGlyphs, overlappingGlyphs,
   styleNodes:host.querySelectorAll('style').length,
   scrollRegionFocusable:host.tabIndex === 0,
   bufferViewport:Number(host.dataset.terminalViewportY),bufferBase:Number(host.dataset.terminalBaseY),
   scroll:{top:host.querySelector('.xterm-viewport').scrollTop,
     max:host.querySelector('.xterm-viewport').scrollHeight-host.querySelector('.xterm-viewport').clientHeight}};
}"""


def wait_for(predicate, message, timeout=15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(.15)
    raise AssertionError(message)


def assets(page):
    return page.evaluate("() => performance.getEntriesByType('resource').map(e => e.name).filter(n => n.includes('/assets/'))")


def launch_terminal(socket, out=None):
    settings = query(socket, "ReadSettings", payload={"scope_kind":"user","scope_id":"default"})
    daemon = query(socket, "GetDaemonStatus")
    project = query(socket, "GetProject", PROJECT)
    root = project["primary_root_path"]
    assert root.startswith(str(Path(socket).parent.parent) + "/"), root
    filename = "terminal-v2-witness-" + uuid.uuid4().hex + ".txt"
    command(["docker","exec","-i",BENCH,"python3","-c",
        "import pathlib,sys;pathlib.Path(sys.argv[1]).write_text(sys.stdin.read())",
        str(Path(root) / filename)], stdin=WITNESS)
    previous = settings.get("extra_typed", {}).get("terminal_runtime")
    runtime = previous.copy() if previous else {
        "schema_version":1,"profiles":[],"max_hosts":2,"max_processes":2,
        "max_ptys":2,"lease_ttl_ms":60000}
    profiles = [p for p in runtime["profiles"] if p["profile_id"] != "terminal-v2"]
    runtime["profiles"] = profiles + [{"profile_id":"terminal-v2","version":1,
        "variables":{"LANG":"C.UTF-8","TERM":"xterm-256color"}}]
    configured = submit(socket,"SetSettings",daemon["authority_generation"],settings["revision"],
        {"scope_kind":"user","scope_id":"default","patch":{"terminal_runtime":runtime}})
    terminal_id = str(uuid.uuid4())
    launch = submit(socket,"AcquireTerminal",terminal_id,0,{
        "mission_id":MISSION,"invocation_id":None,"purpose_key":"gui-v2-terminal-"+terminal_id,
        "reuse_policy":"reuse_compatible","scope_id":PROJECT,
        "scope_revision":project["revision"],"worktree_id":None,
        "cwd":".","program":"/usr/bin/python3","arguments":["-u","-c",PRODUCER,filename],
        "environment_profile_id":"terminal-v2","pty":{"rows":24,"cols":80},
        "readiness":{"kind":"process_started","timeout_ms":10000}},PROJECT)
    if out is not None:
        Path(out,"terminal-acquisition.json").write_text(json.dumps({
            "terminal_id":terminal_id,"filename":str(Path(root)/filename),
            "configuration":configured,"launch":launch},ensure_ascii=False,indent=2)+"\n")
    def live():
        value = query(socket,"ListProcesses",PROJECT)
        rows = value if isinstance(value,list) else value.get("items",value.get("processes",[]))
        return next((p for p in rows if p.get("terminal_id")==terminal_id and p.get("state")=="live"),None)
    process = wait_for(live,"Fixture terminal did not become live")
    return {"terminal_id":terminal_id,"filename":str(Path(root)/filename),
        "process":process,"configuration":configured,"launch":launch}


def exercise(session, out, socket, url):
    out = Path(out)
    out.mkdir(parents=True,exist_ok=True)
    page = session.page
    page.wait_for_timeout(2200)
    initial_assets = assets(page)
    assert not any("terminal-emulator" in f or "code-editor" in f for f in initial_assets), initial_assets
    launched = launch_terminal(socket, out)
    receipt = {"finding_ids":["F-01","F-04"],"initial_assets":initial_assets,
        "fixture":launched,"geometry":[]}
    (out/"terminal-launch.json").write_text(json.dumps(launched,ensure_ascii=False,indent=2)+"\n")
    stopped = False
    gui_stop_attempted = False
    try:
        session.tab("overview")
        summary = page.get_by_text("État du système et activité détaillée",exact=True)
        summary.focus()
        summary.press("Enter")
        page.locator(".home-diagnostics .terminal-emulator").wait_for()
        page.wait_for_function("() => performance.getEntriesByType('resource').some(e => e.name.includes('terminal-emulator'))")
        after = assets(page)
        receipt["diagnostic_assets_loaded"] = [a for a in after if a not in initial_assets]
        assert any("terminal-emulator" in a for a in receipt["diagnostic_assets_loaded"])
        assert any("code-editor" in a for a in receipt["diagnostic_assets_loaded"])
        session.tab("activity")
        page.get_by_test_id("terminals-pty-input").wait_for(state="visible")
        page.get_by_test_id("terminals-pty-input").fill("TraceGUIV2")
        page.get_by_test_id("terminals-pty-input").press("Enter")
        terminal_id = launched["terminal_id"]
        logged = wait_for(lambda: (v if "TraceGUIV2" in v.get("text","") else None)
            if (v := query(socket,"ReadTerminalLog",PROJECT,{"terminal_id":terminal_id,"after_offset":0,"max_bytes":4096})) else None,
            "GUI terminal input not observed by real process-host")
        receipt["observed_input"] = logged
        # Output must appear without clicking refresh.
        page.wait_for_function("() => [...document.querySelectorAll('.xterm-rows')].some(e => e.textContent.includes('TraceGUIV2'))")
        page.locator(".terminal-emulator").focus()
        auto_counter = "() => Math.max(0,...[...document.querySelectorAll('.terminal-emulator .xterm-rows')].flatMap(e=>[...e.textContent.matchAll(/FluxAutoV2\\s+(\\d+)/g)].map(m=>Number(m[1]))))"
        counter_before = page.evaluate(auto_counter)
        receipt["spontaneous_counter_before"] = counter_before
        page.wait_for_function("before => Math.max(0,...[...document.querySelectorAll('.terminal-emulator .xterm-rows')].flatMap(e=>[...e.textContent.matchAll(/FluxAutoV2\\s+(\\d+)/g)].map(m=>Number(m[1])))) > before",arg=counter_before)
        receipt["spontaneous_output"] = {"before":counter_before,"after":page.evaluate(auto_counter)}
        print("F01 first spontaneous output visible; focus preserved",flush=True)
        assert page.locator(".terminal-emulator").evaluate("e=>e===document.activeElement")
        receipt["focus_preserved_during_spontaneous_output"] = True
        viewport = page.locator(".terminal-emulator .xterm-viewport")
        page.locator(".terminal-emulator").focus()
        page.keyboard.press("Home")
        page.wait_for_timeout(150)
        top_before = viewport.evaluate("e=>e.scrollTop")
        page.get_by_test_id("terminals-pty-input").fill("FluxEnHaut")
        page.get_by_test_id("terminals-pty-input").press("Enter")
        page.wait_for_timeout(1400)
        top_after = viewport.evaluate("e=>e.scrollTop")
        assert abs(top_after-top_before)<2, (top_before,top_after)
        receipt["scroll_top_preserved_during_flow"] = {"before":top_before,"after":top_after}
        page.locator(".terminal-emulator").focus()
        page.keyboard.press("End")
        page.wait_for_timeout(100)
        page.get_by_test_id("terminals-pty-input").fill("FluxEnBas ÉTÉ")
        page.get_by_test_id("terminals-pty-input").press("Enter")
        page.wait_for_function("() => [...document.querySelectorAll('.xterm-rows')].some(e=>e.textContent.includes('FluxEnBas'))")
        receipt["scroll_bottom_follows_flow"] = True
        receipt["keyboard_home_end_scroll"] = True
        exercise_geometry(session, receipt)
        receipt["measured_accented_glyphs"] = sum(g["char"] in "Éé" for m in receipt["geometry"] for r in m["measurements"] for g in r["glyphs"])
        assert receipt["measured_accented_glyphs"] > 0
        # Keyboard reaches the scrollable emulator, then its text equivalent.
        page.locator(".terminal-emulator").focus()
        page.keyboard.press("Tab")
        assert page.evaluate("() => document.activeElement?.textContent === 'Sortie en texte'"), "Named terminal region must lead to text mirror; see active_element_at_failure"
        page.keyboard.press("Enter")
        mirror = page.get_by_label("Journal textuel borné du terminal")
        assert "TraceGUIV2" in mirror.inner_text()
        session.tab("overview")
        page.wait_for_timeout(300)
        navigation_reads = lambda: sum(c.get("command") == "op_read_terminal_log" for c in session.bridge.calls)
        hidden_before = navigation_reads()
        page.wait_for_timeout(2200)
        receipt["inactive_view_queries"] = {"before":hidden_before,"after":navigation_reads()}
        assert hidden_before == navigation_reads()
        session.tab("activity")
        page.get_by_test_id("terminals-pty-input").wait_for(state="visible")
        stop_button = page.get_by_role("button",name="Arrêter le processus",exact=True)
        assert stop_button.is_enabled()
        stop_button.focus()
        gui_stop_attempted = True
        stop_button.press("Enter")
        def ended():
            v=query(socket,"ListProcesses",PROJECT)
            rows=v if isinstance(v,list) else v.get("items",v.get("processes",[]))
            return next((p for p in rows if p.get("terminal_id")==terminal_id and p.get("state") in ["exited","stopped"]),None)
        receipt["stop_observed"] = wait_for(ended,"StopProcess not observed as exited")
        stopped = True
        page.get_by_role("status",name="État de la session",exact=True).filter(has_text="Terminé").wait_for()
        assert stop_button.is_disabled()
        assert page.get_by_role("button",name="Libérer le contrôle",exact=True).is_disabled()
        assert page.get_by_test_id("terminals-pty-input").is_disabled()
        receipt["ended_controls_disabled_and_announced"] = True
        history_summary = page.get_by_text("Historique du terminal",exact=True)
        history_summary.focus();history_summary.press("Enter")
        history = history_summary.locator("..")
        assert "TraceGUIV2" in history.locator("pre").inner_text()
        assert history.get_by_role("button",name="Page suivante",exact=True).is_disabled()
        receipt["history_after_stop_same_terminal"] = True
        mirror_summary = page.get_by_text("Sortie en texte",exact=True)
        if mirror_summary.locator("..").get_attribute("open") is None:
            mirror_summary.focus();mirror_summary.press("Enter")
        exercise_disclosures_geometry(session, receipt)
        page.wait_for_timeout(1300)
        log_reads = lambda: sum(c.get("command") == "op_read_terminal_log" for c in session.bridge.calls)
        before_closed = log_reads()
        page.wait_for_timeout(2200)
        receipt["closed_terminal_queries"] = {"before":before_closed,"after":log_reads()}
        assert before_closed == log_reads(), receipt["closed_terminal_queries"]
        assert not session.errors,session.errors
        assert not session.console_errors,session.console_errors
        receipt["status"]="passed"
        return receipt
    except BaseException as error:
        receipt["failure"] = str(error)
        receipt["active_element_at_failure"] = page.evaluate("() => ({tag:document.activeElement?.tagName,text:document.activeElement?.textContent?.slice(0,200),html:document.activeElement?.outerHTML?.slice(0,1000)})")
        receipt["dom_at_failure"] = page.locator(".terminal-emulator").evaluate("e=>({text:e.querySelector('.xterm-rows')?.textContent,scrollTop:e.querySelector('.xterm-viewport')?.scrollTop,scrollHeight:e.querySelector('.xterm-viewport')?.scrollHeight,host:e.outerHTML})")
        session.capture("terminal-failure")
        raise
    finally:
        if not stopped:
            values=query(socket,"ListProcesses",PROJECT)
            rows=values if isinstance(values,list) else values.get("items",values.get("processes",[]))
            current=next((p for p in rows if p.get("terminal_id")==launched["terminal_id"]),None)
            if gui_stop_attempted:
                receipt["stop_final_observation"] = current
                receipt["stop_requires_reconciliation"] = bool(current and current.get("state")=="live")
            if current and current.get("state")=="live" and not gui_stop_attempted:
                receipt["cleanup_stop"]=submit(socket,"StopProcess",launched["terminal_id"],current["revision"],
                    {"terminal_id":launched["terminal_id"],"process_run_uuid":current["process_run_uuid"]},PROJECT)
        command(["docker","exec",BENCH,"python3","-c",
            "import pathlib,sys;pathlib.Path(sys.argv[1]).unlink(missing_ok=True)",launched["filename"]])
        (out/"terminal-bundle-receipt.json").write_text(json.dumps(receipt,ensure_ascii=False,indent=2)+"\n")


def exercise_shortcuts(session, out):
    page = session.page
    results = []
    destinations = ["overview", "workspaces", "agents", "conversations", "workflows", "skills", "knowledge", "activity", "reports", "settings"]
    for key, destination in zip("1234567890", destinations):
        page.evaluate("document.activeElement?.blur()")
        page.keyboard.press(key)
        page.locator(f'.workspace-grid[data-space="{destination}"]').wait_for()
        session.wait_view()
        assert page.locator("main").inner_text().strip()
        results.append({"key":key,"destination":destination,"content":True})
    page.reload(wait_until="domcontentloaded")
    session.wait_view()
    session.tab("reports")
    assert page.locator("main").inner_text().strip()
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    result = {"status":"passed","shortcuts":results,"reload_then_lazy_navigation":True}
    Path(out,"bundle-shortcuts.json").write_text(json.dumps(result,ensure_ascii=False,indent=2)+"\n")
    return result


def exercise_geometry(session, receipt):
    page = session.page
    for width in [320,390,768,1440]:
        page.set_viewport_size({"width":width,"height":1000})
        for theme in ["dark","light"]:
            if page.locator(".app-shell").get_attribute("data-theme") != theme:
                page.get_by_test_id("theme-toggle").click()
            for scale in [100,200]:
                page.evaluate("scale => {localStorage.setItem('unleash.gui.uiScale',String(scale));window.dispatchEvent(new CustomEvent('unleash:preferences-changed'));}",scale)
                page.wait_for_function("scale => document.documentElement.dataset.uiScale === String(scale)",arg=scale)
                page.wait_for_function("size => {const e=document.querySelector('.terminal-emulator .xterm-rows');return e && Math.abs(parseFloat(getComputedStyle(e).fontSize)-size)<.01;}",arg=15*scale/100)
                page.wait_for_timeout(120)
                page.locator(".terminal-emulator").scroll_into_view_if_needed()
                measure = page.evaluate(GEOMETRY)
                measure.update({"width":width,"theme":theme,"scale":scale})
                receipt["geometry"].append(measure)
                if width == 320 and theme == "dark" and scale == 200:
                    # Preserve the physical viewport used for the glyph measurement.
                    # The full-page capture below briefly scrolls the window to its top.
                    name = "terminal-320-dark-text200-viewport.png"
                    page.screenshot(path=str(session.out / name), animations="disabled")
                    measure["viewport_capture"] = name
                session.capture(f"terminal-{width}-{theme}-text{scale}")
                assert measure["measurements"], measure
                assert not measure["overlapRows"], measure
                assert not measure["clippedGlyphs"], measure
                assert not measure["overlappingGlyphs"], measure
                assert measure["fontSize"] == 15*scale/100,measure
                assert measure["documentWidth"] <= width,measure
                assert measure["styleNodes"] == 0,measure
                assert measure["scrollRegionFocusable"],measure
                if receipt.get("scroll_bottom_follows_flow"):
                    assert measure["bufferViewport"] == measure["bufferBase"], {"viewport":measure["bufferViewport"],"base":measure["bufferBase"],"dom":measure["scroll"]}


def exercise_network(session, out):
    page = session.page
    resources = "() => performance.getEntriesByType('resource').filter(e=>e.name.includes('/assets/')).map(e=>({name:e.name,encodedBytes:e.encodedBodySize,transferBytes:e.transferSize}))"
    initial = page.evaluate(resources)
    assert not any("terminal-emulator" in e["name"] or "code-editor" in e["name"] for e in initial)
    summary=page.get_by_text("État du système et activité détaillée",exact=True)
    summary.focus();summary.press("Enter")
    page.wait_for_function("() => performance.getEntriesByType('resource').some(e=>e.name.includes('code-editor'))")
    page.wait_for_timeout(150)
    after=page.evaluate(resources)
    names={e["name"] for e in initial}
    opened=[e for e in after if e["name"] not in names]
    assert any("terminal-emulator" in e["name"] for e in opened)
    result={"status":"passed","initial":initial,"diagnostics_opened":opened,
        "initial_encoded_bytes":sum(e["encodedBytes"] for e in initial),
        "diagnostics_added_encoded_bytes":sum(e["encodedBytes"] for e in opened)}
    Path(out,"bundle-network.json").write_text(json.dumps(result,ensure_ascii=False,indent=2)+"\n")
    return result


def exercise_disclosures_geometry(session, receipt):
    """Both retained text disclosures stay inside the page; long lines scroll locally."""
    page=session.page
    receipt["open_disclosures_geometry"]=[]
    history=page.get_by_text("Historique du terminal",exact=True).locator("..")
    for width in [320,1440]:
        page.set_viewport_size({"width":width,"height":1000})
        for theme in ["dark","light"]:
            if page.locator(".app-shell").get_attribute("data-theme")!=theme:
                page.get_by_test_id("theme-toggle").click()
            for scale in [100,200]:
                page.evaluate("scale=>{localStorage.setItem('unleash.gui.uiScale',String(scale));window.dispatchEvent(new CustomEvent('unleash:preferences-changed'));}",scale)
                page.wait_for_function("n=>document.querySelector('.terminal-emulator')?.dataset.terminalFontSize===String(n)",arg=15*scale/100)
                page.wait_for_timeout(120)
                measure=page.evaluate("()=>({viewport:innerWidth,documentWidth:document.documentElement.scrollWidth})")
                measure.update(width=width,theme=theme,scale=scale)
                receipt["open_disclosures_geometry"].append(measure)
                session.capture(f"terminal-disclosures-{width}-{theme}-text{scale}")
                assert measure["documentWidth"]<=width,measure
                if width==320 and scale==200:
                    mirror=page.get_by_label("Journal textuel borné du terminal")
                    mirror.evaluate("e=>e.scrollTop=0");mirror.focus();page.keyboard.press("End");page.wait_for_timeout(200)
                    top=mirror.evaluate("e=>e.scrollTop")
                    assert top>0,"Text mirror must remain readable by keyboard inside its own scroll region"
                    measure["mirror_keyboard_scroll"]=top
                    page.keyboard.press("Home");page.wait_for_timeout(100)
                    pre=history.locator("pre")
                    if pre.evaluate("e=>e.scrollWidth>e.clientWidth"):
                        pre.evaluate("e=>e.scrollLeft=0")
                        pre.focus();page.keyboard.press("ArrowRight");page.wait_for_timeout(200)
                        after=pre.evaluate("e=>e.scrollLeft")
                        assert after>0,"Long history lines must remain reachable by keyboard inside their own scroll region"
                        measure["long_line_keyboard_scroll"]=after
