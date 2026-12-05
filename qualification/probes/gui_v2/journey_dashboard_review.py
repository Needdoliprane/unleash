#!/usr/bin/env python3
"""Regression: effective text scale and finalized configurations on the real daemon."""

import json
from pathlib import Path
from playwright.sync_api import expect
from browser_measure import measure


def exercise(session, out, socket, url):
    del socket, url
    out = Path(out)
    session.tab("overview")
    p = session.page
    reading = p.evaluate(
        """() => ({rootFont:parseFloat(getComputedStyle(document.documentElement).fontSize),resume:[...document.querySelectorAll('.overview-resume-row')].map(e=>({font:parseFloat(getComputedStyle(e).fontSize),text:e.innerText})),review:document.querySelector('[aria-label="Tâches et approbations en attente"]')?.innerText})"""
    )
    assert reading["resume"], "Real daemon must contain work to resume"
    assert all(r["font"] >= reading["rootFont"] for r in reading["resume"]), reading
    pending = p.get_by_role(
        "region", name="Tâches et approbations en attente", exact=True
    )
    assert "applied" not in pending.inner_text()
    activity_labels = p.locator(".hierarchy-event strong").all_text_contents()
    assert "Événement du projet" not in activity_labels, activity_labels
    session.capture("overview")
    summary = p.locator("summary").filter(has_text="Configurations appliquées")
    if summary.count():
        summary.click()
        expect(
            p.get_by_role("button", name="Consulter", exact=True).first
        ).to_be_visible()
        assert p.get_by_role("button", name="Consulter", exact=True).count() > 0
        session.capture("applied-configurations")
    geometry = measure(p)
    assert not geometry["overflow"], geometry["overflow"]
    assert not geometry["contrastFailures"], geometry["contrastFailures"]
    assert not session.errors and not session.console_errors
    result = {
        "status": "passed",
        "reading": reading,
        "activity_labels": activity_labels,
        "geometry": geometry,
        "pageerrors": session.errors,
        "console_errors": session.console_errors,
    }
    (out / "dashboard-review.json").write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n"
    )
    return result
