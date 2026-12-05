#!/usr/bin/env python3
"""V2-37: real native scrollbar drags over one configured, retained terminal.

Use run_journey.py --native-scrollbars --call journey_terminal_scrollbar:exercise
with --options '{"process_run_uuid":"UUID","terminal_asset":"assets/terminal-emulator-HASH.js"}'.
The operator owns the existing session and supplies the matching renderer asset.
This recipe never creates a process, sends input or stops a process. It blocks
non-reading op_* calls before the native bridge (public event streams are reads). Home/End affect only local reading.

The optional 14px CSS is a diagnostic aid for targeting Chromium's native thumb,
not product CSS or evidence of its default appearance. Screenshots capture the
current viewport directly; BrowserSession.capture would move the page to zero.
The normal recipe only captures the public Terminal reference at open and reads
its buffer outside the mouse gesture. It installs no scroll/render/write hooks.
The first native drag is fast on the newly selected emulator. diagnose enables
fine event observation and paced comparison; a failing fast trial still fails.
"""

import json
from pathlib import Path
from uuid import UUID


DIAGNOSTIC_CSS = """
.terminal-emulator .xterm-viewport::-webkit-scrollbar {
  width: 14px; background: #d3d3d3;
}
.terminal-emulator .xterm-viewport::-webkit-scrollbar-thumb {
  background: #555; border: 2px solid #d3d3d3;
}
"""

INSTALL = r"""async options => {
 const exports = await import(options.asset);
 const Terminal = Object.values(exports).flatMap(v => [v, v?.Terminal])
   .find(v => typeof v === 'function' && v.prototype?.open && v.prototype?.write);
 if (!Terminal) throw Error('Public xterm Terminal export absent');
 const nodeIds = new WeakMap(); let nextNode = 0;
 const probe = {instances: [], renders: 0, events: [],
   node: element => {if (!nodeIds.has(element)) nodeIds.set(element, ++nextNode); return nodeIds.get(element);}};
 const open = Terminal.prototype.open;
 Terminal.prototype.open = function(...args) {
   const result = open.apply(this, args);
   probe.instances.push(this);
   if (options.diagnostic) {
   this.onRender(() => { probe.renders++; probe.record('public-render', this); });
   this.onScroll(() => probe.record('public-scroll', this));
   this.element.querySelector('.xterm-viewport').addEventListener('scroll',
     () => probe.record('dom-scroll', this));
   probe.record('open:after', this);
   }
   return result;
 };

 probe.record = (name, terminal, extra = {}) => {
   try {
   const viewport = terminal.element?.querySelector('.xterm-viewport');
   const buffer = terminal.buffer.active;
   probe.events.push({time: performance.now(), name,
     id: probe.instances.indexOf(terminal),
     node: terminal.element ? probe.node(terminal.element) : null,
     connected: !!terminal.element?.isConnected,
     y: buffer.viewportY, base: buffer.baseY,
     domTop: viewport?.scrollTop ?? null,
     rect: viewport?.getBoundingClientRect().toJSON() ?? null, ...extra});
   } catch (error) { probe.events.push({time: performance.now(), name, observationError: String(error)}); }
   if (probe.events.length > 2000) probe.events.shift();
 };
 if (options.diagnostic) {
 for (const name of ['scrollToLine', 'scrollToBottom', 'reset', 'resize', 'dispose']) {
   const original = Terminal.prototype[name];
   if (!original) continue;
   Terminal.prototype[name] = function(...args) {
     probe.record(name + ':before', this, {args});
     const result = original.apply(this, args);
     probe.record(name + ':after', this);
     return result;
   };
 }
 const write = Terminal.prototype.write;
 Terminal.prototype.write = function(data, callback) {
   probe.record('write:before', this, {chars: data.length});
   return write.call(this, data, (...args) => {
     probe.record('write:parsed', this);
     callback?.(...args);
     probe.record('write:application-complete', this);
   });
 };
 }
 probe.snap = () => {
   const terminal = probe.instances.findLast(t => t.element?.getClientRects().length);
   if (!terminal) throw Error('Observed visible terminal instance absent');
   const element = terminal.element, host = element.closest('.terminal-emulator');
   const viewport = element.querySelector('.xterm-viewport');
   const rows = [...element.querySelectorAll('.xterm-rows > div')];
   const buffer = terminal.buffer.active;
   let start = buffer.viewportY;
   while (start > 0 && buffer.getLine(start)?.isWrapped) start--;
   let logicalText = '';
   for (let i = start; i < buffer.length; i++) {
     const line = buffer.getLine(i);
     if (i > start && !line?.isWrapped) break;
     logicalText += line?.translateToString(true) ?? '';
   }
   return {time: performance.now(), id: probe.instances.indexOf(terminal),
     node: probe.node(element), y: buffer.viewportY, base: buffer.baseY, cols: terminal.cols,
     domTop: viewport.scrollTop, domMax: viewport.scrollHeight - viewport.clientHeight,
     viewportClient: viewport.clientHeight, viewportScrollHeight: viewport.scrollHeight,
     rowHeight: rows[0]?.getBoundingClientRect().height,
     visible: rows.map(row => row.textContent).filter(text => text.trim()),
     logicalText, logicalStart: start, renders: probe.renders,
     focus: document.activeElement === host,
     scrollbarWidth: viewport.offsetWidth - viewport.clientWidth,
     bodyScrollY: scrollY, rect: viewport.getBoundingClientRect().toJSON()};
 };
 window.__terminalScrollbarProbe = probe;
}"""

FRAMES = r"""async count => {
 const samples = [];
 for (let frame = 0; frame < count; frame++) {
   await new Promise(requestAnimationFrame);
   samples.push({frame, ...window.__terminalScrollbarProbe.snap()});
 }
 return samples;
}"""


def _settled(page, receipt, name):
    frames = page.evaluate(FRAMES, receipt["settle_frame_count"])
    receipt[name] = frames
    last = frames[-1]
    assert last["visible"] and last["rowHeight"] > 0, last
    for sample in frames[-6:]:
        assert sample["y"] == last["y"], ("buffer did not settle", name, sample, last)
        assert abs(sample["domTop"] - last["domTop"]) <= 1, (name, sample, last)
    # Native thumb pixels may land between cells; xterm rounds to the nearest row.
    assert int(last["domTop"] / last["rowHeight"] + 0.5) == last["y"], last
    return last


def _drag(page, x, start_y, end_y, receipt, name, frame_count):
    trace = []
    receipt[name + "_gesture"] = trace

    def sample(phase, y):
        if frame_count:
            page.evaluate(FRAMES, frame_count)
        trace.append(
            page.evaluate(
                """point => {
              const probe = window.__terminalScrollbarProbe;
              const hit = document.elementFromPoint(point.x, point.y);
              return {phase: point.phase, pointer: {x:point.x,y:point.y},
                hit: hit ? {tag:hit.tagName, className:hit.className,
                  node:probe.node(hit), rect:hit.getBoundingClientRect().toJSON()} : null,
                snapshot:probe.snap()};
            }""",
                {"x": x, "y": y, "phase": phase},
            )
        )

    sample("before-hover", start_y)
    page.mouse.move(x, start_y)
    if frame_count:
        sample("before-down", start_y)
    page.mouse.down()
    if frame_count:
        sample("after-down", start_y)
    try:
        if frame_count:
            for step in range(1, 13):
                y = start_y + (end_y - start_y) * step / 12
                page.mouse.move(x, y)
                sample("held-move-" + str(step), y)
        else:
            page.mouse.move(x, end_y, steps=12)
    finally:
        page.mouse.up()
        sample("after-up", end_y)


def _old_anchor_restorations(events, initial_y, start_time, end_time):
    """Observe application calls that undo a native move to a new buffer row."""
    return [
        event
        for event in events
        if start_time <= event["time"] <= end_time
        and event["name"] == "scrollToLine:before"
        and event.get("args") == [initial_y]
        and event.get("y") != initial_y
    ]


def exercise(
    session,
    out,
    browser,
    url,
    process_run_uuid,
    terminal_asset,
    diagnostic_scrollbar=True,
    reflow_width=390,
    gesture_frame_count=0,
    compare_fast=False,
    diagnostic_events=False,
):
    """Observe an existing session; failures remain failures with a partial receipt."""
    UUID(process_run_uuid)
    asset = Path(terminal_asset)
    if asset.is_absolute() or ".." in asset.parts or asset.parts[:1] != ("assets",):
        raise ValueError(
            "terminal_asset must be a relative asset of the served renderer"
        )
    if type(diagnostic_scrollbar) is not bool:
        raise ValueError("diagnostic_scrollbar must be boolean")
    if type(reflow_width) is not int or reflow_width < 320:
        raise ValueError("reflow_width must be an integer >= 320")
    if reflow_width == session.page.viewport_size["width"]:
        raise ValueError("reflow_width must differ from the initial viewport width")
    if type(gesture_frame_count) is not int or not 0 <= gesture_frame_count <= 10:
        raise ValueError("gesture_frame_count must be an integer from 0 to 10")
    if type(compare_fast) is not bool:
        raise ValueError("compare_fast must be boolean")
    if type(diagnostic_events) is not bool:
        raise ValueError("diagnostic_events must be boolean")
    if not diagnostic_events and (compare_fast or gesture_frame_count):
        raise ValueError("Paced gestures and repeated trials belong to diagnose")
    page, out = session.page, Path(out)
    receipt = {
        "finding_id": "V2-37",
        "status": "running",
        "process_run_uuid": process_run_uuid,
        "read_only_backend": True,
        "terminal_asset": terminal_asset,
        "diagnostic_style": "native scrollbar 14px gray track/thumb; not product CSS"
        if diagnostic_scrollbar
        else None,
        "instrumentation": (
            "diagnostic public-method and render observation; delegation unchanged"
            if diagnostic_events
            else "public Terminal reference captured at open; no gesture-time hooks"
        ),
        "diagnostic_events": diagnostic_events,
        "settle_frame_count": 120 if diagnostic_events else 24,
        "first_native_gesture_fast": True,
        "gesture_frame_count": gesture_frame_count,
        "compare_fast": compare_fast,
        "blocked_commands": [],
    }

    def read_only(route):
        operation = route.request.post_data_json.get("command", "")
        event_reads = {"op_search_events", "op_subscribe_events"}
        if (
            operation.startswith("op_")
            and operation not in event_reads
            and not operation.startswith(
                ("op_read_", "op_list_", "op_get_", "op_inspect_")
            )
        ):
            receipt["blocked_commands"].append(operation)
            route.abort()
        else:
            route.fallback()

    page.route("**/.unleash-qa-ipc", read_only)
    try:
        command_line = browser.new_browser_cdp_session().send(
            "Browser.getBrowserCommandLine"
        )
        receipt["browser_command_line"] = command_line
        assert "--hide-scrollbars" not in command_line["arguments"], (
            "Launch Chromium with run_journey.py --native-scrollbars"
        )
        page.evaluate(
            INSTALL, {"asset": url + asset.as_posix(), "diagnostic": diagnostic_events}
        )
        session.tab("activity")
        combo = page.get_by_role("combobox", name="Session", exact=True)
        combo.fill(process_run_uuid)
        combo.press("ArrowDown")
        combo.press("Enter")
        panel = page.locator(".terminal-output-panel:visible")
        page.wait_for_function(
            "id => [...document.querySelectorAll('.terminal-output-panel')]"
            ".some(e => e.getClientRects().length && e.textContent.includes(id))",
            arg=process_run_uuid,
        )
        host = panel.locator(".terminal-emulator")
        host.wait_for(state="visible")
        page.wait_for_function(
            "() => window.__terminalScrollbarProbe.instances"
            ".some(t => t.element?.getClientRects().length && t.buffer.active.baseY > 0)"
        )
        if diagnostic_scrollbar:
            page.add_style_tag(content=DIAGNOSTIC_CSS)
        host.scroll_into_view_if_needed()
        host.focus()
        assert host.evaluate("e => e === document.activeElement")
        page.keyboard.press("Home")
        top = _settled(page, receipt, "home_frames")
        assert top["y"] == 0 and top["domTop"] <= 1, top
        assert top["scrollbarWidth"] >= 10, (
            "Native scrollbar has no measurable pointer target",
            top,
        )
        box = top["rect"]
        assert 0 <= box["y"] and box["bottom"] <= page.viewport_size["height"], box
        assert top["domMax"] > top["viewportClient"], (
            "Retained log needs enough history"
        )
        page.screenshot(path=str(out / "scrollbar-home.png"), full_page=False)

        x = box["right"] - top["scrollbarWidth"] / 2
        if compare_fast:
            receipt["fast_trials"] = []
            for trial in range(3):
                name = "fast_drag_" + str(trial)
                _drag(
                    page,
                    x,
                    box["y"] + 12,
                    box["y"] + box["height"] * 0.5,
                    receipt,
                    name,
                    0,
                )
                fast = _settled(page, receipt, name + "_frames")
                receipt["fast_trials"].append(
                    {
                        "trial": trial,
                        "moved": fast["y"] > top["y"],
                        "y": fast["y"],
                        "domTop": fast["domTop"],
                        "old_anchor_restorations": _old_anchor_restorations(
                            page.evaluate(
                                "() => window.__terminalScrollbarProbe.events"
                            ),
                            top["y"],
                            receipt[name + "_gesture"][0]["snapshot"]["time"],
                            fast["time"],
                        ),
                    }
                )
                host.focus()
                page.keyboard.press("Home")
                top = _settled(page, receipt, "home_after_fast_" + str(trial))
                assert top["y"] == 0 and top["domTop"] <= 1, top
                box = top["rect"]
                x = box["right"] - top["scrollbarWidth"] / 2
        _drag(
            page,
            x,
            box["y"] + 12,
            box["y"] + box["height"] * 0.5,
            receipt,
            "drag_down",
            gesture_frame_count,
        )
        down = _settled(page, receipt, "drag_down_frames")
        assert down["y"] > top["y"] and down["domTop"] > top["domTop"], down
        assert down["visible"] != top["visible"], "Drag must change rendered lines"
        page.screenshot(path=str(out / "scrollbar-down.png"), full_page=False)

        box = down["rect"]
        thumb_height = (
            box["height"] * down["viewportClient"] / down["viewportScrollHeight"]
        )
        thumb_y = (
            box["y"]
            + down["domTop"] / down["domMax"] * (box["height"] - thumb_height)
            + thumb_height / 2
        )
        _drag(
            page,
            x,
            thumb_y,
            box["y"] + thumb_height / 2 + 40,
            receipt,
            "drag_up",
            gesture_frame_count,
        )
        up = _settled(page, receipt, "drag_up_frames")
        assert up["y"] < down["y"] and up["domTop"] < down["domTop"], up
        assert up["visible"] != down["visible"], (
            "Reverse drag must change rendered lines"
        )
        page.screenshot(path=str(out / "scrollbar-up.png"), full_page=False)

        anchor = up["logicalText"]
        assert anchor, "Logical history anchor must be observable"
        page.set_viewport_size(
            {"width": reflow_width, "height": page.viewport_size["height"]}
        )
        reflow = _settled(page, receipt, "reflow_frames")
        assert reflow["logicalText"] == anchor, (
            "History anchor changed at reflow",
            up,
            reflow,
        )
        page.screenshot(path=str(out / "scrollbar-reflow.png"), full_page=False)
        host.scroll_into_view_if_needed()
        host.focus()
        page.keyboard.press("End")
        end = _settled(page, receipt, "return_end_frames")
        assert end["y"] == end["base"], end
        assert not receipt["blocked_commands"], receipt["blocked_commands"]
        assert not session.errors and not session.console_errors
        failed_trials = [
            trial
            for trial in receipt.get("fast_trials", [])
            if not trial["moved"] or trial["old_anchor_restorations"]
        ]
        receipt["status"] = "failed" if failed_trials else "passed"
        if failed_trials:
            receipt["failure"] = (
                "Native fast gesture did not persist or the application restored its old anchor"
            )
        return receipt
    except Exception as error:
        receipt.update(status="failed", failure=repr(error))
        page.screenshot(path=str(out / "scrollbar-failure.png"), full_page=False)
        raise
    finally:
        page.unroute("**/.unleash-qa-ipc", read_only)
        receipt["terminal_events"] = page.evaluate(
            "() => window.__terminalScrollbarProbe?.events ?? []"
        )
        receipt["pageerrors"] = session.errors
        receipt["console_errors"] = session.console_errors
        (out / "terminal-scrollbar-receipt.json").write_text(
            json.dumps(receipt, ensure_ascii=False, indent=2) + "\n"
        )


def diagnose(
    session,
    out,
    browser,
    url,
    process_run_uuid,
    terminal_asset,
    diagnostic_scrollbar=True,
    reflow_width=390,
):
    """Compare fast and RAF-paced native gestures without changing the product."""
    return exercise(
        session,
        out,
        browser,
        url,
        process_run_uuid,
        terminal_asset,
        diagnostic_scrollbar,
        reflow_width,
        gesture_frame_count=2,
        compare_fast=True,
        diagnostic_events=True,
    )
