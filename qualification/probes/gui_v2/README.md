# Chromium qualification replays

These development probes exercise the production renderer, the real Rust
GuiAppState and an isolated seeded daemon. They are outside the distributed
application. Nothing starts or stops a daemon, installs a dependency, reads an
.env or creates a model mandate implicitly.

## Inputs and launch

Use the project's existing Python Playwright installation and installed Chrome.
Build the renderer normally. Build the unique STDIO adapter with the same Rust
source and toolchain as the daemon, under the shared build owner's lock:

    cargo build -p unleash-gui --example gui_qualification_bridge --all-features --locked --offline

The adapter is an example, never a second product binary or a network IPC
endpoint. Chromium route interception fulfils the synthetic native invoke
requests in-process; the HTTP server serves static renderer assets only.
The adapter calls GuiAppState and its exposed operation catalog, preserving
the real GUI client's daemon authentication and authorization.

Supply UNLEASH_GUI_QA_CONFIG=/absolute/path/inputs.json (or the same JSON in
UNLEASH_GUI_QA_CONFIG_JSON). Required keys: bench (Docker container), bin
(immutable daemon/CLI directory inside it), runtime (owned runtime parent),
evidence_root (absolute host output root). Also provide dist (host renderer
bundle), bridge (the compiled example inside Docker), project (the public seed
project UUID when different), mission (the active terminal fixture mission), agents_setup and role_source when using Agents.
binary_manifest can instead name the explicit immutable build receipt: its runtime_bin_dir and bridge_binary_relativepath populate bin/bridge, and the complete receipt is retained in runtime evidence. Explicit bin must agree with that manifest. rtk and path can override host tool locations without changing a replay.
The CLI remains subject to the operator's required shell/RTK wrapper.

The owned runtime must retain owner.json and ready.json beside its rdv directory.
Replays check the requested socket against that ownership receipt, the daemon
instance, process start identity, executable hashes and renderer hashes before
and after. Point bin/bridge to the immutable copies actually serving that
runtime, not a mutable Cargo output directory. Capture the input JSON and the
source SHA/build label beside results; a WIP build label is not a release SHA.

    python3 -B qualification/probes/gui_v2/run_journey.py --help
    python3 -B qualification/probes/gui_v2/run_journey.py \
      --socket /absolute/container/runtime/rdv/daemon.sock \
      --dist /absolute/host/renderer/dist --sha VERIFIED_SHA_OR_WIP_LABEL \
      --call journey_smoke:exercise --out /absolute/evidence/run

All --out paths must remain beneath evidence_root. The representative smoke
only reads Reports/Settings through Chromium and rejects any business command
envelope. Other journeys below MUTATE the disposable fixture: coordinate their
resource owners first. --options supplies named JSON arguments to the function;
it never contains credentials or secrets.

## Maintained paths

| Module | Entry points and preparation |
| --- | --- |
| journey_smoke | exercise: read-only boundary check. |
| journey_chat | exercise, exercise_refusal, exercise_forbidden_contract, review_restored_attribution, inspect_model_layout, exercise_cancellation: explicit profile_id/project and real local provider/policy prepared by owner. Chat may invoke that model. |
| journey_run | exercise, exercise_prepared, exercise_readback, matrix_readbacks, complete_previous, graph_label_case, graph_label_matrix: model-forbidden public workflow and its lifecycle; completion resumes observation, never silently repeats a mutation. |
| journey_draft_csv | exercise: public CSV import/draft validation; visual_only can inspect the prepared view. |
| journey_agents | exercise: published role manifest agents_setup, public AssignMission and GUI hierarchy creation. prepare_agents_roles.prepare publishes those roles from an explicit role_source using public operations. |
| journey_agent_links | exercise_reassignment on the owned terminal fixture. exercise_run_link on a fresh isolated fixture with the native catalogue receipt. |
| journey_knowledge_workspace | exercise: fresh roots, adoption/configuration/index/search; exercise_git needs an owned Git checkout at runtime/workspace-fixture, on main with a tracked README.md modified by the line «Modification suivie pour vérifier le diff depuis la GUI.»; exercise_published_role needs the public coordination role; exercise_connector and exercise_knowledge_scope verify mobile scope selection on those prepared resources. No OAuth. |
| journey_terminal_scrollbar | exercise: read an existing terminal and drag its native scrollbar with `--native-scrollbars`. The receipt records the foreground text, buffer row, scroll position and diagnostic scrollbar styling. |
| journey_terminal_bundle | exercise, exercise_geometry, exercise_shortcuts, exercise_network: exclusive terminal_runtime settings writer and available PTY/process slots; socket path at most 103 bytes. No retry after unknown acquisition. |
| journey_dashboard_review | exercise: read the actual overview at the requested text scale and inspect completed configurations, activity labels and contrast. |
| journey_topbar_overview | exercise: public seeded dashboard navigation and two existing real configured workspaces with distinct names and two seeded projects. |
| journey_profiles_reports | exercise_reports, exercise_profiles, exercise_default, exercise_capacity: exact mandate supplied by owner, preference and settings scopes serialized. before_report compares with a real earlier snapshot on the SAME daemon. |

browser_matrix_v2.py captures the root/secondary views at 320/390/768/1440,
light/dark and 100/200 percent. Its --only/--widths/--themes/--scales flags bound
a diagnostic. browser_measure.py records measurable DOM contrast, geometry and
focus; test_browser_measure.py retains the measurement witnesses. SVG, images
and focus still require visual inspection; a successful screenshot is not
proof of a business mutation.

The runner emits result.json with bundle/runtime identity, JS errors, DOM
measurements and returned assertions. BrowserSession emits exchanges.json and
captures; bridge.log is diagnostic working material. A returned function is
labelled function_returned, never an unconditional overall PASS. A function reporting status failed/error gives a failing exit. Browser cleanup is recorded separately.

## Evidence lifecycle

Keep maintained .py/.rs sources here/in crates/unleash-gui/examples, not in the
final audit delivery. Keep active diagnostic logs in the working evidence pack
until their last consumer. After review, the final report directory can contain
only Markdown reports, PNG captures and JSON receipts. ROOT owns import, cleanup
and final acceptance; these probes do not delete another campaign's material.
Lifecycle controllers, model installers, protocol fixtures and one-off audits
are intentionally excluded from this package.

Domain modules deliberately have no duplicate browser CLI. For a graph readback use --call journey_run:exercise_readback --options '{"run_id":"EXISTING_RUN_UUID"}'. For a retained run observation use --call journey_run:complete_previous --options '{"previous":"/absolute/working/result.json"}'. A new call to exercise creates a new run; it is never a substitute for completion or reconciliation.

## Public preparation, no implicit server or model start

Start from an isolated current-schema daemon prepared by its runtime owner with
the official unleash dev seed command. Record that seed receipt and the daemon's
authority_generation. The default synthetic IDs are those of this maintained
seed; project, second_project and mission in the input JSON override them.
Never hand-edit SQLite, assign a role or mission in a fake client response, or
reuse an old receipt after an authority-generation change.

Prepare roots before publishing roles, assigning missions or starting a run.
The runtime owner supplies an existing real Git fixture on main with the
tracked README change described above. prepare_workspace_fixture.py then checks
the exact served binary hash, declares the repository/source and adopts exactly
two roots through ReviseProject, GetWorkspace and ListWorkspaces. It preserves
Beta without an adopted workspace and refuses unexpected identities.

    python3 -B qualification/probes/gui_v2/prepare_workspace_fixture.py --help
    python3 -B qualification/probes/gui_v2/prepare_workspace_fixture.py \
      --socket /container/owned-runtime/rdv/daemon.sock \
      --repo-root /container/owned-runtime/workspace-fixture \
      --directory-root /container/owned-runtime/documents \
      --expected-binary-sha256 HASH_FROM_THE_IMMUTABLE_MANIFEST \
      --out /host/evidence/workspace-preparation

prepare_agents_roles.py publishes actual roles from role_source and records the
published version UUIDs in agents_setup. The Agents/run journeys create a new
public AssignMission using the current GetProject revision, then use the exact
scope returned by MissionAssigned. A prepared-but-refused run is retained; a
changed scope requires a fresh authorized preparation, never a hidden retry.
The terminal fixture additionally requires the explicit active seed mission and
an exclusive terminal_runtime settings/PTY writer.

For local model paths, a separate owner must already provide a genuine Ollama
process and an installed real model in the daemon's namespace. No installer,
server controller, synthetic protocol server or startup command is included.
Record its official executable/version, same-user OS process identity and the
real /api/show model metadata. A server mimicking the protocol does not prove
an Ollama identity or positive local_only attestation.

prepare_local_profile.py reuses the public profile/mandate recipe. Its setup
subcommand requires explicit input JSON fields model_endpoint (origin only,
without /api/chat or credentials), model_name, principal_id (the daemon's actual
authenticated OS principal), model_isolation_mode (the fixture policy approved
by its owner), and optional model_profile_id. It writes one local_only,
user_managed, none_local profile and two exact project mandates: inventory with
zero generation calls/tokens, generation_probe with one call, 64 tokens, 30s and
zero monetary cost. Grants expire after one hour. The policy writer must be
exclusive during setup. The helper never starts a provider or probes on setup.

    python3 -B qualification/probes/gui_v2/prepare_local_profile.py --help
    python3 -B qualification/probes/gui_v2/prepare_local_profile.py \
      --socket /container/owned-runtime/rdv/daemon.sock setup \
      --out /host/evidence/local-profile.json

The explicit probe subcommand takes --setup, --out and --phase. inventory
observes the genuine server catalogue; generation_probe invokes the real local
model and remains subject to daemon attestation, policy, budget and admission.
Do not infer qualification from a successful probe or a persisted default.
Existing or uncertain receipts require inspection; these helpers refuse
blindly repeating their mutations.

journey_cli_tui.py is a maintained read witness for the same immutable CLI and
an actual TUI PTY. It defaults to read-only. An existing durable successful
conversation can be supplied; --exercise-send explicitly sends once through
each client and invokes the prepared local model. terminal_screen.py supplies
one ANSI screen parser shared with graph/TUI checks; no historical audit file
is loaded. Screen witnesses are JSON receipts.

    python3 -B qualification/probes/gui_v2/journey_cli_tui.py --help
    python3 -B qualification/probes/gui_v2/journey_cli_tui.py \
      --socket /container/owned-runtime/rdv/daemon.sock \
      --project PROJECT_UUID --out /host/evidence/cli-tui-reads

These preparation utilities are MUTATING fixture tools and have not been
implicitly executed by the packaging smoke. Full domain results remain tied to
their authors' matching source hashes and runtime receipts; the packaging smoke
only verifies the reusable entry and real transport in read-only mode.

Agents exercise requires a fresh fixture ledger and a fresh output directory: it creates three agents and permanently revokes the worker. agents-progress only reconciles an interrupted attempt; it does not make a completed mutating journey idempotent. For a new renderer preview over those retained resources use --call journey_agents:exercise_layout --options '{"resources":"/absolute/evidence/agents-result.json"}' and the runner width/theme/scale flags. This read-only helper replaces a second browser harness.

`exercise_reassignment` creates two missions, a synthetic agent and two short-lived PTYs in the
selected disposable project. It needs the existing `terminal-v2` environment
profile, two available PTY slots and an isolated mutation window. The fixture
authorizes no model calls. The browser checks the exact role and policy,
opens the terminal of the initial mission, then reassigns the agent and opens
the other terminal. A separate agent in the same project supplies the
negative case. The child processes exit after 120 seconds. After the last
consumer, close each fixture allocation via `StopProcess` for its exact
terminal and run identities and check `TerminalCapacityReleased` before
reusing the capacity.

`exercise_visible_agent_count` reads that existing preparation, selects its
strategic agent and records the graph labels before and after the search.
Pass `{"prepared":"/absolute/evidence/preparation.json"}` to run it after the
PTYs have exited. This check issues only reads.

For `exercise_run_link`, prepare the native catalogue in the shared Docker
bench before starting an isolated daemon. Use a fresh absolute fixture root
with no prior data and the same binaries as the renderer qualification.

    cargo run -p unleash-daemon --example gui_agent_link_catalogue \
      --all-features --locked --offline -- /owned/runtime/agent-links

The helper writes `seed.json` and the synthetic catalogue store without starting
a daemon. Its seeded discovery and evaluation references are fixture data.
Keep the catalogue receipt under evidence_root for the option
`{"catalogue":"/absolute/evidence/seed.json"}`. The journey publishes the
workflow, starts the run, creates the worker agent and queues the native
task through public IPC. Its model policy allows zero calls. Chromium verifies
the published role and its policy, then opens the exact run from the invocation.
It expands the published skill in Studio and checks the metadata for that
exact version.
After successful preparation,
`{"prepared":"/absolute/evidence/preparation.json"}` repeats the run-link
read and navigation without these mutations. The runtime owner starts
and closes the isolated daemon through the usual fixture lifecycle.

For an already indexed workspace, journey_knowledge_workspace:exercise_index accepts project_id, workspace_id and expected_generation in --options. Supplying the exact existing generation makes this a read-only persistence/search witness and records rebuild_executed=false. Omitting expected_generation clicks RebuildIndex once and requires the fixture mutation window. Never reuse the mutating form merely to refresh screenshots.

Chat cancellation uses observe_chat_dispatch only as a qualification oracle: it opens the owned synthetic runtime ledger read-only/query_only and reads dispatch identifiers, epoch and fence for the running turn. It never reads prompts, outputs or capabilities. A durable dispatch intent does not prove that the provider received an HTTP request; Stop and outcome_unknown remain public daemon observations. This oracle is outside the product client.

For a default-preference restart witness, first run journey_profiles_reports:exercise_default with the exact profile_id before the runtime owner restarts the daemon. Retain its default-result.json beside result.json. Afterwards run exercise_default_readback with baseline pointing to that default-result.json and other_project identifying the second seeded project. It requires the same authority/stream and a greater daemon epoch, verifies the exact saved pointer, changes project in the GUI, returns and reloads, and rejects command envelopes. It never sets a preference. CLI/TUI --preferred-profile likewise reads the retained project preference and inspects its exact version and scope without creating a probe.

To continue an already prepared workflow, use journey_run:exercise_prepared with the exact run_id, document and receipts from prepare.json; do not call exercise or prepare again. include_invalid_structure=false requires invalid_evidence_ref naming the prior refusal witness and records that branch as not repeated. For graph label readback use graph_label_case (one view) or graph_label_matrix (the full matrix) with an existing run_id. TUI_SOURCE resolves CONFIG.project when imported, so direct read witnesses cannot retain an unresolved project marker. These recipes never infer that a partial or bounded model result succeeded. Terminal source inclusion does not claim that its latest physical PTY campaign passed.

Final replay additions keep existing calls compatible: CLI/TUI appends new_conversation=false and tui_send_only=false. --new-conversation requires --exercise-send and --preferred-profile with no existing conversation; the explicit fresh CLI/TUI questions are bounded to 512 output tokens. After a durable CLI success, --conversation ID --tui-send-only sends only once from TUI. Read-only calls omit every send flag. The historical 64-token failure remains a separate bounded witness; never retry it or promote it to a positive result.

exercise_prepared appends capture_running_before_pause=true and require_running_worker_before_cancel=false. The short running-worker checkpoint case explicitly sets false/true: pause without the active screenshot, resume, query GetRun until a replay worker is genuinely running, retain that snapshot, then click Cancel. A terminal run or a timeout fails before that click. Existing workflow archives need no argument migration; they do not prove this newly selected checkpoint.

`journey_workflow_continuous:exercise` creates a draft from an intent, adds and
links a local observation action with the canvas and publishes the resulting
workflow. It prepares the exact published version from Chromium and drives
Start, Pause, Resume and Cancel. A bounded sequence of synthetic observations
is inserted through the advanced editor after the visual edit to leave time
for the controls. The mission is a dedicated CLI fixture and the workflow
bans model calls. The witness verifies the exact version, run, scope, command
receipts, terminal UI state and elapsed time against the daemon.

Use the mutating exercise with a fresh output directory and exclusive access
to the runtime. Inspect its `workflow-chain.json` and `exchanges.json` before
any continuation. `early_completion_witness` uses the exact prior publication
and mission only after reconciling a terminal `succeeded` run and any recorded
cancellation refusal. It prepares a distinct run with a fresh output directory.
Choose `control_label_variant: "8b87"` only for the historical renderer that
uses the original control labels. The probe observes the running graph with a
passive DOM listener and keeps directory writes, CLI and TUI reads at the
stable boundaries where possible.

To capture a different viewport or theme against the same
cancelled run, use `journey_workflow_continuous:readback` with
`--options '{"witness_path":"/absolute/evidence/workflow-chain.json"}'`.
The readback opens the same graph by run ID and records the data and control
curves, their keyboard focus, and the correlated action duration.

review_provenance_accessibility is an optional read-only Chat helper. Terminal adds exercise_disclosures_geometry for retained output/history. contrast_text(page, selector, minimum=4.5) records every selected text ratio; collector self-tests now cover eight cases. The matrix rejects a rendered theme or V2 data-ui-scale that differs from the requested case; earlier captures retain their original scope.

The CLI/TUI existing-conversation read witness now explicitly presses r, records conversation-tui-reloaded.json, and verifies the retained successful invocation/profile/model provenance in the actual screen. This adds no send and changes no function signature. Historical B8 receipts remain linked to their earlier recipe hashes; the new reload witness must be identified separately. CSV exercise accepts csv_row_id with default invoice-a; a distinct value prepares a distinct import row without repeating the old row identifier.

## Observing completed local model requests

To qualify refusals against the same owned Ollama server, configure the observer
in the existing qualification inputs. The example uses a peer directory inside
the configured runtime.

```json
{"peer_counter":{"kind":"ollama_gin_log_v1","root":"/owned/runtime/peer"}}
```

The peer owner records its positive PID, Linux process start ticks, executable
path and SHA-256 in `owner.json`, with keys `pid`, `proc_start_ticks`, `exe` and
`executable_sha256`. Keep the actual server output in `server.log` in the same
physical directory. From the probe directory, run `python3 -B peer_counters.py`
with `UNLEASH_GUI_QA_CONFIG` set. The observer checks ownership and process
identity around a local log read. It returns the digest, size and number of
completed Gin `POST /api/chat` requests. Before and after counts qualify
refusals when the peer is reserved for the scenario. An in-flight provider
request becomes countable only when its completion reaches the log.

The `journey_csv_resume:exercise` entry point opens a fresh browser session
against an existing published automation and a previously validated CSV
revision. Supply `data_revision_id`, `automation_version_id`, `mission_id`,
`entry_id`, `entry_version`, `automation_digest` and the expected report summary
as explicit options. The default checks the bound validation report, an unknown
revision and locally edited CSV. Setting `create_run` to the JSON boolean
`true` also prepares one new run from the verified revision, then starts it
and checks its terminal report. Inspect the saved command and run identity
before continuing after an interrupted submission.

Use `read_csv_validation_tui.py --help` for the public CLI and TUI readback on the same revision. The recipe checks the published version by ID and by registry entry, reads the mission, then captures each TUI field while preparing a run. It records whole and clipped values separately and exits before submitting the form. Supply the immutable binary, socket, published version, mission, scope reference, and evidence directory from that campaign. With `--other-project`, the same TUI switches from the original project to a second existing project, verifies the CSV pane is cleared, then returns and reads the original revision again.

The terminal geometry journey records the visible viewport at each text size. For
a native scrollbar drag, supply the existing terminal process UUID and the xterm
asset from the same renderer build. Add the following arguments to the configured
journey runner. The second width exercises the reflow of existing text.

```text
--call journey_terminal_scrollbar:exercise --native-scrollbars --width 320 --theme dark --scale 200
--options '{"process_run_uuid":"EXISTING_PROCESS_UUID","terminal_asset":"assets/terminal-emulator-HASH.js","reflow_width":390}'
```
