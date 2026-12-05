#!/usr/bin/env python3
"""Exercise profiles and immutable report snapshots through Chromium and real IPC."""
import argparse
import json
from pathlib import Path
import re
import time

from playwright.sync_api import expect, sync_playwright
from browser_runtime import ARTIFACTS, DIST, PROJECT, BrowserSession, query, serve


def rows(value, *keys):
    if isinstance(value, list):
        return value
    return next((value[key] for key in keys if isinstance(value.get(key), list)), [])


def report_ids(socket, project):
    return {row['report_id'] for row in rows(query(socket, 'ListReports', project), 'items', 'reports')}


def choose_project(page, socket, project):
    projects = rows(query(socket, 'ListProjects'), 'items', 'projects')
    name = next(item['name'] for item in projects if item['project_id'] == project)
    field = page.get_by_role('combobox', name='Projet actif', exact=True)
    if field.input_value() != name:
        field.click()
        field.press('ArrowDown')
        page.get_by_role('option', name=re.compile(re.escape(name))).click()
    return name


def select_report_choice(page, report_id):
    """The report search exists only with multiple choices; the row always identifies one."""
    reference = "#" + report_id[-12:]
    catalog = page.get_by_role("region", name="Rapports disponibles", exact=True)
    row = catalog.get_by_role("button", name=re.compile(re.escape(reference)))
    expect(row).to_be_visible()
    if row.get_attribute("aria-pressed") != "true":
        row.click()
    expect(row).to_have_attribute("aria-pressed", "true")
    has_choices = catalog.locator("button[aria-pressed]").count() > 1
    search = page.get_by_role("combobox", name="Rechercher un rapport", exact=True)
    expect(search).to_have_count(1 if has_choices else 0)
    if has_choices:
        expect(search).to_have_value(re.compile("^" + re.escape(reference)))
    return {"report_id": report_id, "reference": reference, "search_available": has_choices}


def exercise_reports(session, out, socket, project=PROJECT, before_report=None):
    page = session.page
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    choose_project(page, socket, project)
    session.tab('reports')
    created = [before_report] if before_report else []
    for _ in range(1 if before_report else 2):
        before = report_ids(socket, project)
        create = page.get_by_role('button', name='Créer un rapport', exact=True)
        expect(create).to_be_enabled()
        create.click()
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            after = report_ids(socket, project)
            new = after - before
            if new:
                assert len(new) == 1, new
                created.append(new.pop())
                break
            page.wait_for_timeout(100)
        else:
            raise AssertionError('Report snapshot not observed after the UI command')
        page.get_by_test_id('markdown-ast-report').wait_for(state='visible')
        select_report_choice(page, created[-1])
        expect(create).to_be_enabled()
    second = query(socket, 'GetReportSnapshot', project, {'report_id': created[1]})
    first = query(socket, 'GetReportSnapshot', project, {'report_id': created[0]})
    assert first['report_id'] != second['report_id']
    assert first['content_hash'] and second['content_hash']
    if before_report:
        assert first['content_hash'] != second['content_hash'], 'The expected project change was not captured'
    page.get_by_text('Comparer avec un autre rapport', exact=True).click()
    field = page.get_by_role('combobox', name='Rapport de comparaison', exact=True)
    field.click()
    field.press('ArrowDown')
    page.get_by_role('listbox').get_by_role('option', name=re.compile(re.escape('#'+created[0][-12:]))).click()
    result = page.get_by_role('region', name='Résultats de la comparaison', exact=True)
    expect(result).to_be_visible()
    expect(page.get_by_label('Bilan de cette page de comparaison', exact=True)).to_be_visible()
    if before_report:
        expect(result.locator('.report-delta').first).to_be_visible()
    session.capture('reports-comparison-real')
    comparison_calls = [c for c in session.bridge.calls if c['command'] == 'op_compare_reports']
    assert comparison_calls, 'Comparison did not pass through the real Rust GUI bridge'
    comparison_input = comparison_calls[-1]['input']
    compared = comparison_input.get('payload', comparison_input.get('input', {}).get('payload', {}))
    assert {compared['left_report_id'], compared['right_report_id']} == set(created)
    # The entire native exchange remains evidence even when the bridge wraps an input.
    data = {'created_reports': created, 'snapshots': [first, second],
            'comparison_native_call': comparison_calls[-1],
            'rendered_summary': result.inner_text(),
            'pageerrors': session.errors, 'console_errors': session.console_errors}
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    (out / 'reports-result.json').write_text(json.dumps(data, ensure_ascii=False, indent=2)+'\n')
    return data



def public_profile_row(page, profiles, profile_id):
    """Use public catalogue order, then assert the submitted native profile identity."""
    index = next(i for i,row in enumerate(profiles) if row["profile_id"] == profile_id)
    items = page.locator(".provider-profile-item")
    expect(items).to_have_count(len(profiles))
    return items.nth(index)


def exercise_profiles(session, out, socket, profile_id, project=PROJECT):
    page = session.page
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    name = choose_project(page, socket, project)
    profiles = rows(query(socket, 'ListProviderProfiles', project, {'limit':50,'after_profile_id':None}), 'profiles')
    selected = next(row for row in profiles if row['profile_id'] == profile_id)
    session.tab('settings')
    page.get_by_role('tab', name='Modèles IA', exact=True).click()
    scope = page.get_by_role('combobox', name='Portée', exact=True)
    scope.click()
    scope.press('ArrowDown')
    page.get_by_role('option', name=re.compile(re.escape(name))).click()
    row = public_profile_row(page, profiles, profile_id)
    expect(row).to_have_count(1)
    button = row.get_by_role('button', name=f'Tester {selected["model"]}', exact=True)
    expect(button).to_be_enabled()
    before_calls = len([c for c in session.bridge.calls if c['command'] == 'op_test_provider_profile'])
    button.click()
    expected_probe_id = None
    deadline = time.monotonic()+25
    while time.monotonic() < deadline:
        native = [c for c in session.bridge.calls if c['command']=='op_test_provider_profile']
        if len(native)>before_calls:
            request=native[-1]['input']
            assert request['payload']['profile_id']==profile_id
            assert request['payload']['profile_version']==selected['profile_version']
            expected_probe_id=request['aggregate_id']
        detail = query(socket, 'GetProviderProfile', project,
                       {'profile_id':profile_id,'profile_version':selected['profile_version']})
        latest = detail.get('latest_probe_outcome')
        if latest and expected_probe_id and latest.get('probe_id')==expected_probe_id and latest.get('phase') == ('inventory' if selected['provider_kind']=='ollama' else 'connect') and latest.get('outcome') == 'succeeded':
            reread = row.get_by_role('button', name=re.compile('^Relire le résultat du test de '))
            if reread.count() and reread.is_enabled():
                reread.click()
            break
        page.wait_for_timeout(100)
    else:
        raise AssertionError('No successful real transport probe observed: '+json.dumps(detail,ensure_ascii=False))
    expect(row.get_by_text('Sonde réussie', exact=True)).to_be_visible()
    calls = [c for c in session.bridge.calls if c['command']=='op_test_provider_profile']
    assert len(calls)-before_calls == 1, 'A result reread must not submit another probe'
    row.get_by_role('button', name=f'Détails de {selected["model"]}', exact=True).click()
    expect(page.get_by_role('region', name='Dernière sonde', exact=True).get_by_text('Sonde réussie',exact=True)).to_be_visible()
    session.capture('profile-qualified-real')
    page.get_by_role('button', name='Ajouter un profil local', exact=True).click()
    expect(page.get_by_role('textbox', name='Adresse du serveur', exact=True)).to_have_accessible_description(re.compile('sans /api/chat'))
    page.get_by_role('button', name='Fermer l’ajout', exact=True).click()
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    data = {'profile_id':profile_id,'version':selected['profile_version'], 'detail':detail,
            'probe_native_call':calls[-1], 'pageerrors':session.errors,'console_errors':session.console_errors}
    (out/'profiles-result.json').write_text(json.dumps(data,ensure_ascii=False,indent=2)+'\n')
    return data


def exercise_default(session, out, socket, profile_id, project=PROJECT):
    page=session.page
    out=Path(out)
    name=choose_project(page,socket,project)
    profiles=rows(query(socket,'ListProviderProfiles',project,{'limit':50,'after_profile_id':None}),'profiles')
    selected=next(row for row in profiles if row['profile_id']==profile_id)
    settings=query(socket,'ReadSettings',project,{'scope_kind':'project','scope_id':project})
    assert 'chat_default_profile' in settings, 'This daemon build does not expose the default profile contract'
    session.tab('settings')
    page.get_by_role('tab',name='Modèles IA',exact=True).click()
    select_profile_scope(page, name)
    row = public_profile_row(page, profiles, profile_id)
    button=row.get_by_role('button',name=f'Définir {selected["model"]} par défaut',exact=True)
    current=settings.get('chat_default_profile')
    if current is None or current.get('profile_id')!=profile_id or current.get('profile_version')!=selected['profile_version']:
        expect(button).to_be_enabled();button.click()
    expect(row.get_by_text('Par défaut pour cette portée',exact=True)).to_be_visible()
    after=query(socket,'ReadSettings',project,{'scope_kind':'project','scope_id':project})
    expected={'profile_id':profile_id,'profile_version':selected['profile_version']}
    assert all(after['chat_default_profile'][key]==value for key,value in expected.items())
    detail=query(socket,'GetProviderProfile',project,expected)
    assert after['chat_default_profile']['configuration_digest']==detail['configuration_digest']
    qualification=detail['qualification']
    page.reload(wait_until='domcontentloaded')
    choose_project(page,socket,project)
    session.tab('settings')
    select_profile_scope(page, name)
    expect(page.get_by_text('Par défaut pour cette portée',exact=True)).to_be_visible()
    reloaded=query(socket,'GetProviderProfile',project,expected)
    assert reloaded['qualification']==qualification
    session.capture('profile-default-persisted')
    data={'before':settings,'after':after,'profile_after_reload':reloaded,'pageerrors':session.errors,'console_errors':session.console_errors}
    assert not session.errors,session.errors
    assert not session.console_errors,session.console_errors
    (out/'default-result.json').write_text(json.dumps(data,ensure_ascii=False,indent=2)+'\n')
    return data


def exercise_capacity(session, out, socket):
    page = session.page
    before = query(socket, 'ReadSettings', None, {'scope_kind':'user','scope_id':'default'})
    pool = before['execution_pool']
    session.tab('settings')
    page.get_by_role('tab', name='Budgets & Capacité', exact=True).click()
    field = page.get_by_role('spinbutton', name='Nouveau maximum (1 à 50)', exact=True)
    expect(field).to_have_value(str(pool['max_active_executions']))
    call_count = len([c for c in session.bridge.calls if c['command']=='op_set_settings'])
    page.get_by_role('button', name='Enregistrer la capacité', exact=True).click()
    deadline = time.monotonic()+15
    while time.monotonic() < deadline:
        after = query(socket, 'ReadSettings', None, {'scope_kind':'user','scope_id':'default'})
        if after['revision'] > before['revision']:
            break
        page.wait_for_timeout(100)
    else:
        raise AssertionError('Capacity save was not observed in ReadSettings')
    assert after['execution_pool'] == pool, (before, after)
    calls = [c for c in session.bridge.calls if c['command']=='op_set_settings']
    assert len(calls)-call_count == 1
    session.capture('capacity-preserved-real')
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    data = {'before':before,'after':after,'native_call':calls[-1],
            'pageerrors':session.errors,'console_errors':session.console_errors}
    (Path(out)/'capacity-result.json').write_text(json.dumps(data,ensure_ascii=False,indent=2)+'\n')
    return data


def select_profile_scope(page, name):
    scope = page.get_by_role("combobox", name="Portée", exact=True)
    if scope.input_value() != name:
        scope.evaluate("el => el.scrollIntoView({block:'center',behavior:'instant'})")
        scope.click()
        scope.fill(name)
        option = page.get_by_role("option", name=re.compile(r"^"+re.escape(name)+r"(?:$|\s)"))
        expect(option).to_be_visible()
        option.click()
        scope.press("Tab")
    expect(scope).to_have_value(name)


def exercise_default_readback(session, out, socket, baseline, project=PROJECT, other_project=None, require_restart=True):
    """Read an existing preference across project changes/reload, never submit SetSettings."""
    page = session.page
    out = Path(out)
    metadata = json.loads(Path(baseline).with_name("result.json").read_text())
    previous_status = metadata["runtime_after"]["observed_status"]
    current_status = query(socket, "GetDaemonStatus")
    assert current_status["authority_generation"] == previous_status["authority_generation"]
    assert current_status["stream_id"] == previous_status["stream_id"]
    restarted = current_status["daemon_epoch"] > previous_status["daemon_epoch"]
    if require_restart:
        assert restarted, "The retained ledger must have completed its coordinated daemon restart"
    expected = json.loads(Path(baseline).read_text())["after"]["chat_default_profile"]
    assert expected is not None, "A definition receipt on this same retained ledger is required"
    initial = query(socket, "ReadSettings", project, {"scope_kind":"project","scope_id":project})
    assert initial["chat_default_profile"] == expected
    projects = rows(query(socket, "ListProjects"), "items", "projects")
    other_project = other_project or next(p["project_id"] for p in projects if p["project_id"] != project)
    assert other_project != project
    before_calls = len(session.bridge.calls)
    other_name = choose_project(page, socket, other_project)
    session.tab("settings")
    page.get_by_role("tab", name="Modèles IA", exact=True).click()
    select_profile_scope(page, other_name)
    expect(page.get_by_text("Par défaut pour cette portée", exact=True)).not_to_be_visible()
    other_settings = query(socket, "ReadSettings", other_project,
                           {"scope_kind":"project","scope_id":other_project})
    assert other_settings["chat_default_profile"] != expected
    session.capture("default-other-project")
    name = choose_project(page, socket, project)
    select_profile_scope(page, name)
    expect(page.get_by_text("Par défaut pour cette portée", exact=True)).to_be_visible()
    after_switch = query(socket, "ReadSettings", project,
                         {"scope_kind":"project","scope_id":project})
    assert after_switch["chat_default_profile"] == expected
    page.reload(wait_until="domcontentloaded")
    choose_project(page, socket, project)
    session.tab("settings")
    page.get_by_role("tab", name="Modèles IA", exact=True).click()
    select_profile_scope(page, name)
    expect(page.get_by_text("Par défaut pour cette portée", exact=True)).to_be_visible()
    after_reload = query(socket, "ReadSettings", project,
                         {"scope_kind":"project","scope_id":project})
    assert after_reload["chat_default_profile"] == expected
    calls = session.bridge.calls[before_calls:]
    assert not [c for c in calls if "aggregate_id" in c["input"] and "expected_revision" in c["input"]]
    catalogue_projects = {c["input"].get("project_id") for c in calls
                          if c["command"]=="op_list_provider_profiles"}
    assert {project,other_project} <= catalogue_projects
    settings_projects = {c["input"]["payload"].get("scope_id") for c in calls
                         if c["command"]=="op_read_settings" and
                            c["input"].get("payload",{}).get("scope_kind")=="project"}
    assert project in settings_projects
    assert not session.errors, session.errors
    assert not session.console_errors, session.console_errors
    session.capture("default-project-restored")
    data = {"read_only":True,"baseline":str(baseline),"expected":expected,
            "previous_daemon_status":previous_status,"current_daemon_status":current_status,
            "daemon_restart_observed":restarted,
            "initial":initial,"other_project":other_project,"other_settings":other_settings,
            "after_switch":after_switch,"after_reload":after_reload,
            "catalogue_project_requests":sorted(catalogue_projects,key=lambda value:value or ""),
            "settings_project_requests":sorted(settings_projects),
            "pageerrors":session.errors,"console_errors":session.console_errors}
    (out/"default-readback.json").write_text(json.dumps(data,ensure_ascii=False,indent=2)+"\n")
    return data
