#!/usr/bin/env python3
"""Bounded normal-operation reproducer for cancellation at replay admission.

Requires journey_probe.py and ollama_request_counter.py beside this file.
Uses the same UNLEASH_BIN_DIR and --results-dir options. Exit 1 means cancellation
did not complete within 20 seconds. Scheduling may let all attempts pass.
Only synthetic local workflows are created in the assigned audit sandbox.
"""
import sys
sys.dont_write_bytecode = True
import journey_probe as journey


def cancellation_race(control_run, resumed, scope, seed_run):
    for attempt in range(1, 6):
        if attempt > 1:
            control_run = journey.create_run(journey.publish_flow('cancel_' + str(attempt), 100), scope)
            journey.command('StartRun', control_run, 1, {})
            journey.command('PauseRun', control_run, 2, {'reason': 'pause before replay admission'})
            paused = journey.wait_run(control_run, {'paused', 'succeeded', 'failed'})
            if paused['state'] != 'paused':
                journey.record('cancel_race_pause_' + str(attempt), False, paused)
                return
            journey.command('ResumeRun', control_run, paused['revision'], {'reason': 'resume then cancel'})
            resumed = journey.value(journey.query('GetRun', {'run_id': control_run}))
        journey.command('CancelRun', control_run, resumed['revision'], {'reason': 'cancel after resume'})
        try:
            end = journey.wait_run(control_run, {'cancelled', 'succeeded', 'failed'}, timeout=20)
            journey.record('cancel_race_attempt_' + str(attempt), end['state'] == 'cancelled', end)
        except RuntimeError as error:
            end = journey.value(journey.query('GetRun', {'run_id': control_run}))
            journey.record('cancel_race_attempt_' + str(attempt), False,
                           {'error': str(error), 'run': end})
            return


if __name__ == '__main__':
    journey.main(cancellation_race)
    sys.exit(1 if any(check['status'] != 'passed' for check in journey.checks) else 0)
