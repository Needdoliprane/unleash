// SPDX-License-Identifier: Apache-2.0
//! T-F011-003 / REQ-TERM-003: expiration creates a new control intent, never a renewal.
//! This exercises the real Store port with synthetic OS facts; native rotation is tested separately.
use super::*;

#[test]
fn t_f011_003_expired_own_control_prepares_fresh_lease_in_same_incarnation() {
    let (store, clock, _fault, allocation, _directory) = observed(false);
    let expires = allocation.context.lease_expires_at;
    clock.set_utc_ms(expires.as_i64());
    let before = counts(&store);
    let request = registered_request(&store, &allocation, CONTROL + 0x710);
    let outcome = store.commit_command(request.clone()).expect(
        "AcquireTerminal after its own lease expires must prepare fresh control, not renew it",
    );
    let CommitOutcome::Committed(receipt) = outcome else {
        panic!("a new explicit acquisition must commit its own receipt")
    };
    let control = store
        .inspect_terminal_control_request(&request.actor_id, request.envelope.command_id)
        .unwrap()
        .value
        .expect("expiration must prepare a new control capability");
    let c = &control.context;
    assert_eq!(c.previous_lease_id, allocation.context.lease_id);
    assert_ne!(c.next_lease_id, c.previous_lease_id);
    assert_eq!(c.previous_epoch, allocation.context.daemon_epoch);
    assert_eq!(c.daemon_epoch, c.previous_epoch);
    assert_eq!(c.previous_fence, allocation.context.resource_fence);
    assert!(c.next_fence > c.previous_fence);
    assert_eq!(c.previous_control_revision, Revision::INITIAL);
    assert!(c.expires_at_ms > expires);
    assert!(
        c.release_source.is_none(),
        "expiry is not a native retirement"
    );
    let source = c
        .expired_control
        .as_ref()
        .expect("writer-certified expiry source");
    assert_eq!(source.previous_lease_id, c.previous_lease_id);
    assert_eq!(source.previous_epoch, c.previous_epoch);
    assert_eq!(source.previous_fence, c.previous_fence);
    assert_eq!(source.expires_at_ms, expires);
    assert_eq!(source.observed_at_ms, expires);
    assert_eq!(control.state, TerminalControlState::Prepared);
    assert!(control.dispatch_id.is_none());
    assert!(control.broker_dispatch_id.is_none());
    assert!(control.broker_action_state.is_none());
    assert_eq!(
        state(&store, &control),
        (0, c.previous_lease_id.to_string(), 1, 1, 3),
        "the accepted intent grants no control and retains all capacity holds"
    );
    assert!(
        store
            .inspect_terminal_renewal_request(&request.actor_id, request.envelope.command_id)
            .unwrap()
            .value
            .is_none()
    );
    let mut expected = before;
    expected.6 += 1;
    assert_eq!(counts(&store), expected);
    clock.set_utc_ms(expires.as_i64() + 1);
    assert!(matches!(
        store.commit_command(request),
        Ok(CommitOutcome::IdempotentReplay(ref replay)) if replay == &receipt
    ));
    assert_eq!(
        counts(&store),
        expected,
        "replay creates no second acquisition"
    );
    let old_expiry = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT expires_at_ms FROM resource_leases WHERE lease_id=?1",
                [c.previous_lease_id.to_string()],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .unwrap();
    assert_eq!(
        old_expiry,
        expires.as_i64(),
        "the expired lease is never renewed"
    );
}

fn input_request(
    store: &UnleashStore,
    allocation: &TerminalAllocationRecord,
    n: u128,
) -> CommitCommandRequest {
    use unleash_store::terminal_allocations::terminal_input_types::TerminalInputRequest;
    let input = TerminalInputRequest {
        terminal_id: allocation.context.terminal_id,
        process_run_uuid: allocation.context.process_run_uuid,
        lease_id: allocation.context.lease_id,
        fence: allocation.context.resource_fence,
        input_seq: 1,
        payload_bytes: b"expiry-no-native-effect\n".to_vec(),
    };
    let mut command = registered_request(store, allocation, n);
    command.envelope.command_type = "SendTerminalInput".into();
    command
        .envelope
        .payload
        .clone_from(serde_json::to_value(&input).unwrap().as_object().unwrap());
    command.receipt_state = ReceiptState::Completed;
    command.mutation = CommandMutation::PrepareTerminalInput {
        caller: CallerAuthority {
            actor_id: command.actor_id.clone(),
            role: CallerRole::HumanOperator,
        },
        request: input,
    };
    command
}

#[test]
fn t_f011_005_expired_input_is_refused_without_an_intention_or_effect() {
    let (store, clock, _fault, allocation, _directory) = observed(false);
    clock.set_utc_ms(allocation.context.lease_expires_at.as_i64());
    let before = counts(&store);
    let request = input_request(&store, &allocation, CONTROL + 0x720);
    assert!(matches!(
        store.commit_command(request.clone()),
        Err(StoreError::StaleFence { .. })
    ));
    assert!(
        store
            .inspect_terminal_input_request(&request.actor_id, request.envelope.command_id)
            .unwrap()
            .value
            .is_none()
    );
    assert_eq!(counts(&store), before);
}

#[test]
fn t_f011_003_expiration_does_not_bypass_authority_or_pending_effects() {
    for case in [
        "actor",
        "future_epoch",
        "boot",
        "suspect_lease",
        "suspect_process",
        "uncertain_clock",
        "pending_renewal",
        "pending_input",
        "revision",
        "process_run",
    ] {
        let (store, clock, _fault, allocation, _directory) = observed(false);
        match case {
            "future_epoch" => store
                .execute_in_writer_tx(WriteCriticality::Critical, |tx, _| {
                    tx.execute("UPDATE resource_leases SET daemon_epoch=daemon_epoch+1", [])?;
                    Ok(())
                })
                .unwrap(),
            "boot" => store
                .execute_in_writer_tx(WriteCriticality::Critical, |tx, _| {
                    tx.execute(
                        "UPDATE resource_leases SET boot_identity='foreign-boot'",
                        [],
                    )?;
                    Ok(())
                })
                .unwrap(),
            "suspect_lease" => store
                .execute_in_writer_tx(WriteCriticality::Critical, |tx, _| {
                    tx.execute("UPDATE resource_leases SET state='suspect'", [])?;
                    Ok(())
                })
                .unwrap(),
            "suspect_process" => store
                .execute_in_writer_tx(WriteCriticality::Critical, |tx, _| {
                    tx.execute("UPDATE processes SET state='suspect'", [])?;
                    Ok(())
                })
                .unwrap(),
            "uncertain_clock" => store
                .config()
                .clock_uncertain
                .store(true, Ordering::Release),
            "pending_renewal" => {
                store
                    .commit_command(registered_request(&store, &allocation, CONTROL + 0x721))
                    .unwrap();
            }
            "pending_input" => {
                store
                    .commit_command(input_request(&store, &allocation, CONTROL + 0x722))
                    .unwrap();
            }
            _ => {}
        }
        clock.set_utc_ms(allocation.context.lease_expires_at.as_i64());
        let mut request = registered_request(&store, &allocation, CONTROL + 0x723);
        match case {
            "actor" => {
                request.actor_id = ActorId::new("uid:fixture-bob").unwrap();
                let CommandMutation::PrepareTerminalControl { caller, .. } = &mut request.mutation
                else {
                    unreachable!()
                };
                caller.actor_id = request.actor_id.clone();
            }
            "revision" => request.envelope.expected_revision = Revision::new(1),
            "process_run" => {
                let CommandMutation::PrepareTerminalControl {
                    request: control, ..
                } = &mut request.mutation
                else {
                    unreachable!()
                };
                control.process_run_uuid = ProcessRunUuid::from_u128(0xf011_71ff);
                request.envelope.payload = serde_json::to_value(control)
                    .unwrap()
                    .as_object()
                    .unwrap()
                    .clone();
            }
            _ => {}
        }
        let before = counts(&store);
        assert!(
            store.commit_command(request.clone()).is_err(),
            "ineligible expiry source accepted: {case}"
        );
        assert_eq!(counts(&store), before, "refusal changed resources: {case}");
        assert!(
            store
                .inspect_terminal_control_request(&request.actor_id, request.envelope.command_id)
                .unwrap()
                .value
                .is_none(),
            "refusal prepared a capability: {case}"
        );
    }
}

#[test]
fn t_f011_003_expired_control_permit_rollback_preserves_source_and_replay() {
    let (store, clock, fault, allocation, _directory) = observed(false);
    clock.set_utc_ms(allocation.context.lease_expires_at.as_i64());
    let request = registered_request(&store, &allocation, CONTROL + 0x730);
    let accepted = store.commit_command(request.clone()).unwrap();
    let control = store
        .inspect_terminal_control_request(&request.actor_id, request.envelope.command_id)
        .unwrap()
        .value
        .unwrap();
    let before = state(&store, &control);
    let (dispatch, _unknown) = control_dispatch(&store, &control);
    let BrokerPhase::Dispatch { dispatch_id, .. } = dispatch.phase else {
        unreachable!()
    };
    fault.armed.store(true, Ordering::Release);
    let c = &control.context;
    let result = store.resolve_terminal_control(ResolveTerminalControlRequest {
        action_id: c.action_id,
        dispatch_id,
        authority_generation: c.authority_generation,
        expected_revision: control.revision,
        context_digest: control.context_digest,
        caller: CallerAuthority {
            actor_id: c.actor_id.clone(),
            role: CallerRole::HumanOperator,
        },
    });
    assert!(matches!(result, Err(StoreError::CutpointInjected { .. })));
    assert_eq!(
        state(&store, &control),
        before,
        "rollback cannot revoke the source or reserve a fence"
    );
    let after = store
        .inspect_terminal_control_request(&request.actor_id, request.envelope.command_id)
        .unwrap()
        .value
        .unwrap();
    assert_eq!(after.state, TerminalControlState::Prepared);
    assert!(after.dispatch_id.is_none());
    assert_eq!(
        after.broker_dispatch_id,
        Some(dispatch_id),
        "the original dispatch marker is retained"
    );
    assert_eq!(after.context_digest, control.context_digest);
    assert_eq!(after.context.expired_control, c.expired_control);
    let CommitOutcome::Committed(receipt) = accepted else {
        unreachable!()
    };
    assert!(
        matches!(store.commit_command(request), Ok(CommitOutcome::IdempotentReplay(ref replay)) if replay==&receipt)
    );
    assert!(
        store
            .commit_command(registered_request(&store, &allocation, CONTROL + 0x731))
            .is_err(),
        "another acquisition cannot bypass the pending exact dispatch"
    );
    assert_eq!(state(&store, &control), before);
}
