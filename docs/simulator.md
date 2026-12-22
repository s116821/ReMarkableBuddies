# Local Reader simulator

### Combined receiving qualification

The resident-history case `scenarios/combined-qualification-resident.json` selects
`historical_source: "resident-fixture-v1"`. It stores explicitly synthetic
ResidentHistoricalUnqualified evidence for the same original printed fixture and
runs the existing seven-stage receivers. Each non-map request receives the four
recipe-validated overview/strip derivatives with original source associations;
the original PNG remains provenance. The map still receives no historical images.
Original/derivative/proof failure refuses before model work. The resolver keeps
its twelve-attachment/16 MiB/256-association limits and additionally admits one
cumulative resident proof: at most12 captures,64 MiB declared original+derivative
bytes and12 times the SDK original-pixel limit, checked before object I/O.

`live/combined-qualification-resident.json` prepares that same route for a later
reviewed live run using the existing pinned protected configuration admission,
seven calls,4000 completion tokens,90 seconds per call/720 seconds total and sticky
stop-on-error. It is opt-in and is not run by the offline case. Never substitute
an old ImageUse result for this resident-route evidence. Both cases
model historical correspondence and page completion; they qualify neither native
acquisition/landscape input, currentness, tablet output nor handwriting recognition.


`mode: "combined-qualification"` is a separate explicit receiving check through
the production Dispatch Reader/Writer and notebook map/reduce paths. The maintained
`scenarios/combined-qualification.json` runs the same seven-stage sequence with
scripted replies and no credential resolution. It records original text parts,
image identities, returned replies, exact-history checks, retained Writer drafts
and notebook reducer input digests in a fresh `report.json`. Existing scripted
combined multi-image/deduplication, cancellation and stale-operation scenarios
remain separate regression controls. An existing output directory refuses so
failed evidence is not overwritten.

The explicit future `live/combined-qualification.json` uses exactly seven calls,
at most4000 completion tokens and90s per call, and a12min overall deadline. Only
that opt-in mode resolves a protected credential from the explicit saved Config.
Before dispatch, supply the reviewed absolute `REMARKABLE_BUDDIES_CONFIG` path
and these nonsecret original-condition pins in the process environment:

- `RMB_COMBINED_QUALIFICATION_CONFIG_SHA256`: exact saved Config bytes.
- `RMB_COMBINED_QUALIFICATION_MODEL`: exact reviewed model matching Config.
- `RMB_COMBINED_QUALIFICATION_HTTPS_ORIGIN`: exact HTTPS origin matching Config.

The Config must contain a protected `model_credential` reference. Ambient API-key
overrides are ignored by this qualification route. The existing OpenAI adapter's
single-request option disables retries and redirects; any model failure stops
the sequence without another dispatch. The resulting report retains safe HTTP
status metadata when available and never includes credential values.

Use the maintained synthetic printed physics image, checked by its literal SHA256,
for both historical-source conversations. Initial Reader and notebook-map payloads
do not contain its numeric answers. Supplied comparison text is separately labeled
Source B. Writer visibility uses simulated completion observation only; no export
destination or native effect is invoked. Optional subject memory remains disabled
by the current dispatcher and is not silently added by this entry. The exact
request sequence, expected facts and pre-dispatch review are documented in the
central active change `unify-ordinary-conversation-dispatch/qualification-plan.md`.
Scripted/loopback success is not live, handwriting, native or runtime qualification.

Writer host scenarios also execute through `--simulate` with `mode: "writer"`.
They use the separate strict Writer schema: scripted string `replies`, `steps`,
`conversation`, `expect` and `output`. `run` steps use existing inline/export
commands; `notebook` steps use the explicit joined notebook commands documented
in [Writer drafts](reference/writer-drafts.md). Notebook source fixture paths
are relative to the scenario file. Validated complete asset buffers freeze before
fixture creation, with an 8 MiB total raw-asset bound. All are offline even when credentials
exist. Notebook file admission currently requires supported Linux filesystems.

Maintained `writer-notebook-create-replay`, `writer-notebook-create-refine`,
`writer-notebook-final-cancel`, `writer-notebook-reconcile` and
`writer-inline-to-notebook` scenarios exercise actual Store adoption, complete
ordered map/reduction, restart, fresh final selection and the existing export
journal. Reports retain common status/transport summaries and detailed typed
`notebook_reports` with stage counts and provenance. Scripted replies establish
workflow behavior, not model quality or device qualification. No tablet actions
or live destination account writes occur.

Optional `retain_store_fixture: true` saves the closed test-owned data directory
under `output/store-fixture/data`, plus a relative-path/byte/hash manifest. It
defaults off, excludes cache/credential roots and refuses existing/symlink
destinations, more than 8192 files or 64 MiB. This is a diagnostic fixture rather
than a backup/restore or fresh execution grant. A restart-only scenario with no
replies can retain a fresh ordinary conversation with zero model/destination
calls. Unused replies and unreached declared faults fail report assertions.
Copied generation4 capabilities retain their original paths: ordinary open at a
new location refuses until explicit notebook preparation revalidates the closed
copy and publishes its new path binding. Snapshot retention does not perform
that preparation or mint a model/export witness.

For fixture selection and evidence gates, use the [local testing checklist](https://github.com/s116821/RemarkableBuddiesDocs/blob/main/.agents/skills/reader-simulator-testing/SKILL.md). It also works without an agent integration.

Run the real Reader workflow on Windows, Linux or macOS without SSH, tablet input
devices or an API key:

```sh
cargo run -- --simulate docs/simulator/scenarios/blank-answer.json
cargo run -- --simulate docs/simulator/scenarios/failed-return.json
cargo run -- --simulate docs/simulator/scenarios/history-undo-redo.json
cargo test --test simulator
```

Each scenario writes `page-0.png`, `page-1.png`, etc. and `report.json` beneath its
configured output directory (bundled scenarios use `target/simulator/<name>`).
The report contains exact text, newly emitted X counts, unchanged-page results,
active page, virtual elapsed milliseconds, model-call counts and ordered actions.

The `blank-answer` and `occupied-return` scenarios cover the manual Reader route.
Reader iteration actions can pair `{"action":"close"}` with
`{"action":"reopen","page":1}` to model an ordinary notebook save and a fresh
viewport on the saved page. The page index is zero-based. The pair must finish
in the same iteration with no intervening input. The simulator keeps page
content and order, clears the capture cache and the reopened page's menu, and
invalidates undo ownership. The prepared-answer reopen check uses the same
page count and verifies that the source image stays unchanged. This model
reports `saved_modified_at_ms` only for pages whose modeled pixels changed at
save. This is virtual time. Reopening or saving again without a content change
keeps the previous value and the page index. This models the target-only
modification time observed when Writer reused a bound page on RM2. The model
still covers only a clean save. Interrupted vendor saves and native persistence
require device evidence.

The keyboard trace marks the simulated keyboard as `owned` when Buddy
selects body mode or types. The `keyboard_identity_changed` fault applies
to `body` and `text` operations. It models an event the observer cannot
attribute to Buddy's exact keyboard identity. The attempted text can
already be visible, but the request loses authority for further input.
The separate `external_input` fault still models user activity.

The resident transport fixture
`low_space_indeterminate_reply_remains_unresolved_after_unchanged_observation`
models the RM2 low-space run separately. A native indeterminate reply stays in
the insertion journal after a read-only observation finds the original page
order. The client refuses a replacement insertion. The fixture scripts the reply
and page observation and leaves vendor disk-space policy to the tablet.
Expected-result mismatches exit nonzero **after** saving results. Expected injected
failures can pass when the recorded behavior matches the assertions.

The scenarios above use **scripted and offline** replies by default. The application still builds its
real prompts and images, parses proposals, independently compares transcriptions,
classifies screenshots and executes its real recovery/rendering decisions. This
tests application behavior, not whether a model can read the handwriting. The
scripted engine validates that image content is decodable and traces content counts.
It does not connect to OpenAI even when credentials exist in the environment.

Explicit live provider execution is available through the [local development setup](local-development.md). It requires a live scenario and credentials; the deterministic defaults below remain offline.

## Scenario format

Each page may retain `status_capability` as a historical fixture input. All values
now produce zero status ink and no status-admission work in normal scenarios.
Each page also declares `trigger_overlay`: `closed` (default), `known_open`, or
`unknown`. A closed overlay emits no tap, the known panel emits one outside-panel
tap, and unknown or failed dismissal stops before model calls or writing.
`trigger_dismiss` supports `error` and `no_move` faults. This abstract state model
does not prove native overlay recognition, touch delivery or firmware coverage;
actual pixel-pair and input-window tests supply separate evidence.

Start from a maintained JSON file in [simulator/scenarios](simulator/scenarios).
Unknown fields and invalid states fail before execution. Page indices are zero
based; operation call numbers are one based and span the whole scenario.

| Field | Meaning |
|---|---|
| `llm` | Defaults to scripted/offline. Explicit live configuration is documented in local development setup. |
| `personalization` | Optional version1 configured preference, default disabled/empty. Only verified ordinary Reader answer generation receives it; recognition and historical evidence remain separate. No running reload or native qualification is modeled. |
| `name`, `mode` | Nonempty name; currently only `reader` executes. |
| `pages` | Ordered pages. `{}` is blank. `image` loads a 768×1024 PNG or a 1404×1872 portrait RM2 PNG directly. Optional `text` and `strokes` use 768×1024 page coordinates for either size. |
| `active_page` | Starting page, default zero. |
| `verified_navigation` | Default false retains legacy delays; true models an already verified backend completion result, not native rendering proof. |
| `iterations` | 1–100 bounded Reader iterations. Optional `page` models the user selecting a source between iterations. `wait_for_trigger` defaults false. |
| `trigger_corner` | UR/UL/LR/LL, default LR (lower-right). |
| `gestures` | One sequence per trigger wait. Frames contain increasing `at_ms` (within 60 seconds), `contact`, `x`, `y`. Coordinates represent complete slot-zero frames. |
| `trigger_on_release` | Set to `true` to follow the installed Reader. A qualifying hold needs a final frame with `contact: false`. Omit it for the standalone timer. |
| `replies` | Ordered objects containing exactly one `text` or `error`. Proposal and independent reading consume separate entries. Every declared reply must be consumed. |
| `faults` | Objects with `operation`, `call`, `effect`. Every fault must be reached. |
| `output` | Directory for results. Asset and output paths resolve relative to the scenario file, independently of the launch directory. |
| `expect` | Optional `active_page`, `model_calls`, exact `text` and `text_contains` substring lists by page, `x_count` by page, `unchanged_pages`, exact operation counts and ordered error substrings. Errors default to none. |

Fault operations include `capture`, `next`, `previous`, `text`, `body`, `line` and `trigger`. `error` injects an operation error; `no_move` applies only to
navigation; `stale` returns the preceding capture; `corrupt` returns invalid PNG
data. Stale/corrupt effects apply only to capture. Recovery/render errors caught by
the production orchestrator remain caught: their injected effects are in the trace,
while the top-level `errors` list only contains errors escaping an iteration.

Examples cover blank output, a preserved unbound answer, absent/illegible question, disagreement,
occupied successor, return failures, end page, forward no-motion/staleness, capture
and model errors, corrupt classification captures, output
failure, stationary holds, interrupted holds and short taps. Assertions include
source/other-page preservation and forbidden extra calls, not just successful exit.

## Fidelity and hardware boundary

The model is grounded in RM2 3.28.0.172 portrait observations documented in PR10,
PR12 (REM-13) and PR13 (REM-10). Existing repository screenshots provide real
technical PDF and handwriting inputs; existing pen-path fixtures can be overlaid.

| Behavior | Simulator treatment |
|---|---|
| Overview | 768x1024, same production masks and thresholds: source 0.999, prepared blank 0.998. |
| Hold | [Interrupted hold](simulator/scenarios/interrupted-hold.json) uses the [Reader contact reducer](../src/device/interaction.rs). Leaving the corner disqualifies that press even if the finger returns. A fresh two-second hold fires on release. [Standalone hold](simulator/scenarios/stationary-hold.json) fires at its virtual deadline without a lift. |
| Navigation | Ordered pages, no implicit page at document end, 700 ms modeled swipe/transition; legacy completion retains caller waits, while verified completion skips them. |
| Prepared blank | The screen check and empty page contents must agree. An occupied unbound successor is preserved. |
| Rendering | Deterministic bitmap lettering and line strokes; exact case/text in JSON, uppercase approximate lettering in PNG. Overflow is clipped visually but retained in the report. |
| Model detail | Three overlapping full-width strips use the supplied image resolution. A portrait RM2 input gives Reader three 1404×748 strips and a 768×1024 overview. |
| Failures | Explicit deterministic faults; they do not establish physical input failure rates or framebuffer reliability. |

Virtual time records requested waits, not CPU runtime, API latency or physical
display latency. History sessions feed complete virtual contact frames to the
shared multi-contact reducer; separate decoder tests cover raw slot framing.
The simulator does not emulate kernel device discovery/raw coordinate scaling,
kernel input injection, xochitl typography/cursor state, native file serialization,
paper orientation, reboot, framebuffer allocations or human handwriting quality.
It cannot prove hardware compatibility or catch every native output/layout defect.
The real adapter retains existing Screenshot/Touch/Pen/Keyboard operations and
normal Linux cache behavior. Targeted hardware checks remain required for those
areas, especially after changing the shared boundary.

## Q&A history sessions

Each iteration may include `actions` after its Q&A completes. A `hold` action has
`frames`, each with increasing `at_ms` and a `contacts` array of `slot`, `tracking`,
`x`, `y`. Empty contacts release all fingers. Virtual timer ticks qualify stationary
two-/four-contact holds; the shared policy executes only after full release.
`page` selects a page, `edit` appends manual text, and `input_lost` or `restart`
invalidate ownership. A new iteration always forgets the previous transaction.
The report includes `history` state, exact page text and ordered history events;
`expect.history` can assert `empty`, `applied` or `undone`.

Faults `history_snapshot: stale` retain an old stable snapshot and prevent arming;
`history_snapshot: wrong_page` models the observed case where stable last-opened
metadata refers to a different document than the visible one and cannot arm history.
`history_snapshot: lag` models an11-second delay followed by the complete expected text,
matching the order of observed RM2 persistence delays. This remains modeled time.
That delay is a deterministic test value, not a measured persistence bound.
`history_mutation: partial` retains the actual partial operation and reports an
error; subsequent undo/redo cannot compensate. `error` and `corrupt` also exercise
observation/mutation failure. All declared faults must be reached.

The simulator uses the production ownership state and Q&A registration boundary.
Its native-edit substitute selects a suffix from an assumed valid insertion
cursor and retains one deletion entry. It does not prove real cursor positioning,
xochitl's arbitrary Undo grouping, short-tap native Undo, native typography,
input-device attribution or file persistence. Captured RMv6 fixtures separately
replay exact text/styles, visible-ink records and opaque metadata preservation.
Neither replay nor scripted contact frames prove physical-finger or model-vision
behavior. Keep corresponding native tests and discovered failures in the same PR.
The overview-tap regression preserves another distinction: `LastOpen` can remain
set while the page overview is shown, so a page-UUID comparison cannot replace
continuous input invalidation.

The REM-22 hardware check exposed a restart-dependent allocation case: Linux can
merge adjacent anonymous mappings, placing the BGRA allocation header inside a VMA.
Real capture now checks page-aligned headers whose entire expected allocation fits
within eligible writable anonymous mappings. It still requires exactly one valid
32-bit mmap header and refuses missing or ambiguous matches. No live address or
historical fixed-offset fallback is used. Pure tests cover bounds, permissions,
alignment, merged maps, invalid headers and ambiguity; retrieved screenshots after
fresh UI restarts are the separate evidence for actual image correctness.

In `stale-forward`, the simulated page turns, but the next capture still shows
the source. Reader records `NoSuccessor` and stops before calling the model or
writing on either page.

## Later product coverage

`--simulate` accepts a separate strict `mode: "writer"` supplied-text host schema.
It calls the production joined Writer/export flow and Store with scripted model
replies and destination behavior, without credentials or network. Start with
[`writer-create-replay.json`](simulator/scenarios/writer-create-replay.json).
Steps declare `run` (a full joined request and optional phase fault), `restart`,
or `lose-write-acknowledgment`. Phase faults support cancellation, root deletion
and commit acknowledgment loss. Assertions check ordered statuses, model,
destination and write counts, and note substrings. Reports retain draft/source
records, export content and ordered phase/destination traces. Assertion failures
are saved before returning failure. Writer reports contain no invented tablet
PNGs, navigation, drawing or native-completion claims.

Reader scenarios retain their existing schema and artifacts. Combined/native
Writer routing, physical-notebook/OCR coverage, gestures, insertion and on-tablet
proposal rendering remain unsupported by this host schema. Full integrated
acceptance requires its own production paths and evidence. REM-28 credentials
remain only for explicitly selected live-model work.


## Highlight recognition checks

REM-16 fixtures contain native RM2 highlighter marks, rather than drawn circle
substitutes. `highlighted-g`, `question-no-selection` and `highlight-no-question`
are deterministic routing cases; their scripted replies do not prove vision.
The corresponding files in `simulator/live/`, plus `highlighted-cursive.json`,
make explicit provider calls. Existing `live/reader.json` remains the circled
compatibility case.

A narrow yellow-highlighted G shorthand fixture was conservatively declined in
the local overview-based run; the same concept succeeded on hardware with native
detail strips. The local cursive highlighted fixture succeeded. A hardware cursive
attempt read "flat" in the proposal but "that" independently and correctly refused
output; one unchanged repeat agreed and appended successfully. These outcomes
are retained as evidence of model variability and image-fidelity limits, not
universal recognition guarantees. Do not loosen independent agreement to force
an ambiguous question through. The live G scenario states the intended acceptance
and can fail on a conservative decline; its expectations require the requested
uncertainty, not an unrelated requirement to repeat the central G value.

In the standalone Reader examples, Buddy opens the adjacent page before recognition.
If it cannot identify a marked question, the page stays open, the source keeps
its original contents, and the report records `Selection` on page index 1. The three
live examples cover a highlight without a question, a question without a
selection, and an illegible question beside a highlight.

## Retired feedback and request ownership coverage

Normal scenarios assert zero line/status-stroke/clear/tool-lease operations,
including success, disagreement, provider timeout, occupied pages and partial
output. Existing corner ink is preserved. `failure_codes` and `failure_diagnostic`
events are nonvisual; `x_count` and `indicator_visible` remain compatibility fields
and stay zero/false. Legacy status-operation faults are rejected as retired.

`request_guard` faults and model callbacks exercise retained source identity and
completed external input. Local HTTP tests verify delay/timeout handling while
checking ownership without ink. Shared capture/dismissal policy tests cover a
single read-only retry, original error retention, input/owner changes and deadlines.
These are deterministic control-flow checks, not native reliability measurements.

The history_snapshot unavailable fault preserves the observed post-restart case where a document is visible but LastOpen is empty. Normal rendering continues, while that transaction never gains undo ownership even if identity later becomes available. Reopening and a new successful iteration may establish a new transaction.

## Coordinate tags and native history limits

REM-11 scripted circle/highlight responses pass a selected-content center in the
full 768 by 1024 overview. Reader opens the answer page before the first model
call. An invalid center stops the independent reading. Tests cover normalized
tags, and shared history tests preserve earlier untagged content. Native tagged
first-Q&A applied/deleted/restored snapshots additionally replay complete text,
styles, root layout and scene-record preservation through the production parser.

The live RM2 check also found an ordinary append where a qualifying undo did not
act. The same symptom occurred with the prior merged REM-15 runtime; a comparison
with answer-page activity suppressed by existing corner ink allowed tagged append
undo/redo. This is an observed availability limitation, not a relaxation of native
preservation. Later scene records differed from an earlier completed snapshot, but
the exact live pre-typing snapshot was not captured, so activity persistence is
only a hypothesis. The changed-scene fixture asserts conservative refusal across
those snapshots; it does not reproduce or establish the live failure's cause.

Model locations are approximate. Repeated native readings of the same narrow
highlight varied by several hundredths of a normalized axis; bounds checks do not
prove that a predicted center lies inside the mark. Simulator replies establish
routing and normalization, not visual accuracy or physical gesture recognition.


Nonvisual diagnostic codes retain these meanings: `Selection` (unreadable or
ambiguous question/selection), `Transcription` (independent disagreement),
`Provider` (model/network failure), `NoSuccessor`, `InvalidSuccessor`, and `Device`.
`expect.failure_codes` maps pages to their ordered diagnostic names. No code draws
an X or half-box segment. Historical geometry and toolbar-restoration unit tests
remain isolated diagnostic coverage; normal scenario injection rejects those
retired operations.

### Native footer readiness model

The shared production pre-lease wait has deterministic virtual-clock tests in
`device::status_readiness`: exact native footer frames cover immediate readiness,
delayed disappearance, repeated/persistent overlays, unknown footer ink, late
observations, wrong document/page/visit/session, other content changes and input
cancellation. No mutation interface is available during this wait. The existing
active-lease test still refuses the exact before/after pair at143,991; the wait
establishes a new baseline only before a lease exists. These tests model sequencing,
not physical display timing or the Linux input observer. The scenario backend does
not yet render native page-navigation chrome; broader timing/state integration and
native successful Q&A/performance acceptance remain required.

### Verified-layout navigation model

The shared production `device::navigation_completion` wait is exercised with
scripted metadata brackets, native chrome images and a virtual clock. Tests
separate metadata-ahead-of-pixels, pixels-ahead-of-metadata, a lagging persisted
index, changing partial rendering, repeated pending states and the exact scrollbar
pair. Wrong neighbor/document/session/visit, changed order/redirects, cancellation,
observer-open failure, boundary/no movement and late capture cannot repeat input.
An inked source to blank notes is positive; blank-to-blank/identical pages and
legitimate gutter ink conservatively refuse. Composite readiness is not a native
render acknowledgement or independent pixel-to-page provenance.

On RM2 firmware 3.28.0.172, a stock swipe to a prepared blank successor changed
xochitl's mappings during capture. The first run stopped before writing. The
retry discarded two captures, waited for a fresh stable pair after the same
single swipe, and saved the answer on the prepared page. The scripted wait
models the dropped observations and requires two fresh frames after the fault.
The prepared blank page already had a stock `.rm` file. The stock corner menu
can intercept the lower-left hold before the model is called.

The scenario backend still models legacy navigation timing and does not render
native scrollbar transitions. It now explicitly reports no movement for a boundary
or injected no-move result, exercising the workflow's fresh-source verification
before recording a nonvisual failure. The shared wait tests establish production sequencing;
native UI behavior, Linux observer timing and successful full Q&A remain separate
gates. Do not quote virtual-clock values as tablet performance.

`capture` now accepts `wrong_page` when the scenario contains another page. This
returns that page's pixels without changing the modeled active page. The full
workflow regression combines it with `next: no_move`: conflicting fresh pixels
must stop before classification, further navigation, answer text or failure ink.

### Ordinary receiving memory fixture

`docs/simulator/scenarios/combined-qualification-memory.json` enables the closed
`local-fixture-v1` selector on the maintained seven-stage qualification sequence.
It seeds two synthetic assertions on each scratch Store: compatible global SI
context and a deliberately stale/hostile original-document assertion. The saved
live model configuration supplies transport identity only. The default scenario
keeps memory disabled. Reader and Writer use the actual ordinary receivers;
notebook maps receive no memory and the reducer receives one frozen snapshot.
The report retains actual labeled context/payloads and query counts (four ordinary,
two notebook sequence queries). Scripted replies demonstrate payload wiring and
ownership assertions; they do not demonstrate model semantics or native effects.
A live enabled run requires separate exact-source/fixture selection and retains
the existing seven-call, no-retry and time/token bounds.


Confirmed-handwriting runtime controls live in `src/simulator/handwriting_tests.rs`
and the real-Store transcription runtime tests. They run the production Reader
orchestrator with synthetic confirmed PNGs and declared replies, checking both
actual payloads, disabled/empty compatibility, output suppression, cancellation,
provider failure and context-byte refusal. Writer receiving controls exercise the
real normalizer then normalized-source generation and source-bound confirmation.
These controls prove plumbing/custody, not recognition, learning efficacy, native
Writer image ingress or composer confirmation authority. No model/tablet access is
needed to run the focused Cargo handwriting group.
