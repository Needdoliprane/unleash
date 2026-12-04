#!/usr/bin/env python3
"""Public-API continuity probe: queued pause, owned-daemon SIGKILL, reopen, cancel.

Place beside journey_probe.py and its helper. Uses the same UNLEASH_BIN_DIR and
exclusive --results-dir options. Optional UNLEASH_EXPECT_CLI_SHA256 and
UNLEASH_EXPECT_DAEMON_SHA256 pin exact binaries. No relay, model or SQL access.
Only the direct subprocess launched by this script can receive SIGKILL.
"""
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

sys.dont_write_bytecode = True
import journey_probe as journey


owners = []


class OwnedDaemon:
    def __init__(self, label):
        if any(owner.process.poll() is None for owner in owners):
            raise RuntimeError('refusing a second live daemon owned by this probe')
        self.label = label
        self.stdout_path = journey.LOG / (label + '-daemon.stdout')
        self.stdout = self.stdout_path.open('xb')
        self.stderr = (journey.LOG / (label + '-daemon.stderr')).open('xb')
        self.arguments = [str(journey.BIN / 'unleashd'), '--foreground', '--ready-json',
                          '--data-root', str(journey.DATA_ROOT),
                          '--rendezvous-dir', str(journey.RDV_ROOT)]
        self.process = subprocess.Popen(self.arguments, stdout=self.stdout, stderr=self.stderr)
        owners.append(self)
        self.ready = None
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            lines = self.stdout_path.read_text().splitlines()
            if lines:
                self.ready = json.loads(lines[0])
                journey.socket = self.ready['socket_path']
                journey.write_new(journey.LOG / (label + '-ready.json'),
                                  json.dumps(self.ready, indent=2))
                return
            if self.process.poll() is not None:
                raise RuntimeError(f'{label} daemon exited before readiness')
            time.sleep(0.02)
        raise RuntimeError(f'{label} daemon readiness timed out')

    def abrupt_stop(self):
        if self.process.poll() is not None:
            raise RuntimeError('owned daemon already exited; refusing to signal any PID')
        identity = {'pid': self.process.pid, 'parent_pid': os.getpid(),
                    'arguments': self.arguments, 'signal': 'SIGKILL'}
        proc = Path('/proc') / str(self.process.pid)
        if Path('/proc').is_dir():
            command = (proc / 'cmdline').read_bytes().split(b'\0')
            actual = [part.decode() for part in command if part]
            stat = (proc / 'stat').read_text()
            fields = stat[stat.rfind(')') + 2:].split()
            if actual != self.arguments or int(fields[1]) != os.getpid():
                raise RuntimeError('owned-child identity differs; refusing SIGKILL')
            identity['observed_arguments'] = actual
            identity['linux_start_ticks'] = fields[19]
        journey.write_new(journey.LOG / 'abrupt-stop-owned-identity.json',
                          json.dumps(identity, indent=2))
        self.process.kill()
        self.process.wait(timeout=10)
        journey.record('unique_owned_daemon_sigkill', self.process.returncode == -signal.SIGKILL,
                       dict(identity, exit_code=self.process.returncode))

    def close(self):
        if self.process.poll() is None:
            if self.ready:
                journey.socket = self.ready['socket_path']
                status = journey.value(journey.query('GetDaemonStatus', project=None))
                journey.command('StopDaemon', self.ready['authority_generation'],
                                status.get('revision', 0), {'reason': 'restart probe finished'},
                                project=None)
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.terminate()
                self.process.wait(timeout=10)
        self.stdout.close()
        self.stderr.close()


def overview():
    return journey.value(journey.query('GetOverview', {}, project=None))


def wait_capacity_empty(timeout=10):
    deadline = time.monotonic() + timeout
    while True:
        current = overview()
        if current.get('active_slots') == 0:
            return current
        if time.monotonic() >= deadline:
            return current
        time.sleep(0.03)


def main():
    journey.configure()
    if journey.OPTIONS.ollama_relay_url:
        raise RuntimeError('this continuity probe does not use a relay or model')
    hashes = {name: hashlib.sha256((journey.BIN / name).read_bytes()).hexdigest()
              for name in ('unleash', 'unleashd')}
    expected = {'unleash': os.environ.get('UNLEASH_EXPECT_CLI_SHA256'),
                'unleashd': os.environ.get('UNLEASH_EXPECT_DAEMON_SHA256')}
    journey.record('exact_selected_binaries',
                   all(not expected[name] or hashes[name] == expected[name] for name in hashes),
                   {'observed': hashes, 'expected': expected})
    if any(expected[name] and hashes[name] != expected[name] for name in hashes):
        raise RuntimeError('binary pin differs; no daemon was launched')
    seed = journey.execute('dev-seed', [journey.BIN / 'unleash', '--json', 'dev', 'seed',
                         '--data-root', journey.DATA_ROOT, '--rendezvous-dir', journey.RDV_ROOT])
    journey.record('fresh_dev_seed', len(seed['applied']) == 17, seed)
    try:
        first = OwnedDaemon('before')
        seeded_run = journey.value(journey.query('GetRun', {'run_id': journey.RUN}))
        scope = seeded_run['plan']['scope_manifest_hash']
        baseline = overview()
        journey.record('fresh_capacity_empty', baseline.get('active_slots') == 0
                       and baseline.get('configured_limit') == 5
                       and baseline.get('hard_max_limit') == 50, baseline)
        flow = journey.publish_flow('restart', 100)
        target = journey.create_run(flow, scope)
        journey.command('StartRun', target, 1, {})
        pause_receipt = journey.command('PauseRun', target, 2,
                                        {'reason': 'continuity probe: pause queued replay'})
        paused = journey.wait_run(target, {'paused', 'succeeded', 'failed'})
        workers = paused.get('replay_workers', [])
        queued = paused['state'] == 'paused' and len(workers) == 1
        queued = queued and workers[0]['state'] == 'queued' and workers[0]['fence'] == 0
        queued = queued and not paused.get('replay_actions')
        journey.record('paused_while_replay_queued', queued,
                       {'receipt': pause_receipt, 'run': paused})
        if not queued:
            raise RuntimeError('queued-pause precondition was not observed; no abrupt stop performed')
        before_capacity = overview()
        journey.record('paused_queue_has_no_active_slot', before_capacity.get('active_slots') == 0,
                       before_capacity)
        first.abrupt_stop()
        second = OwnedDaemon('after')
        identity_preserved = (second.ready['authority_generation'] == first.ready['authority_generation']
                              and second.ready['stream_id'] == first.ready['stream_id']
                              and second.ready['daemon_epoch'] > first.ready['daemon_epoch']
                              and second.ready['daemon_instance_id'] != first.ready['daemon_instance_id'])
        journey.record('same_store_new_daemon_incarnation', identity_preserved,
                       {'before': first.ready, 'after': second.ready})
        recovered = journey.value(journey.query('GetRun', {'run_id': target}))
        journey.record('paused_run_survives_abrupt_stop', recovered['state'] == 'paused'
                       and recovered['definition_hash'] == paused['definition_hash']
                       and not recovered.get('replay_actions'), recovered)
        cancel_receipt = journey.command('CancelRun', target, recovered['revision'],
                                         {'reason': 'cancel paused replay after daemon restart'})
        terminal = journey.wait_run(target, {'cancelled', 'failed', 'succeeded'})
        journey.record('cancel_receipt_and_terminal_state', terminal['state'] == 'cancelled'
                       and bool(cancel_receipt.get('receipt_id'))
                       and terminal['revision'] == cancel_receipt['new_revision']
                       and not terminal.get('replay_actions'),
                       {'receipt': cancel_receipt, 'run': terminal})
        capacity = wait_capacity_empty()
        journey.record('no_capacity_retained_after_cancel', capacity.get('active_slots') == 0,
                       {'before_pause': before_capacity, 'after_cancel': capacity,
                        'limit': 'GetOverview exposes occupancy, not a reservation release receipt; '
                                 'the queued worker held no slot before interruption.'})
        witness = journey.create_run(journey.publish_flow('after_restart', 3), scope)
        journey.command('StartRun', witness, 1, {})
        completed = journey.wait_run(witness, {'succeeded', 'failed'})
        journey.record('capacity_usable_by_next_replay', completed['state'] == 'succeeded'
                       and len(completed.get('replay_actions', [])) == 3
                       and all(action['state'] == 'observed_success'
                               for action in completed.get('replay_actions', [])), completed)
        final_capacity = wait_capacity_empty()
        journey.record('next_replay_releases_occupancy', final_capacity.get('active_slots') == 0,
                       final_capacity)
        end_hashes = {name: hashlib.sha256((journey.BIN / name).read_bytes()).hexdigest()
                      for name in hashes}
        journey.record('binaries_unchanged', end_hashes == hashes, end_hashes)
    finally:
        for owner in reversed(owners):
            owner.close()
        journey.record('owned_daemons_reaped', all(owner.process.poll() is not None for owner in owners),
                       [{'label': owner.label, 'pid': owner.process.pid,
                         'exit_code': owner.process.returncode} for owner in owners])
        journey.write_new(journey.LOG / 'summary.json', json.dumps(journey.checks, indent=2))


if __name__ == '__main__':
    main()
    sys.exit(0 if all(row['status'] == 'passed' for row in journey.checks) else 1)
