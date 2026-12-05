#!/usr/bin/env python3
"""Capture every V2 destination and secondary view at both text scales/themes."""
import argparse
import json
from pathlib import Path
import re
import time



from browser_measure import measure
from browser_runtime import close_browser, ARTIFACTS, BrowserSession, DIST, PROJECT, dist_hashes, query, runtime_evidence, serve

ROOT_VIEWS = ["chat", "overview", "workflows", "automations", "conversations", "agents",
              "knowledge", "activity", "reports", "skills", "connectors", "workspaces", "settings"]
SECONDARY = [
    ("workflow-drafts", "workflows", ["Brouillons & Validation"]),
    ("workflow-library", "workflows", ["Automatisations"]),
    ("workflow-timeline", "workflows", ["Journal"]),
    ("settings-security", "settings", ["Sécurité & Garde"]),
    ("settings-secrets", "settings", ["Sécurité & Garde", "Coffre de secrets"]),
    ("settings-connectors", "settings", ["Sécurité & Garde", "Connecteurs"]),
    ("settings-capacity", "settings", ["Budgets & Capacité"]),
    ("settings-system", "settings", ["Système & Sauvegardes"]),
    ("settings-display", "settings", ["Système & Sauvegardes", "Affichage & raccourcis"]),
    ("settings-maintenance", "settings", ["Système & Sauvegardes", "Maintenance"]),
]


def activate(page, label):
    # React Aria tabs and the project's SpaceSubNav expose the same tab semantics.
    main=page.locator("main")
    target=main.get_by_role("tab", name=label, exact=True)
    if not target.count():
        target=main.get_by_role("button", name=label, exact=True)
    target.click()


def prepare_case(session, name, project_name):
    if name=="settings":
        scope=session.page.get_by_role("combobox",name="Portée",exact=True)
        if scope.count():
            scope.evaluate("el => el.scrollIntoView({block:'center',behavior:'instant'})")
            scope.click()
            scope.fill(project_name)
            option=session.page.get_by_role("option",name=re.compile(r"^"+re.escape(project_name)+r"(?:$|\s)"))
            expect(option).to_be_visible()
            option.click()
            scope.press("Tab")
            expect(scope).to_have_value(project_name)
            expect(session.page.get_by_role("listbox")).to_be_hidden()
            if session.navigation_version=="v2":
                expect(scope).to_have_accessible_description("Projet "+project_name)
                if session.width<=800:
                    summary=session.page.locator(".provider-scope .smart-field-description")
                    expect(summary).to_have_text("Projet "+project_name)
                    assert summary.evaluate("el => el.clientWidth>0 && el.scrollWidth<=el.clientWidth+1")


def settle(session):
    session.wait_view()
    deadline=time.monotonic()+10
    last=-1
    while time.monotonic()<deadline:
        current=len(session.bridge.calls)
        session.page.wait_for_timeout(200)
        if current==last and current==len(session.bridge.calls):
            break
        last=current
    session.page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")


def focus_walk(page):
    """Traverse the rendered view using both directions without activating effects."""
    selector='button,a[href],input,select,textarea,summary,[tabindex],[contenteditable=true]'
    expected=page.locator(selector).evaluate_all("""items => items.filter(el=> {
      for(let p=el.parentElement;p;p=p.parentElement) {
        if(p.tagName==='DETAILS'&&!p.open&&!p.querySelector(':scope > summary')?.contains(el)) return false;
      }
      return el.tabIndex>=0&&!el.disabled&&el.getClientRects().length&&
        (!el.checkVisibility||el.checkVisibility({opacityProperty:true,visibilityProperty:true,contentVisibilityAuto:true}))&&
        getComputedStyle(el).visibility==='visible'&&!el.closest('[hidden],[aria-hidden=true]');
    }).length""")
    if expected>240:
        raise AssertionError(f"View has {expected} tabbable elements; bounded traversal requires explicit review")
    page.evaluate("document.activeElement?.blur();window.scrollTo(0,0)")
    observed=[]
    for direction in ["Tab","Shift+Tab"]:
        for _ in range(expected+2):
            page.keyboard.press(direction)
            value=page.evaluate("""() => {
              const el=document.activeElement, r=el?.getBoundingClientRect();
              const focusIndicatorStyles=[];
              for(let p=el,i=0;p&&i<5;p=p.parentElement,i++) {
                const s=getComputedStyle(p);
                if(s.outlineStyle!=='none'&&parseFloat(s.outlineWidth)>0||s.boxShadow!=='none')
                  focusIndicatorStyles.push({tag:p.tagName,className:String(p.className),
                    outline:s.outline,outlineOffset:s.outlineOffset,boxShadow:s.boxShadow,
                    background:s.backgroundColor});
              }
              return {tag:el?.tagName,id:el?.id,role:el?.getAttribute('role'),
                name:(el?.getAttribute('aria-label')||[...(el?.labels||[])].map(l=>l.textContent).join(' ')||el?.textContent||'').trim().replace(/\\s+/g,' ').slice(0,120),
                visible:el===document.body||!!el?.getClientRects().length&&r.width>0&&r.height>0&&getComputedStyle(el).visibility==='visible',
                disabled:!!el?.disabled,body:el===document.body,
                focusVisible:el?.matches(':focus-visible'),focusIndicatorStyles};
            }""")
            observed.append({"key":direction,**value})
            assert value["visible"] and not value["disabled"], observed[-1]
    return {"tabbable_count":expected,"steps":observed}


def keyboard(session):
    page=session.page
    rows=[]
    trigger=page.get_by_role("button",name="Palette de commandes (Ctrl+K)",exact=True)
    trigger.focus()
    trigger.press("Space")
    dialog=page.get_by_role("dialog", name=re.compile("Palette"))
    dialog.wait_for(state="visible")
    initial=page.locator(":focus").get_attribute("type")
    trapped=[]
    for key in ["Shift+Tab","Tab","Tab","Tab","Shift+Tab","Enter"]:
        if key=="Enter":
            # Empty query Enter could navigate. The command search is exercised by each journey.
            continue
        page.keyboard.press(key)
        trapped.append({"key":key,"inside":dialog.evaluate("el=>el.contains(document.activeElement)")})
    page.keyboard.press("Escape")
    dialog.wait_for(state="hidden")
    expect(trigger).to_be_focused(timeout=1500)
    rows.append({"case":"command-palette","search_focused":initial=="search",
        "trapped":trapped,"focus_restored":trigger.evaluate("el=>el===document.activeElement")})
    assert rows[-1]["search_focused"], rows[-1]
    assert all(item["inside"] for item in trapped), rows[-1]
    assert rows[-1]["focus_restored"], rows[-1]
    page.keyboard.press("Meta+k")
    dialog.wait_for(state="visible")
    page.keyboard.press("Escape")
    dialog.wait_for(state="hidden")
    expect(trigger).to_be_focused(timeout=1500)
    rows.append({"case":"command-palette-meta-k","opened":True,"closed_with_escape":True,
        "focus_restored":True})
    menu=page.get_by_role("button",name="Menu de navigation",exact=True)
    if not page.locator("#shell-navigation").is_visible():
        menu.click()
        nav_dialog=page.get_by_role("dialog",name="Menu de navigation",exact=True)
        nav_dialog.wait_for(state="visible")
        tabs=nav_dialog.locator('[role=tab]')
        selected=tabs.locator('[aria-selected=true]')
        if not selected.count():
            selected=nav_dialog.locator('[role=tab][aria-selected=true]')
        selected.focus()
        page.keyboard.press("ArrowDown")
        after=page.locator(":focus").get_attribute("id")
        page.keyboard.press("Home")
        first=page.locator(":focus").get_attribute("id")
        page.keyboard.press("Escape")
        nav_dialog.wait_for(state="hidden")
        expect(menu).to_be_focused(timeout=1500)
        rows.append({"case":"mobile-navigation","next":after,"home":first,
            "focus_restored":menu.evaluate("el=>el===document.activeElement")})
        assert after and after.startswith("space-tab-"), rows[-1]
        assert first=="space-tab-chat", rows[-1]
        assert rows[-1]["focus_restored"], rows[-1]
    else:
        nav=page.locator("#shell-navigation")
        selected=nav.locator('[role=tab][aria-selected=true]')
        selected.focus()
        page.keyboard.press("ArrowDown")
        after=page.locator(":focus").get_attribute("id")
        page.keyboard.press("Home")
        rows.append({"case":"navigation-arrows","next":after,"home":page.locator(":focus").get_attribute("id")})
        assert after and after.startswith("space-tab-"), rows[-1]
        assert rows[-1]["home"]=="space-tab-chat", rows[-1]
    return rows


def campaign(args):
    global expect, sync_playwright
    from playwright.sync_api import expect, sync_playwright
    if not args.out.resolve().is_relative_to(ARTIFACTS):
        raise ValueError("Matrix output must remain in the configured evidence_root")
    args.out.mkdir(parents=True,exist_ok=True)
    views=[(key,key,[]) for key in ROOT_VIEWS]+SECONDARY
    if args.only:
        views=[view for view in views if view[0] in args.only]
    if not views:
        raise RuntimeError("No requested view exists")
    rows=[]
    project_name=query(args.socket,"GetProject",PROJECT)["name"]
    provenance={"renderer_sha":args.sha,"dist":str(args.dist),"dist_hashes":dist_hashes(args.dist),
        "socket":args.socket,"viewports":args.widths,"themes":args.themes,"text_scales":args.scales,
        "started_epoch":time.time(),"navigation_version":args.renderer_version,
        "runtime_before":runtime_evidence(args.socket),"cases":[v[0] for v in views],
        "transport":"Production GuiAppState through stdio into public unleash.ipc.v2. No GUI state fixtures."}
    with serve(args.dist) as url,sync_playwright() as pw:
        browser=pw.chromium.launch(channel="chrome",args=["--disable-background-networking","--no-first-run"])
        provenance["chromium_version"]=browser.version
        try:
            for width in args.widths:
                for theme in args.themes:
                    for scale in args.scales:
                        root=args.out/f"{width}-{theme}-text{scale}"
                        with BrowserSession(browser,url,args.socket,root,width=width,theme=theme,scale=scale,
                                            navigation_version=args.renderer_version) as session:
                            for name,destination,steps in views:
                                start=len(session.bridge.calls)
                                row={"view":name,"viewport":width,"theme":theme,"text_scale":scale}
                                try:
                                    session.tab(destination)
                                    for step in steps:
                                        activate(session.page,step)
                                    prepare_case(session,name,project_name)
                                    settle(session)
                                    session.page.evaluate("document.activeElement?.blur();window.scrollTo(0,0)")
                                    row["dom"]=measure(session.page)
                                    if row["dom"]["shellTheme"]!=theme:
                                        raise AssertionError("Rendered theme differs from the requested matrix case")
                                    if args.renderer_version=="v2" and row["dom"]["observedUiScale"]!=str(scale):
                                        raise AssertionError("Rendered text scale differs from the requested matrix case")
                                    row["keyboard_walk"]=focus_walk(session.page)
                                    session.page.evaluate("document.activeElement?.blur();window.scrollTo(0,0)")
                                    row["status"]="measured"
                                except Exception as error:
                                    row["status"]="failed"
                                    row["error"]=repr(error)
                                session.capture(name)
                                row["file"]=str((root/f"{name}.png").relative_to(args.out))
                                row["calls"]=session.bridge.calls[start:]
                                row["pageerrors"]=list(session.errors)
                                row["console_errors"]=list(session.console_errors)
                                rows.append(row)
                                (args.out/"matrix.json").write_text(json.dumps(rows,ensure_ascii=False,indent=2)+"\n")
                            try:
                                result=keyboard(session)
                                rows.append({"viewport":width,"theme":theme,"text_scale":scale,"keyboard":result})
                            except Exception as error:
                                rows.append({"viewport":width,"theme":theme,"text_scale":scale,
                                    "keyboard_error":repr(error)})
        finally:
            provenance["browser_cleanup"]=close_browser(browser)
    provenance["finished_epoch"]=time.time()
    provenance["runtime_after"]=runtime_evidence(args.socket)
    provenance["runtime_unchanged"]=all(provenance["runtime_before"][key]==provenance["runtime_after"][key]
        for key in ["served_binary_sha256","process_start_identity","tool_binary_sha256","qualification_inputs"])
    provenance["dist_hashes_after"]=dist_hashes(args.dist)
    provenance["bundle_unchanged"]=provenance["dist_hashes"]==provenance["dist_hashes_after"]
    (args.out/"provenance.json").write_text(json.dumps(provenance,ensure_ascii=False,indent=2)+"\n")
    (args.out/"matrix.json").write_text(json.dumps(rows,ensure_ascii=False,indent=2)+"\n")
    summary={"captures":len([r for r in rows if "view" in r]),
        "failed_cases":[{k:r[k] for k in ["view","viewport","theme","text_scale","error"] if k in r}
            for r in rows if r.get("status")=="failed"],
        "horizontal_overflow":[{k:r[k] for k in ["view","viewport","theme","text_scale"]}
            for r in rows if r.get("dom",{}).get("scrollWidth",0)>r.get("viewport",0)+1],
        "contrast_failures":sum(len(r.get("dom",{}).get("contrastFailures",[])) for r in rows),
        "contrast_skipped":sum(len(r.get("dom",{}).get("contrastSkipped",[])) for r in rows),
        "graphical_review_candidates":[{"view":r.get("view"),"viewport":r.get("viewport"),
            "theme":r.get("theme"),"text_scale":r.get("text_scale"),"graphic":sample}
            for r in rows for sample in r.get("dom",{}).get("graphicalSamples",[])
            if not sample["decorative"] and (sample["ratio"]<3 or sample["backgroundImagePresent"])],
        "graphical_skipped":sum(len(r.get("dom",{}).get("graphicalSkipped",[])) for r in rows),
        "focus_review_candidates":[{"view":r.get("view"),"viewport":r.get("viewport"),
            "theme":r.get("theme"),"text_scale":r.get("text_scale"),"step":step}
            for r in rows for step in r.get("keyboard_walk",{}).get("steps",[])
            if not step["body"] and step["focusVisible"] and not step["focusIndicatorStyles"]],
        "topbar_overlaps":sum(len(r.get("dom",{}).get("topbarOverlaps",[])) for r in rows),
        "pageerror_cases":sum(bool(r.get("pageerrors")) for r in rows),
        "console_error_cases":sum(bool(r.get("console_errors")) for r in rows),
        "keyboard_errors":[r for r in rows if "keyboard_error" in r],
        "bundle_unchanged":provenance["bundle_unchanged"],"runtime_unchanged":provenance["runtime_unchanged"]}
    (args.out/"summary.json").write_text(json.dumps(summary,ensure_ascii=False,indent=2)+"\n")
    display={key:len(value) if key in {"graphical_review_candidates","focus_review_candidates"} else value
             for key,value in summary.items()}
    print(json.dumps(display,ensure_ascii=False,indent=2))
    return 1 if any([summary["failed_cases"],summary["horizontal_overflow"],summary["contrast_failures"],
        summary["topbar_overlaps"],summary["pageerror_cases"],summary["console_error_cases"],summary["keyboard_errors"],
        not summary["bundle_unchanged"],not summary["runtime_unchanged"]]) else 0


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--socket",required=True)
    parser.add_argument("--sha",required=True)
    parser.add_argument("--renderer-version",choices=["round1","v2"],default="v2")
    parser.add_argument("--dist",type=Path,default=DIST)
    parser.add_argument("--out",type=Path,default=ARTIFACTS/"after")
    parser.add_argument("--widths",type=int,nargs="+",default=[320,390,768,1440])
    parser.add_argument("--themes",nargs="+",default=["light","dark"])
    parser.add_argument("--scales",type=int,nargs="+",default=[100,200])
    parser.add_argument("--only",nargs="+")
    raise SystemExit(campaign(parser.parse_args()))


if __name__=="__main__":
    main()
