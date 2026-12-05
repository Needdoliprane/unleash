"""Read-only before/after journeys for narrow layouts and top-bar context."""
from collections import Counter
import hashlib
import json
from pathlib import Path
import re

from playwright.sync_api import expect
from browser_measure import measure
from browser_runtime import PROJECT, query
from journey_dashboard_review import _team_activity_metrics
from journey_profiles_reports import choose_project, rows
from journey_topbar_overview import choose


def _position(locator):
    if not locator.count():
        return None
    return locator.evaluate("el => { const r=el.getBoundingClientRect(); return {y:r.top+scrollY,height:r.height,text:el.innerText}; }")


def _label_visibility(locator):
    return locator.evaluate("""el => {
        const style=getComputedStyle(el), box=el.getBoundingClientRect();
        const range=document.createRange(); range.selectNodeContents(el);
        const rects=[...range.getClientRects()].filter(r=>r.width&&r.height);
        return {text:el.textContent, lineClamp:style.webkitLineClamp, overflow:style.overflow,
            lineHeight:style.lineHeight, boxHeight:box.height, scrollHeight:el.scrollHeight,
            clientHeight:el.clientHeight,
            textLines:new Set(rects.map(r=>Math.round(r.top*10))).size,
            textWithinBox:rects.every(r=>r.top>=box.top-1&&r.bottom<=box.bottom+1)};
    }""")


def _identity_marker(summary):
    return summary.evaluate("""el => {
        const bounds=el.getBoundingClientRect();
        const title=el.querySelector('strong');
        const range=document.createRange(); range.selectNodeContents(title);
        const first=[...range.getClientRects()].find(r=>r.width&&r.height);
        const markers=el.querySelectorAll(':scope > .workflow-run-identity-marker');
        const marker=markers[0], box=marker?.getBoundingClientRect();
        return {listStyle:getComputedStyle(el.closest('li')).listStyleType,
            summaryStyle:getComputedStyle(el).listStyleType, markerCount:markers.length,
            markerHidden:marker?.getAttribute('aria-hidden') ?? null,
            markerTransform:marker ? getComputedStyle(marker).transform : null,
            markerCenterY:box ? (box.top+box.bottom)/2-bounds.top : null,
            markerRight:box ? box.right-bounds.left : null,
            firstLineLeft:first.left-bounds.left, firstLineTop:first.top-bounds.top,
            firstLineBottom:first.bottom-bounds.top, lineHeight:parseFloat(getComputedStyle(title).lineHeight)};
    }""")


def _check_identity_marker(states):
    for geometry in states.values():
        assert geometry["listStyle"] == geometry["summaryStyle"] == "none", geometry
        assert geometry["markerCount"] == 1 and geometry["markerHidden"] == "true", geometry
        assert geometry["firstLineTop"] < geometry["lineHeight"] / 2, geometry
        assert geometry["firstLineTop"] - 1 <= geometry["markerCenterY"] <= geometry["firstLineBottom"] + 1, geometry
        assert geometry["markerRight"] <= geometry["firstLineLeft"] + 1, geometry
    assert states["closed"]["markerTransform"] != states["open"]["markerTransform"], states


def _team_invocation_counts(session, out, team, project):
    title = '[title="Exécutions visibles parmi les 100 entrées chargées"]'
    strategist = team.get_by_role("button", name=re.compile(r"^Inspecter Stratège 1 — "))
    expect(strategist.locator(title)).to_be_visible()
    strategist_id = strategist.get_attribute("data-agent-id")
    reads = [
        call for call in session.bridge.calls
        if call["command"] == "op_list_invocations" and call["input"]["project_id"] == project
        and call["input"]["payload"] == {"page_size": 100} and call["response"]["ok"]
    ]
    assert reads, "Team counters require a successful public ListInvocations call"
    items = reads[-1]["response"]["value"]["result"]["items"]
    counts = Counter(item["agent_id"] for item in items)
    cards = team.locator(f"[data-agent-id] {title}").evaluate_all("""nodes => nodes.map(node => {
        const card=node.closest('[data-agent-id]');
        return {id:card.dataset.agentId, name:card.querySelector('strong').textContent,
                seen:node.textContent.trim()};
    })""")
    for card in cards:
        count = counts[card["id"]]
        card["count"] = count
        card["expected"] = ("Aucune exécution chargée" if count == 0 else
                            "1 exécution chargée" if count == 1 else f"{count} exécutions chargées")
    result = {"list_invocations_page_size": 100, "items": len(items), "cards": cards,
              "strategist": next(card for card in cards if card["id"] == strategist_id)}
    strategist.scroll_into_view_if_needed()
    session.capture_viewport("missions-strategist-invocations")
    (Path(out) / "mission-team-invocation-labels.json").write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    assert result["strategist"]["count"] == 1 and any(card["count"] == 0 for card in cards), result
    differing = [card for card in cards if card["seen"] != card["expected"]]
    assert not differing, differing
    return result


def _toggle(details, opened):
    summary = details.locator(":scope > summary")
    summary.focus()
    summary.press("Enter")
    if opened:
        expect(details).to_have_attribute("open", "")
    else:
        expect(details).not_to_have_attribute("open", "")
    expect(summary).to_be_focused()


def _fixture(socket, project, operations):
    values = {operation: query(socket, operation, project, payload) for operation, payload in operations}
    return hashlib.sha256(json.dumps(values, sort_keys=True).encode()).hexdigest()


def _finish(session, out, name, result, baseline):
    result["geometry"] = measure(session.page)
    geometry = result["geometry"]
    assert geometry["scrollWidth"] <= geometry["innerWidth"] + 1, geometry["scrollWidth"]
    overflow = geometry["overflow"]
    if "scrollable_graph" in result:
        # A graph whose scroll container fits is allowed to hold off-screen nodes.
        contained = result["scrollable_graph"]["nodeRects"]
        overflow = [item for item in overflow if item["tag"] != "BUTTON" or item["rect"] not in contained]
    assert not overflow, overflow
    assert not result["geometry"]["topbarOverlaps"], result["geometry"]["topbarOverlaps"]
    assert not result["geometry"]["contrastFailures"], result["geometry"]["contrastFailures"]
    result["business_commands"] = [
        call["command"]
        for call in session.bridge.calls
        if {"aggregate_id", "expected_revision"} <= call["input"].keys()
    ]
    assert not result["business_commands"] and not session.errors and not session.console_errors
    result.update(status="passed", pageerrors=session.errors, console_errors=session.console_errors)
    if baseline:
        before = json.loads(Path(baseline).read_text())
        before = before.get("observation", before)
        assert before["fixture"] == result["fixture"], "Public fixture differs from baseline"
        for key in ("viewportWidth", "viewportHeight", "rootFont"):
            assert before["initial"][key] == result["initial"][key], key
        result["deltas"] = {key: result["initial"][key] - before["initial"][key]
                            for key in ("pageHeight", "usefulY")}
        if result["mode"] == "enforced" and name in ("mobile-missions", "mobile-runs"):
            assert result["deltas"]["usefulY"] < 0, result["deltas"]
    (Path(out) / f"{name}.json").write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    return result


def exercise_missions(session, out, socket, project=PROJECT, enforce=True, baseline=None):
    """V2-39: team fold leaves real mission activity and dependencies reachable."""
    page = session.page
    choose_project(page, socket, project)
    session.tab("conversations")
    timeline = page.get_by_role("region", name="Activité récente", exact=True)
    expect(timeline).to_be_visible()
    team = page.get_by_test_id("overview-organization")
    if enforce:
        expect(team).to_have_count(1)
    else:
        page.locator("[data-agent-id]").first.wait_for(state="visible")
    dependencies = page.locator("summary").filter(has_text=re.compile(r"^Dépendances de la mission$"))
    expect(dependencies).to_have_count(1)
    mission_field = page.get_by_role("combobox", name="Mission", exact=True)
    mission_label = mission_field.input_value() if mission_field.count() else None
    initial = _team_activity_metrics(page)
    initial["usefulY"] = initial["activityY"]
    result = {"mode": "enforced" if enforce else "baseline", "initial": initial,
              "fixture": _fixture(socket, project, [("ListAgents", {"page_size": 100}), ("ListMissions", {"page_size": 100})]),
              "selected_mission": mission_label,
              "dependencies_initial": _position(dependencies),
              "limits": ["Requires an existing populated mission/project; no synthetic empty case created."]}
    session.capture("missions-sections-initial")
    if enforce:
        assert not initial["organizationOpen"] and not initial["visibleAgentIds"], initial
        summary = team.locator(":scope > summary")
        label = " ".join(summary.inner_text().split())
        expect(summary).to_have_accessible_name(label)
        _toggle(team, True)
        result["team_invocations"] = _team_invocation_counts(session, out, team, project)
        node = team.locator("[data-agent-id]").first
        expect(node).to_be_visible()
        node.focus()
        node.press("Enter")
        inspector = page.get_by_test_id("hierarchy-inspector")
        expect(inspector).to_be_visible()
        session.capture("missions-team-open")
        _toggle(team, False)
        expect(node).to_be_hidden()
        close = inspector.get_by_role("button", name="Fermer le détail", exact=True)
        close.focus()
        close.press("Enter")
        expect(inspector).to_have_count(0)
        expect(summary).to_be_focused()
        if mission_label is not None:
            expect(mission_field).to_have_value(mission_label)
        result["team_keyboard"] = {"summary": label, "one_enter_each_toggle": True,
                                   "focus_restored_after_fold": True}
    if not dependencies.evaluate("el => el.parentElement.open"):
        _toggle(dependencies.locator("xpath=.."), True)
    panel = page.get_by_role("region", name="Dépendances entre missions", exact=True)
    expect(panel).to_be_visible()
    expect(panel.get_by_role("status")).to_have_count(0)
    expect(panel.get_by_role("alert")).to_have_count(0)
    reads = [
        call for call in session.bridge.calls
        if call["command"] == "op_list_dependencies" and call["input"]["project_id"] == project
    ]
    assert len(reads) == 2 and all(call["response"]["ok"] for call in reads), reads
    mission_ids = {
        value for call in reads for field, value in call["input"]["payload"].items()
        if field in ("producer_mission_id", "consumer_mission_id")
    }
    assert len(mission_ids) == 1, mission_ids
    result["dependency_reads"] = [
        {"request": call["input"]["payload"],
         "items": len(call["response"]["value"]["result"]["items"])}
        for call in reads
    ]
    result["dependencies_open"] = _position(dependencies)
    dependencies.scroll_into_view_if_needed()
    session.capture_viewport("missions-dependencies-visible")
    event = timeline.locator(".hierarchy-event").first
    if enforce:
        expect(event).to_be_visible()
    if event.count():
        event.scroll_into_view_if_needed()
        expect(event).to_be_in_viewport()
        result["first_event"] = event.inner_text()
        result["event_id"] = event.get_attribute("data-event-id")
        event.focus()
        event.press("Enter")
        inspector = page.get_by_test_id("hierarchy-inspector")
        expect(inspector).to_be_visible()
        expect(event).to_have_attribute("aria-pressed", "true")
        tech = inspector.locator("details").filter(has_text="Détails techniques de l’événement")
        _toggle(tech, True)
        expect(tech.get_by_text(result["event_id"], exact=True)).to_be_visible()
        close = inspector.get_by_role("button", name="Fermer le détail", exact=True)
        close.focus()
        close.press("Enter")
        expect(inspector).to_have_count(0)
        expect(event).to_be_focused()
    else:
        result["first_event"] = None
    session.capture("missions-useful-sections")
    return _finish(session, out, "mobile-missions", result, baseline)


def exercise_runs(session, out, socket, project=PROJECT, enforce=True, baseline=None):
    """V2-40: lookup/preparation precede run names; never submit either form."""
    page = session.page
    choose_project(page, socket, project)
    session.tab("workflows")
    page.get_by_role("button", name="Exécutions", exact=True).click()
    listing = page.get_by_role("region", name="Runs du projet", exact=True)
    expect(listing).to_be_visible()
    expect(listing.locator(".workflow-run-rows > li").first).to_be_visible()
    lookup = page.locator("summary").filter(has_text=re.compile(r"^Ouvrir par identifiant$"))
    prepare = page.locator("summary").filter(has_text=re.compile(r"^Préparer une exécution$"))
    expect(lookup).to_have_count(1)
    expect(prepare).to_have_count(1)
    initial = _team_activity_metrics(page)
    initial["usefulY"] = _position(lookup)["y"]
    result = {"mode": "enforced" if enforce else "baseline", "initial": initial,
              "fixture": _fixture(socket, project, [("ListRuns", {"page_size": 20}), ("ListWorkflows", {"page_size": 50})]),
              "lookup_initial": _position(lookup), "prepare_initial": _position(prepare),
              "listing_initial": _position(listing), "limits": ["No run creation, lookup submission, worker or model started."]}
    result["first_name"] = listing.locator(".workflow-run-row-text strong").first.inner_text()
    result["first_run_id"] = listing.get_by_role("button", name=re.compile(r"^Ouvrir le run ")).first.get_attribute("aria-label").removeprefix("Ouvrir le run ")
    session.capture("runs-sections-initial")
    if enforce:
        assert result["lookup_initial"]["y"] < result["listing_initial"]["y"], result
        assert result["prepare_initial"]["y"] < result["listing_initial"]["y"], result
    _toggle(prepare.locator("xpath=.."), True)
    expect(page.get_by_role("combobox", name="Version publiée", exact=True)).to_be_visible()
    expect(page.get_by_role("combobox", name="Mission", exact=True)).to_be_visible()
    result["prepare_keyboard"] = {"version_and_mission_visible": True, "submitted": False}
    _toggle(prepare.locator("xpath=.."), False)
    _toggle(lookup.locator("xpath=.."), True)
    field = page.get_by_role("textbox", name="Identifiant du run", exact=True)
    expect(field).to_be_visible()
    field.focus()
    expect(field).to_be_focused()
    result["lookup_keyboard"] = {"field_focused": True, "submitted": False}
    _toggle(lookup.locator("xpath=.."), False)
    identities = listing.locator(".workflow-run-identity")
    result["identity_count"] = identities.count()
    if enforce:
        assert identities.count(), "No real run identity available to qualify disclosure"
    if identities.count():
        summaries = identities.locator(":scope > summary > strong")
        target_index = max(range(summaries.count()), key=lambda index: len(summaries.nth(index).inner_text()))
        assert target_index > 0, "A long run below the first row is required"
        identity = identities.nth(target_index)
        summary = identity.locator(":scope > summary")
        full = summaries.nth(target_index)
        title = full.inner_text()
        open_button = listing.locator(".workflow-run-rows > li").nth(target_index).get_by_role(
            "button", name=re.compile(r"^Ouvrir le run ")
        )
        run_id = open_button.get_attribute("aria-label").removeprefix("Ouvrir le run ")
        result["selected_run"] = {"id": run_id, "position": target_index + 1, "full_name": title}
        result["identity_closed"] = _label_visibility(full)
        if enforce and session.width == 320 and session.scale == 200:
            closed = result["identity_closed"]
            assert closed["lineClamp"] == "2" and closed["textLines"] > 2, closed
            assert closed["scrollHeight"] > closed["clientHeight"], closed
        if enforce:
            expect(summary).to_have_accessible_name(title)
            result["identity_marker"] = {"closed": _identity_marker(summary)}
            summary.scroll_into_view_if_needed()
            session.capture_viewport("run-identity-closed")
        _toggle(identity, True)
        result["identity_open"] = _label_visibility(full)
        assert full.inner_text() == title, result
        assert result["identity_open"]["textWithinBox"], result["identity_open"]
        assert result["identity_open"]["lineClamp"] in ("none", "unset"), result["identity_open"]
        result["identity_references"] = identity.locator("dd code").all_text_contents()
        assert len(result["identity_references"]) == 2, result
        assert result["identity_references"][0] == run_id, result
        observed = query(socket, "GetRun", project, {"run_id": run_id})
        assert result["identity_references"][1] == observed["workflow_version_id"], result
        result["identity_open_text"] = identity.inner_text()
        full.scroll_into_view_if_needed()
        session.capture_viewport("run-identity-open")
        if enforce:
            expect(summary).to_have_accessible_name(title)
            result["identity_marker"]["open"] = _identity_marker(summary)
            (Path(out) / "run-identity-marker.json").write_text(
                json.dumps(result["identity_marker"], ensure_ascii=False, indent=2) + "\n"
            )
            _check_identity_marker(result["identity_marker"])
        _toggle(identity, False)
        open_button.focus()
        expect(open_button).to_be_in_viewport()
        prior_scroll = page.evaluate("window.scrollY")
        open_button.press("Enter")
        detail = page.get_by_role("region", name="Détail du run", exact=True)
        expect(detail).to_be_visible()
        selection = page.get_by_role("group", name="Exécution sélectionnée", exact=True)
        expect(selection).to_be_focused()
        heading = detail.get_by_role("heading", name="Détail du run", exact=True)
        expect(heading).to_be_in_viewport()
        assert _position(detail)["y"] < _position(listing)["y"]
        heading_box = heading.bounding_box()
        topbar_box = page.locator("header.project-topbar").bounding_box()
        assert heading_box["y"] >= topbar_box["y"] + topbar_box["height"] - 1, (heading_box, topbar_box)
        assert heading_box["y"] + heading_box["height"] <= page.viewport_size["height"], heading_box
        current_scroll = page.evaluate("window.scrollY")
        assert current_scroll < prior_scroll, (prior_scroll, current_scroll)
        session.capture_viewport("run-detail-focused")
        technical = detail.locator("details").filter(has_text="Informations techniques du run").first
        _toggle(technical, True)
        expect(technical.get_by_text(run_id, exact=True)).to_be_visible()
        expect(technical.get_by_text(observed["workflow_version_id"], exact=True)).to_be_visible()
        canvas = detail.locator(".workflow-graph-canvas")
        if canvas.count() == 1:
            graph = canvas.evaluate("""el => {
                const bounds=el.getBoundingClientRect();
                const box=node => {
                    const r=node.getBoundingClientRect();
                    return [r.x,r.y,r.width,r.height].map(n=>Math.round(n*100)/100);
                };
                return {width:bounds.width, left:bounds.left, right:bounds.right,
                        overflow:getComputedStyle(el).overflowX,
                        nodeRects:[...el.querySelectorAll('button[data-workflow-node]')].map(box)};
            }""")
            assert graph["overflow"] in ("auto", "scroll"), graph
            assert -1 <= graph["left"] < graph["right"] <= page.viewport_size["width"] + 1, graph
            result["scrollable_graph"] = graph
        result["detail_readback"] = {"id": run_id, "version": observed["workflow_version_id"],
                                     "revision": observed["revision"], "focused_before_technical": True,
                                     "initial_scroll_y": prior_scroll,
                                     "detail_scroll_y": current_scroll, "heading": heading_box, "topbar": topbar_box}
    return _finish(session, out, "mobile-runs", result, baseline)


# Owner-provided Range/canvas oracle: settings_reports V2-41.

def report_disclosure_metrics(page):
    return page.evaluate("""() => {
      const label = "Réparation d’automatisation";
      const summary = [...document.querySelectorAll('.reports-space .catalog-details > summary')]
        .find(node => node.textContent.trim() === label);
      if (!summary) throw new Error('Reports repair disclosure is not rendered');
      const style = getComputedStyle(summary), marker = getComputedStyle(summary, '::before');
      const number = value => Number.parseFloat(value) || 0;
      const rect = node => {const r=node.getBoundingClientRect();return {x:r.x,y:r.y,width:r.width,height:r.height};};
      const canvas = document.createElement('canvas'), context = canvas.getContext('2d');
      context.font = `${style.fontStyle} ${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
      const word = 'd’automatisation';
      const wordWidth = context.measureText(word).width + Math.max(0, word.length-1)*number(style.letterSpacing);
      const fragments=[];
      const walker=document.createTreeWalker(summary,NodeFilter.SHOW_TEXT);
      while(walker.nextNode()) {
        const node=walker.currentNode, start=node.textContent.indexOf(word);
        if(start>=0) { const range=document.createRange();range.setStart(node,start);range.setEnd(node,start+word.length);
          fragments.push(...[...range.getClientRects()].filter(r=>r.width>0).map(r=>({x:r.x,y:r.y,width:r.width,height:r.height}))); }
      }
      const innerWidth=summary.clientWidth-number(style.paddingLeft)-number(style.paddingRight);
      const markerColumn=number(marker.width)+number(marker.marginLeft)+number(marker.marginRight)+number(style.columnGap);
      const ancestors=[];let node=summary.parentElement;
      while(node && ancestors.length<7) {const s=getComputedStyle(node);ancestors.push({tag:node.tagName,classes:node.className,
        ...rect(node),paddingLeft:s.paddingLeft,paddingRight:s.paddingRight,display:s.display});node=node.parentElement;}
      return {label,word,font:{family:style.fontFamily,size:style.fontSize,weight:style.fontWeight,lineHeight:style.lineHeight,
        letterSpacing:style.letterSpacing},summary:rect(summary),display:style.display,
        innerWidth,markerColumn,markerDisplay:marker.display,wordWidth,wordFragments:fragments,
        wordLineTops:[...new Set(fragments.map(r=>Math.round(r.y*10)/10))],
        canFitWithoutFixedMarkerColumn:wordWidth<=innerWidth+1,
        canFitViewport:wordWidth<=window.innerWidth+1,
        viewportWidth:window.innerWidth,documentWidth:document.documentElement.scrollWidth,
        textColor:style.color,ancestors};
    }""")


def assert_report_disclosure_geometry(metrics):
    assert metrics['documentWidth'] <= metrics['viewportWidth'] + 1, metrics
    assert metrics['label'] == 'Réparation d’automatisation'
    if metrics['canFitWithoutFixedMarkerColumn']:
        assert len(metrics['wordLineTops']) == 1, metrics
    return metrics


def exercise_reports(session, out, socket, project=PROJECT, enforce=True, baseline=None):
    """V2-41: inspect the existing report disclosure; never repair or create a report."""
    page = session.page
    choose_project(page, socket, project)
    session.tab("reports")
    summary = page.locator(".reports-space .catalog-details > summary").filter(
        has_text=re.compile(r"^Réparation d’automatisation$")
    )
    expect(summary).to_be_visible()
    initial = _team_activity_metrics(page)
    initial["usefulY"] = _position(summary)["y"]
    metrics = report_disclosure_metrics(page)
    if enforce:
        assert_report_disclosure_geometry(metrics)
        if page.viewport_size["width"] == 320 and session.scale == 200:
            assert metrics["canFitWithoutFixedMarkerColumn"], metrics
            assert len(metrics["wordFragments"]) == 1, metrics
            assert metrics["markerDisplay"] == "inline-block", metrics
        if baseline:
            before = json.loads(Path(baseline).read_text())
            before_metrics = before.get("observation", before)["disclosure"]
            for key in ("label", "word", "font", "wordWidth", "textColor"):
                assert metrics[key] == before_metrics[key], (key, metrics[key], before_metrics[key])
    result = {"mode": "enforced" if enforce else "baseline", "initial": initial,
              "fixture": _fixture(socket, project, [("ListReports", {})]),
              "disclosure": metrics, "limits": ["Requires an existing selected real report."]}
    expect(summary).to_have_accessible_name(metrics["label"])
    details = summary.locator("xpath=..")
    was_open = details.evaluate("el=>el.open")
    _toggle(details, not was_open)
    _toggle(details, was_open)
    result["keyboard"] = {"one_enter_each_toggle": True, "focus_retained": True}
    summary.scroll_into_view_if_needed()
    session.capture_viewport("report-disclosure")
    return _finish(session, out, "mobile-reports", result, baseline)


def _topbar_values(page):
    page.evaluate("""() => {
        document.activeElement?.blur();
        window.scrollTo(0,0);
        return new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    }""")
    return page.locator("header.project-topbar").evaluate("""header => {
        const context=header.querySelector('.shell-context-v2');
        const canvas=document.createElement('canvas').getContext('2d');
        const fields=[...context.querySelectorAll('input[role="combobox"]')].map(field => {
            const style=getComputedStyle(field), box=field.getBoundingClientRect();
            canvas.font=`${style.fontStyle} ${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
            const inset=parseFloat(style.paddingLeft)+parseFloat(style.paddingRight);
            const spacing=parseFloat(style.letterSpacing)||0;
            const textWidth=canvas.measureText(field.value).width+Math.max(0,field.value.length-1)*spacing;
            const availableWidth=field.clientWidth-inset;
            return {value:field.value, textWidth, availableWidth, fullValueFits:textWidth<=availableWidth+1,
                    inset, textOverflow:style.textOverflow, font:canvas.font, scrollLeft:field.scrollLeft,
                    x:box.x, y:box.y, width:box.width, height:box.height};
        });
        const controls = [...context.querySelectorAll('button')].map(button => {
            const box=button.getBoundingClientRect();
            const hit=document.elementFromPoint(box.x+box.width/2, box.y+box.height/2);
            return {name:button.getAttribute('aria-label'), width:box.width, height:box.height,
                    centerHits:button.contains(hit)};
        });
        const status=context.querySelector('.shell-git-status');
        return {fields, controls, tracks:getComputedStyle(context).gridTemplateColumns,
                theme:header.closest('.app-shell').dataset.theme,
                gitState:status?.dataset.state, gitText:status?.innerText};
    }""")


def exercise_topbar(session, out, socket, project=PROJECT, enforce=True, baseline=None):
    """V2-42: check the width of unfocused active values and two-click switching."""
    page = session.page
    alpha = choose_project(page, socket, project)
    projects = rows(query(socket, "ListProjects"), "projects", "items")
    other = next(row for row in projects if row["project_id"] != project)
    workspaces = rows(
        query(socket, "ListWorkspaces", project, {"page_size": 200}), "items", "workspaces"
    )
    workspace = next(row for row in workspaces if row.get("repo_id"))
    workspace_name = Path(workspace["root_path"]).name
    context = page.locator("header.project-topbar")
    choices = (
        context.get_by_role("combobox", name="Projet actif", exact=True),
        context.get_by_role("combobox", name="Espace de travail", exact=True),
    )
    session.tab("workflows")
    expect(choices[0]).to_have_value(alpha)
    expect(choices[1]).to_have_value("Racine du projet")
    initial = _team_activity_metrics(page)
    initial["usefulY"] = _position(choices[1])["y"]
    before_switch = _topbar_values(page)
    assert [field["value"] for field in before_switch["fields"]] == [alpha, "Racine du projet"]
    expect(context.locator(".shell-git-status")).to_be_visible()
    session.capture_viewport("topbar-project-root-at-rest")
    result = {
        "mode": "enforced" if enforce else "baseline",
        "initial": initial,
        "root": before_switch,
        "fixture": hashlib.sha256(json.dumps([projects, workspaces], sort_keys=True).encode()).hexdigest(),
    }

    switches = []
    for label, name, field in (
        ("Projet actif", other["name"], choices[0]),
        ("Projet actif", alpha, choices[0]),
        ("Espace de travail", workspace_name, choices[1]),
    ):
        clicks = choose(page, label, name)
        expect(field).to_have_value(name)
        expect(page.locator("#space-panel-workflows")).to_be_visible()
        switches.append({"label": label, "value": name, "clicks": clicks})
    result["switches"] = switches
    result["workspace"] = _topbar_values(page)
    assert [field["value"] for field in result["workspace"]["fields"]] == [alpha, workspace_name]
    expect(context.locator(".shell-git-status")).to_be_visible()
    session.capture_viewport("topbar-registered-workspace-at-rest")
    if enforce:
        assert all(field["fullValueFits"] for field in before_switch["fields"]), before_switch
        assert all(field["fullValueFits"] for field in result["workspace"]["fields"]), result["workspace"]
        for state in (before_switch, result["workspace"]):
            assert len(state["controls"]) == 4, state
            assert all(control["centerHits"] for control in state["controls"]), state
        context.get_by_role("button", name="Ajouter un espace de travail", exact=True).click()
        expect(page.locator("#space-panel-workspaces")).to_be_visible()
        result["create_workspace_route"] = True
    return _finish(session, out, "mobile-topbar", result, baseline)
