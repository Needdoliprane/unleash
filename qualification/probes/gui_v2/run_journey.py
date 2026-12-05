#!/usr/bin/env python3
"""Run one explicitly named journey on a fresh production-browser context."""
import argparse
import importlib
import inspect
from importlib.metadata import version
import json
from pathlib import Path
import time
import traceback



from browser_measure import measure
from browser_runtime import ARTIFACTS, BrowserSession, DIST, dist_hashes, runtime_evidence, serve, close_browser


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--socket",required=True)
    parser.add_argument("--call",required=True,help="Local replay module:function")
    parser.add_argument("--sha",required=True)
    parser.add_argument("--out",type=Path,required=True)
    parser.add_argument("--dist",type=Path,default=DIST)
    parser.add_argument("--width",type=int,default=1440)
    parser.add_argument("--theme",choices=["light","dark"],default="light")
    parser.add_argument("--scale",type=int,choices=[100,200],default=100)
    parser.add_argument("--options",default="{}",help="Extra named arguments as JSON, synthetic data only")
    parser.add_argument("--native-scrollbars", action="store_true", help="Keep Chromium's native scrollbars during pointer-drag qualification")
    args=parser.parse_args()
    if not args.out.resolve().is_relative_to(ARTIFACTS):
        raise SystemExit("Journey output must remain in the configured evidence_root")
    args.out.mkdir(parents=True,exist_ok=True)
    module,function=args.call.split(":",1)
    fn=getattr(importlib.import_module(module),function)
    supplied=json.loads(args.options)
    if not isinstance(supplied, dict):
        parser.error("--options must be a JSON object")
    reserved=set(supplied) & {"session","out","socket","url","browser"}
    if reserved:
        parser.error("Runner-owned arguments cannot be overridden: " + ", ".join(sorted(reserved)))
    unsupported=set(supplied)-set(inspect.signature(fn).parameters)
    if unsupported:
        parser.error("Unknown journey arguments: " + ", ".join(sorted(unsupported)))

    result={"renderer_dist":str(args.dist.resolve()),"journey_options":supplied,"playwright_version":version("playwright"),"call":args.call,"renderer_sha":args.sha,"started_epoch":time.time(),
        "dist_hashes":dist_hashes(args.dist),"socket":args.socket,"width":args.width,
        "theme":args.theme,"text_scale":args.scale,"runtime_before":runtime_evidence(args.socket)}
    from playwright.sync_api import sync_playwright
    with serve(args.dist) as url,sync_playwright() as pw:
        browser = pw.chromium.launch(
            channel="chrome",
            args=["--disable-background-networking", "--no-first-run"],
            ignore_default_args=["--hide-scrollbars"] if args.native_scrollbars else None,
        )
        result["native_scrollbars_requested"] = args.native_scrollbars
        result["chromium_version"]=browser.version
        try:
            with BrowserSession(browser,url,args.socket,args.out,width=args.width,theme=args.theme,scale=args.scale) as session:
                try:
                    available={"session":session,"out":args.out,"socket":args.socket,"url":url,"browser":browser,**supplied}
                    names=inspect.signature(fn).parameters
                    kwargs={key:value for key,value in available.items() if key in names}
                    result["observation"]=fn(**kwargs)
                    result["status"]="function_returned"
                    if isinstance(result["observation"],dict) and result["observation"].get("status") in ("failed","error"):
                        result["status"]="failed"
                        result["error"]="Journey returned a failed observation; inspect observation details"
                except Exception as error:
                    result["status"]="failed"
                    result["error"]=repr(error)
                    result["traceback"]=traceback.format_exc()
                    session.capture("failure")
                result["final_dom"]=measure(session.page)
                result["pageerrors"]=session.errors
                result["console_errors"]=session.console_errors
                result["ipc_calls"]=len(session.bridge.calls)
        finally:
            result["browser_cleanup"]=close_browser(browser)
    result["finished_epoch"]=time.time()
    result["runtime_after"]=runtime_evidence(args.socket)
    result["runtime_unchanged"]=all(result["runtime_before"][key]==result["runtime_after"][key]
        for key in ["served_binary_sha256","process_start_identity","tool_binary_sha256","qualification_inputs"])
    result["dist_hashes_after"]=dist_hashes(args.dist)
    result["bundle_unchanged"]=result["dist_hashes"]==result["dist_hashes_after"]
    (args.out/"result.json").write_text(json.dumps(result,ensure_ascii=False,indent=2)+"\n")
    print(json.dumps({key:result[key] for key in ["status","error","pageerrors","console_errors","bundle_unchanged"] if key in result},ensure_ascii=False,indent=2))
    raise SystemExit(1 if result["status"]=="failed" or result["pageerrors"] or result["console_errors"] or not result["bundle_unchanged"] or not result["runtime_unchanged"] else 0)


if __name__=="__main__":
    main()
