#!/usr/bin/env python3
"""V2-37: real native scrollbar drags over one configured, retained terminal.

Use run_journey.py --native-scrollbars --call journey_terminal_scrollbar:exercise
with --options '{"process_run_uuid":"UUID","terminal_asset":"assets/terminal-emulator-HASH.js"}'.
The operator owns the existing session and supplies the matching renderer asset.
This recipe never creates a process, sends input or stops a process. It blocks
non-query op_* calls before the native bridge. Home/End affect only local reading.

The optional 14px CSS is a diagnostic aid for targeting Chromium's native thumb,
not product CSS or evidence of its default appearance. Screenshots capture the
current viewport directly; BrowserSession.capture would move the page to zero.
Only public xterm open/buffer/render APIs are observed; rendering is not delayed.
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

INSTALL = r"""async asset => {
 const exports = await import(asset);
 const Terminal = Object.values(exports).flatMap(v => [v, v?.Terminal])
   .find(v => typeof v === 'function' && v.prototype?.open && v.prototype?.write);
 if (!Terminal) throw Error('Public xterm Terminal export absent');
 const probe = {instances: [], renders: 0};
 const open = Terminal.prototype.open;
 Terminal.prototype.open = function(...args) {
   const result = open.apply(this, args);
   probe.instances.push(this);
   this.onRender(() => { probe.renders++; });
   return result;
 };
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
   return {y: buffer.viewportY, base: buffer.baseY, cols: terminal.cols,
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
    frames = page.evaluate(FRAMES, 120)
    receipt[name] = frames
    last = frames[-1]
    assert last["visible"] and last["rowHeight"] > 0, last
    for sample in frames[-6:]:
        assert sample["y"] == last["y"], ("buffer did not settle", name, sample, last)
        assert abs(sample["domTop"] - last["domTop"]) <= 1, (name, sample, last)
    # Native thumb pixels may land between cells; xterm rounds to the nearest row.
    assert int(last["domTop"] / last["rowHeight"] + 0.5) == last["y"], last
    return last


def _drag(page, x, start_y, end_y):
    page.mouse.move(x, start_y)
    page.mouse.down()
    try:
        page.mouse.move(x, end_y, steps=12)
    finally:
        page.mouse.up()


def exercise(
    session,
    out,
    browser,
    url,
    process_run_uuid,
    terminal_asset,
    diagnostic_scrollbar=True,
    reflow_width=390,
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
        "instrumentation": "public xterm open delegated unchanged; buffer/render observation",
        "blocked_commands": [],
    }

    def read_only(route):
        operation = route.request.post_data_json.get("command", "")
        if operation.startswith("op_") and not operation.startswith(
            ("op_read_", "op_list_", "op_get_", "op_inspect_")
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
        page.evaluate(INSTALL, url + asset.as_posix())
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
        _drag(page, x, box["y"] + 12, box["y"] + box["height"] * 0.5)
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
        _drag(page, x, thumb_y, box["y"] + thumb_height / 2 + 40)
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
        receipt["status"] = "passed"
        return receipt
    except Exception as error:
        receipt.update(status="failed", failure=repr(error))
        page.screenshot(path=str(out / "scrollbar-failure.png"), full_page=False)
        raise
    finally:
        page.unroute("**/.unleash-qa-ipc", read_only)
        receipt["pageerrors"] = session.errors
        receipt["console_errors"] = session.console_errors
        (out / "terminal-scrollbar-receipt.json").write_text(
            json.dumps(receipt, ensure_ascii=False, indent=2) + "\n"
        )
