#!/usr/bin/env python3
"""Real-binary standalone journey, with exclusive per-execution results and state.

UNLEASH_BIN_DIR selects the existing binaries. --results-dir must name a new,
absolute directory; existing roots (even empty) are refused without mutation.
Optional --ollama-relay-url instruments the forbidden three-action run through
a private counter. No prompt or generation request is sent by this probe.
"""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import uuid

sys.dont_write_bytecode = True
from ollama_request_counter import RequestCounter


BIN = None
PROJECT = '0de5eed0-0000-4000-8000-000000000001'
MISSION = '0de5eed0-0000-4000-8000-000000000003'
RUN = '0de5eed0-0000-4000-8000-000000000023'
RESULTS = None
LOG = None
DATA_ROOT = None
RDV_ROOT = None
OPTIONS = None
counter = 0
checks = []
socket = None


def write_new(path, content):
    binary = isinstance(content, (bytes, bytearray))
    with path.open('xb' if binary else 'x') as output:
        output.write(bytes(content) if binary else content)


def configure(argv=None):
    global BIN, RESULTS, LOG, DATA_ROOT, RDV_ROOT, OPTIONS
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--results-dir', type=Path, required=True,
                        help='new absolute execution root; an existing path is refused')
    parser.add_argument('--ollama-relay-url', help='existing audit HTTP relay on 127.0.0.1')
    OPTIONS = parser.parse_args(argv)
    binary_dir = os.environ.get('UNLEASH_BIN_DIR')
    if not binary_dir:
        parser.error('UNLEASH_BIN_DIR must name the existing Unleash binary directory')
    BIN = Path(binary_dir).resolve()
    for binary in ('unleash', 'unleashd'):
        if not (BIN / binary).is_file() or not os.access(BIN / binary, os.X_OK):
            parser.error(f'executable is unavailable: {BIN / binary}')
    if not OPTIONS.results_dir.is_absolute():
        parser.error('--results-dir must be absolute')
    RESULTS = OPTIONS.results_dir
    if RESULTS.exists() or RESULTS.is_symlink():
        parser.error(f'execution root already exists; nothing changed: {RESULTS}')
    try:
        RESULTS.mkdir(parents=True, exist_ok=False)
    except FileExistsError:
        parser.error(f'execution root already exists; nothing changed: {RESULTS}')
    LOG, DATA_ROOT, RDV_ROOT = RESULTS / 'logs', RESULTS / 'data', RESULTS / 'rdv'
    LOG.mkdir()
    write_new(RESULTS / 'execution.json', json.dumps({
        'execution_id': str(uuid.uuid4()), 'started_at_unix_ns': time.time_ns(),
        'binary_dir': str(BIN), 'results_dir': str(RESULTS),
        'binary_sha256': {name: hashlib.sha256((BIN / name).read_bytes()).hexdigest()
                          for name in ('unleash', 'unleashd')},
        'ollama_relay_url': OPTIONS.ollama_relay_url,
    }, indent=2) + '\n')


def record(name, ok, detail):
    checks.append({'name': name, 'status': 'passed' if ok else 'failed', 'detail': detail})
    print(json.dumps(checks[-1], ensure_ascii=False), flush=True)


def execute(name, args, expected=0):
    global counter
    counter += 1
    stem = f'{counter:03d}-{name}'
    write_new(LOG / (stem + '.command.json'), json.dumps([str(x) for x in args]))
    started_at = time.time_ns()
    result = subprocess.run([str(x) for x in args], capture_output=True, timeout=40)
    write_new(LOG / (stem + '.stdout'), result.stdout)
    write_new(LOG / (stem + '.stderr'), result.stderr)
    write_new(LOG / (stem + '.exit'), str(result.returncode) + '\n')
    write_new(LOG / (stem + '.timing.json'), json.dumps({
        'started_at_unix_ns': started_at, 'finished_at_unix_ns': time.time_ns()}))
    if result.returncode != expected:
        raise RuntimeError(f'{stem}: exit {result.returncode}, expected {expected}: {result.stderr.decode()}')
    return json.loads(result.stdout) if result.stdout else None


def query(op, payload=None, project=PROJECT):
    args = [BIN / 'unleash', '--json', '--socket', socket, 'op', 'query', op]
    if project:
        args += ['--project', project]
    if payload is not None:
        path = LOG / f'payload-{counter+1:03d}.json'
        write_new(path, json.dumps(payload))
        args += ['--payload', '@' + str(path)]
    response = execute(op, args)
    return response.get('receipt', response)


def command(op, aggregate, revision, payload=None, project=PROJECT):
    args = [BIN / 'unleash', '--json', '--socket', socket, 'op', 'command', op,
            '--aggregate', aggregate, '--expected-revision', str(revision)]
    if project:
        args += ['--project', project]
    if payload is not None:
        path = LOG / f'payload-{counter+1:03d}.json'
        write_new(path, json.dumps(payload))
        args += ['--payload', '@' + str(path)]
    response = execute(op, args)
    return response.get('receipt', response)


def value(response):
    return response.get('result', response.get('value', response))


def wait_run(run_id, states, timeout=20):
    deadline = time.monotonic() + timeout
    while True:
        run = value(query('GetRun', {'run_id': run_id}))
        if run['state'] in states:
            return run
        if time.monotonic() >= deadline:
            raise RuntimeError(f'run {run_id} still {run["state"]}, expected {states}')
        time.sleep(0.03)


def publish_flow(label, count):
    draft, report = str(uuid.uuid4()), str(uuid.uuid4())
    workflow_id = 'audit.journey.' + label + '.' + draft
    actions = [{'id': f'observe_{i}', 'kind': 'action',
                'operation': {'id': 'demo.data.observe', 'version': 1},
                'contract_profile': {'id': 'demo.contract.observe', 'version': 1},
                'scope_key': 'implementation', 'inputs': {}, 'timeout_seconds': 5,
                'max_attempts': 1, 'retry_policy': 'never'} for i in range(count)]
    document = {'schema_version': 'unleash.workflow.v1.2', 'workflow_id': workflow_id,
                'version': 1, 'name': 'Standalone nominal journey ' + label,
                'description': 'Synthetic local observation actions; no model or external service.',
                'model_policy': 'forbidden', 'bindings': {},
                'budget': {'max_duration_seconds': 60, 'max_step_activations': count+1,
                           'max_llm_calls': 0, 'max_output_tokens': 0,
                           'max_cost_microusd': 0, 'max_agent_executions': 0,
                           'max_concurrent_action_executions': 1},
                'body': {'id': 'journey', 'kind': 'sequence', 'steps': actions},
                'completion': {'success_when': {'op': 'eq',
                               'path': '/results/journey/status', 'value': 'succeeded'}}}
    digest = 'sha256:' + hashlib.sha256(json.dumps(document, sort_keys=True,
                              separators=(',', ':'), ensure_ascii=False).encode()).hexdigest()
    command('CreateWorkflowDraft', draft, 0,
            {'source': {'kind': 'text', 'text': json.dumps(document)}})
    draft_read = value(query('GetWorkflowDraft', {'draft_id': draft}))
    command('ValidateWorkflowDraft', report, 0,
            {'draft_id': draft, 'draft_revision': 1, 'catalogue_snapshot_ref': None})
    validation = value(query('GetWorkflowValidation', {'validation_report_id': report}))
    record(label + '_validation', validation.get('status') == 'valid', validation)
    if validation.get('status') != 'valid':
        raise RuntimeError('nominal workflow failed validation')
    publication = command('PublishWorkflowVersion', draft, 1,
             {'draft_id': draft, 'draft_revision': 1, 'validation_report_id': report,
              'normalized_digest': digest, 'workflow_id': workflow_id,
              'expected_previous_version': 0})
    record(label + '_publication', bool(publication.get('result_ref')), publication)
    return workflow_id, digest


def create_run(flow, scope):
    run = str(uuid.uuid4())
    command('CreateRun', run, 0,
            {'mission_id': MISSION,
             'source': {'kind': 'workflow_version', 'id': flow[0], 'version': 1, 'digest': flow[1]},
             'purpose': 'operational', 'predecessor_run_id': None,
             'selection_reason': 'Standalone synthetic nominal journey', 'scope_ref': scope})
    return run


def install_counted_ollama_profile(request_counter):
    connection_before, connection_after = request_counter.witness_connection_only()
    record('counter_tcp_is_not_http',
           connection_after['tcp_connections'] - connection_before['tcp_connections'] == 1
           and connection_after['http_requests'] == connection_before['http_requests'],
           {'before': connection_before, 'after': connection_after})
    status, content = request_counter.witness_tags()
    witness = request_counter.snapshot()
    tags = json.loads(content)
    models = tags.get('models', [])
    record('counter_witness_tags', status == 200 and len(models) > 0
           and witness['tcp_connections'] >= 1 and witness['http_requests'] == 1
           and witness['generation_requests'] == 0,
           {'status': status, 'response_sha256': hashlib.sha256(content).hexdigest(),
            'models_count': len(models), 'counter': witness})
    if status != 200 or not models:
        raise RuntimeError('the real Ollama tags witness did not return an installed model')
    model = models[0].get('name', models[0].get('model'))
    profile_id = str(uuid.uuid4())
    profile = {'provider_kind': 'ollama', 'dialect': {'kind': 'ollama_chat', 'version': 1},
               'endpoint': request_counter.url, 'model': model, 'locality': 'local_only',
               'server_management': 'user_managed', 'auth': {'kind': 'none'},
               'limits': {'max_inflight': 1, 'connect_timeout_ms': 2000,
                          'queue_timeout_ms': 1000, 'load_timeout_ms': 5000,
                          'first_token_timeout_ms': 2000, 'generation_timeout_ms': 2000},
               'declared_capabilities': ['text'], 'pricing': {'kind': 'none_local'}}
    receipt = command('SetProviderProfile', profile_id, 0, profile)
    view = value(query('GetProviderProfile', {'profile_id': profile_id, 'profile_version': 1}))
    normalized = dict(profile, endpoint=request_counter.url + '/')
    expected_configuration = {'schema_version': 1, 'profile_id': profile_id, 'profile_version': 1,
                              'project_id': PROJECT, 'payload': normalized,
                              'secret_binding': None, 'catalog_binding': None}
    expected_digest = 'sha256:' + hashlib.sha256(json.dumps(expected_configuration,
                      sort_keys=True, separators=(',', ':'), ensure_ascii=False).encode()).hexdigest()
    write_new(LOG / 'ollama-profile-expected.json', json.dumps(expected_configuration, indent=2))
    record('ollama_profile_present', view.get('configuration_digest') == expected_digest
           and view.get('configuration_receipt_id') == receipt['receipt_id']
           and view.get('profile_id') == profile_id and view.get('profile_version') == 1,
           {'readback': view, 'expected_configuration': expected_configuration,
            'expected_configuration_digest': expected_digest})
    return profile_id


def verify_forbidden_window(run_id, request_counter, before):
    receipt = command('CreateReportSnapshot', str(uuid.uuid4()), 0,
                      {'subject': {'kind': 'run', 'id': run_id}, 'format': 'json',
                       'sections': ['outcome', 'costs'], 'include_model_summary': False})
    report_id = receipt['result_ref'].removeprefix('report:')
    report = value(query('GetReportSnapshot', {'report_id': report_id}))
    costs = report.get('sections', {}).get('costs', {})
    runs = report.get('sections', {}).get('outcome', {}).get('runs', {})
    record('forbidden_run_model_calls_zero', report.get('subject_id') == run_id
           and runs.get('total') == 1 and runs.get('succeeded') == 1
           and costs.get('model_calls_count') == 0 and costs.get('unknown_count') == 0,
           report)
    after = request_counter.snapshot()
    delta = {key: after[key] - before[key] for key in
             ('tcp_connections', 'http_requests', 'generation_requests')}
    observation = {'run_id': run_id, 'before': before, 'after': after, 'delta': delta}
    write_new(LOG / 'forbidden-counter-window.json', json.dumps(observation, indent=2))
    record('forbidden_generation_requests_zero', delta['generation_requests'] == 0, observation)


def report_and_artifact():
    report_aggregate = str(uuid.uuid4())
    receipt = command('CreateReportSnapshot', report_aggregate, 0,
            {'subject': {'kind': 'mission', 'id': MISSION}, 'format': 'json',
             'sections': ['outcome', 'deliverables', 'evidence', 'costs']})
    report_id = receipt['result_ref'].removeprefix('report:')
    report = value(query('GetReportSnapshot', {'report_id': report_id}))
    record('mission_report', report.get('status') in ('complete', 'partial'), report)
    export = command('ExportReport', str(uuid.uuid4()), 0,
                     {'report_id': report_id, 'format': 'json', 'include_evidence_refs': True})
    artifact_ref = export['result_ref']
    offset, content, offsets = 0, bytearray(), []
    while True:
        block = value(query('ReadArtifact', {'artifact_ref': artifact_ref,
                              'offset_bytes': offset, 'limit_bytes': 1024}))
        content.extend(base64.b64decode(block['data_base64'], validate=True))
        offsets.append(offset)
        offset = block['next_offset_bytes']
        if offset is None:
            break
    digest = hashlib.sha256(content).hexdigest()
    artifact = json.loads(content)
    write_new(LOG / 'report-export.json', content)
    record('ReadArtifact_complete', artifact_ref.endswith('sha256:' + digest),
           {'bytes': len(content), 'sha256': digest, 'artifact_ref': artifact_ref,
            'offsets': offsets, 'exported_keys': sorted(artifact)})


def finish_nominal_control(control_run, resumed, scope, seed_run):
    resumed_end = wait_run(control_run, {'succeeded', 'failed'})
    record('resumed_run_succeeded', resumed_end['state'] == 'succeeded'
           and len(resumed_end.get('replay_actions', [])) == 100, resumed_end)
    cancellation_run = create_run(('devseed.alpha.ready', seed_run['definition_hash']), scope)
    command('CancelRun', cancellation_run, 1, {'reason': 'cancel before dispatch'})
    cancelled = wait_run(cancellation_run, {'cancelled', 'failed'})
    record('prepared_run_cancelled', cancelled['state'] == 'cancelled', cancelled)


def main(finish_control=finish_nominal_control):
    global socket
    configure()
    seed = execute('dev-seed', [BIN / 'unleash', '--json', 'dev', 'seed',
                               '--data-root', DATA_ROOT, '--rendezvous-dir', RDV_ROOT])
    record('dev_seed_17_steps', len(seed['steps']) == 17 and len(seed['applied']) == 17, seed)
    request_counter = RequestCounter(OPTIONS.ollama_relay_url) if OPTIONS.ollama_relay_url else None
    stdout = (LOG / 'daemon.stdout').open('xb')
    stderr = (LOG / 'daemon.stderr').open('xb')
    daemon = subprocess.Popen([str(BIN / 'unleashd'), '--foreground', '--ready-json',
                               '--data-root', str(DATA_ROOT),
                               '--rendezvous-dir', str(RDV_ROOT)],
                              stdout=stdout, stderr=stderr)
    try:
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            lines = (LOG / 'daemon.stdout').read_text().splitlines()
            if lines:
                ready = json.loads(lines[0])
                socket = ready['socket_path']
                break
            if daemon.poll() is not None:
                raise RuntimeError('daemon exited before ready')
            time.sleep(0.02)
        else:
            raise RuntimeError('daemon readiness timed out')
        write_new(LOG / 'ready.json', json.dumps(ready, indent=2))
        project = value(query('GetProject', {}))
        mission = value(query('GetMission', {'mission_id': MISSION}))
        run = value(query('GetRun', {'run_id': RUN}))
        record('seed_public_objects', project['revision'] == 2 and mission['state'] == 'active'
               and run['state'] == 'prepared', {'project': project, 'mission': mission, 'run': run})
        scope = run['plan']['scope_manifest_hash']
        command('StartRun', RUN, run['revision'], {})
        failed = wait_run(RUN, {'failed'})
        record('seed_explicit_fail', failed['state'] == 'failed', failed)
        if request_counter:
            install_counted_ollama_profile(request_counter)
            counter_before = request_counter.snapshot()
        success_run = create_run(publish_flow('success', 3), scope)
        command('StartRun', success_run, 1, {})
        succeeded = wait_run(success_run, {'succeeded', 'failed'})
        record('workflow_succeeded', succeeded['state'] == 'succeeded'
               and len(succeeded.get('replay_actions', [])) == 3
               and all(action['state'] == 'observed_success'
                       for action in succeeded.get('replay_actions', [])), succeeded)
        if request_counter:
            verify_forbidden_window(success_run, request_counter, counter_before)
        control_run = create_run(publish_flow('control', 100), scope)
        command('StartRun', control_run, 1, {})
        command('PauseRun', control_run, 2, {'reason': 'nominal journey pause'})
        paused = wait_run(control_run, {'paused', 'succeeded', 'failed'})
        record('run_paused', paused['state'] == 'paused', paused)
        if paused['state'] != 'paused':
            raise RuntimeError('control run completed before pause; timing precondition not met')
        command('ResumeRun', control_run, paused['revision'], {'reason': 'nominal journey resume'})
        resumed = value(query('GetRun', {'run_id': control_run}))
        record('run_resumed', resumed['state'] == 'running', resumed)
        finish_control(control_run, resumed, scope, run)
        report_and_artifact()
    finally:
        if socket:
            try:
                status = value(query('GetDaemonStatus', project=None))
                command('StopDaemon', ready['authority_generation'], status.get('revision', 0),
                        {'reason': 'nominal journey complete'}, project=None)
            except Exception as error:
                write_new(LOG / 'stop-error.txt', str(error))
        try:
            daemon.wait(timeout=10)
        except subprocess.TimeoutExpired:
            daemon.terminate()
            daemon.wait(timeout=10)
        stdout.close()
        stderr.close()
        if request_counter:
            request_counter.close()
            write_new(LOG / 'counter-final.json', json.dumps(request_counter.snapshot(), indent=2))
        record('owned_daemon_stopped', daemon.returncode == 0, {'exit_code': daemon.returncode})
        write_new(LOG / 'summary.json', json.dumps(checks, ensure_ascii=False, indent=2))


if __name__ == '__main__':
    main()
    sys.exit(1 if any(check['status'] != 'passed' for check in checks) else 0)
