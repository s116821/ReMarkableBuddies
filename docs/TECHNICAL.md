# Technical Documentation

## Architecture Overview

Buddy runs Reader and Writer in one Rust application on the tablet. Reader answers handwritten questions about marked content. Writer generates and refines note drafts from source text. The executable and systemd unit use the original `reader-buddy` name. [Writer draft commands](reference/writer-drafts.md)

### Project Structure

```
src/
├── main.rs              # Application entry point with CLI
├── lib.rs               # Library exports
├── device/              # Hardware interaction (from ghostwriter)
│   ├── mod.rs           # Device detection (RM2 vs Paper Pro)
│   ├── screenshot.rs    # Framebuffer capture
│   ├── pen.rs           # Drawing via evdev
│   ├── keyboard.rs      # Virtual keyboard input
│   └── touch.rs         # Touch event handling
├── llm/                 # LLM integration
│   ├── mod.rs           # LLM trait
│   └── openai.rs        # ChatGPT API client
├── analysis/            # Image analysis
│   ├── mod.rs           # Types (QuestionContext, BoundingBox)
│   ├── circle_detector.rs     # Outline detection (placeholder)
│   └── question_extractor.rs  # Question extraction (placeholder)
└── workflow/            # Orchestration
    ├── mod.rs           # Main workflow coordinator
    ├── orchestrator.rs  # High-level control flow
    ├── page_manager.rs  # Page navigation (TODO)
    └── renderer.rs      # Content rendering (placeholder)
```

## Marked questions and erasure

The ordinary installed Reader observes a handwritten `?` in the same
recognition pass that reads the associated fragment. A bounded region in the
captured overview, its exact User interpretation, and the observed source
identity are saved together in a marked-question receipt. Independent
transcription and web-intent agreement still govern answering. When no answer
can be produced, guarded resident placement can submit the saved User text by
itself to the Buddy page. Its result remains submitted and unverified until
durable tablet readback is available.

The mark grants permission for question-only erasure after capture, without a
separate user confirmation. Printed punctuation leaves ink intact. The current
installed SDK lacks a bounded ink mutation with matching viewport, footprint
and readback, so the standard Reader leaves source ink intact. The simulator
covers modeled erasure and bound presentation. Physical source-ink preservation,
durable Buddy readback and representative live handwriting recognition still
require qualification. See the
[active OpenSpec change](https://github.com/s116821/ReMarkableBuddiesDocs/pull/206).

## Historical workflow (v0.1)

This section records the earlier v0.1 design. See the [current Reader workflow](../README.md#how-it-works)
for installed behavior.

1. User outlines content (any closed shape)
2. User writes question nearby
3. User touches lower-right corner
4. App captures screenshot (768x1024)
5. **Single LLM Call**: Detects outline + extracts question + generates answer + provides bounding boxes
6. **Erase question text** (preserves outline) if bounding box available
7. **Draw reference symbol** (①②③④⑤...) on original page where question was
8. **Create new blank page** after current via swipe gesture
9. **Render Q&A** on new page with matching symbol
10. **Navigate back** to original page to preserve reading context

### Why v0.1 used a single LLM call

**Design Decision**: One vision API call handles everything (detection + OCR + answering) because:
- **Simpler**: Less code, fewer edge cases
- **Faster**: Saves one API round-trip (5-10 seconds)
- **Cheaper**: One API call instead of two
- **Context**: LLM sees full context while answering
- **Effective**: GPT-4o vision handles all tasks well

**Note**: reMarkable has native handwriting conversion (MyScript engine), but it's not easily accessible from third-party apps. The LLM vision approach is more practical and works well.

## Key Technical Details

### Device Detection

Buddy reads `/etc/hwrevision` and checks for conflicting first-generation board identity.

- reMarkable 1 (observation only) uses an ARMv7 processor and a 1404 × 1872 portrait RGB565 framebuffer.
- reMarkable 2: `armv7`, 1872x1404, 16-bit grayscale
- Paper Pro: `aarch64`, 1632x2154, 32-bit RGBA

### First-generation development observations

On a dedicated, idle reMarkable 1 running 3.29.1.0, use the ARMv7 development examples in a private working directory with a disposable project page open. Neither example requires provider credentials or starts Reader.

- `screenshot page.png --native` saves an opaque 1404 × 1872 PNG. Omitting the flag saves the 768 × 1024 overview. The reader checks the framebuffer mode before and after reading the visible part of each row of `/dev/fb0`. It skips eight bytes of padding per row. Both captures can include an incomplete redraw.
- `observe_input 30` listens for 30 seconds. After the ready message, hold the lower-right corner with one finger for two seconds, then release. Expect one `Reader` decision after release. Verify that a short tap and a second finger do not trigger Reader. The observer inverts both axes on the 32-slot touch controller. It rejects the optional modifier probe on this model.
- Keep captured pages private and remove temporary files after verification. A matching image or saved page number cannot establish the foreground page, refresh completion or permission to edit. Generic touch, pen and keyboard emission and installed Reader activation remain unavailable for this profile.

For the actual Reader input handoff and saved notebook renderer, build the ARMv7 `reader-buddy` binary with the explicit `development-rm1-observation` feature. This is a development-only command. Keep other Reader processes stopped during a supervised check.

1. Open a disposable portrait notebook at best fit on Blank paper with saved ink. Use `reader-buddy --rm1-preflight 0` to check an idle snapshot. A successful report names the trigger `snapshot`.
2. Run `reader-buddy --rm1-preflight 30` and wait for `rm1-reader-ready` on standard error. Hold the lower-right corner for at least two seconds and lift. A successful report names the trigger `reader-release`.
3. In a separate run, let the wait expire without touching the tablet. Expect an unsuccessful exit with no observation on standard output. The wait budget covers the gesture and handoff. Rendering follows the release.

Both modes record the loaded editor, sync and broker owner before input and check them again around each saved scene read and the render. Service inspection and handoff also require separate invocations, an editor start before sync and zero automatic restarts on both units. A restarted editor can leave an older sync running with its broker name intact. A refusal requires investigation. Keep the stock services running. Only inspection and handoff also verify the pinned files.

Both modes check the saved scene before and after preparing the first recognition request in memory. A successful report includes `"views":4` and `"prepared":["reader","shared"]`. Reader alone and the shared Reader/Writer route each receive their own prompt followed by the same overview and three detail strips. A local receiver checks the sequence and refuses execution. This requires no account, reads no history and sends no content. Neither report establishes the foreground view, visual completion, recognition quality or a successful model turn.

Use `reader-buddy --rm1-inspect-buttons` separately while the tablet is idle. It checks the five-key controller behind `/dev/input/event1` and confirms the SDK's portrait mapping of Next to right (106) and Previous to left (105). The command checks for held keys and pending input on the retained observer. It never sends a key, reads a document or determines the current orientation. A successful report cannot authorize a later page turn.

### Isolated RM1 resident observation

The Linux `rm1_qt_observation` example requires `development-rm1-observation` and the reviewed [ARM Qt fixture](https://github.com/s116821/ReMarkableOpenSDK/tree/d2a547c7b49d92476cceef2422e70692b0e9a599/native/rm1_qt_fixture). It is a supervised development check on 3.29.1.0. Keep it out of installed packages.

Use a new private mode-0700 directory named `/home/root/rem62-qt-` followed by 20 random lowercase hexadecimal digits. Stage the example, `fixture`, `profile.json` and `generic/libbuddyobserve.so` with the reviewed hashes. Run the example without arguments. It creates its own store and Qt session under `work`, verifies both protocol and application readiness, requests one synthetic observation, checks all 20 pages and asks the child to verify its selection before closing. A successful report identifies synthetic page 18 and a clean exit. A timeout, a different artifact or an uncertain exit fails the check. Never reuse the working directory.

Verify the original screen, documents and stock processes independently and confirm the owned processes have exited before removing the private stage. The example cannot establish the stock reader's foreground page, device input or service recovery.

### RM1 service health and restart safety

Run `reader-buddy --rm1-inspect-services` only as a read-only development check. On the measured RM1, the editor has a separate failure handler that can reboot the tablet even though its direct failure action is disabled. Both this check and the original-pair verification below report `"restart":"blocked"` with `"reason":"vendor-failure-handler"` alongside successful identification. Unknown or changing policy prevents a successful observation. A previous report without a restart field supplied no restart authority.

Leave the original services running. The check reads the two loaded units only. It never follows the failure dependency, modifies the vendor policy, starts sync independently or requests a job. The hosted recovery fixture models admission, actor loss and interrupted editor restoration without operating services. That fixture cannot establish independent recovery on a tablet.

### RM1 original service handoff

The development example `rm1_pair_handoff` checks whether a second process can recognize the same running editor, sync companion and broker after the recorder exits. It cannot start or stop a unit. Use a fresh, root-owned mode-0700 directory named `/home/root/rem62-pair-` followed by 20 random lowercase hexadecimal digits. Place the verified example there under its original name.

1. Run `./rm1_pair_handoff capture` once. Keep the returned SHA-256 with the supervising host. The example creates a private `pair.json` in that directory. Do not copy the record into logs.
2. After the first process exits, run `./rm1_pair_handoff verify DIGEST` with the original digest. Both process observations must fit within three minutes from capture start. A different boot, service incarnation, group, policy, owner, file or record prevents success.
3. Verify the original services and project documents independently. Confirm both commands have exited before removing the private stage. Never reuse a previous record or infer permission to restart the tablet from this result.

### Screenshot Capture on reMarkable 2 and Paper Pro

- Finds `xochitl` process PID
- Reads framebuffer from `/proc/{pid}/mem`
- Applies color correction and orientation
- Normalizes to 768x1024 virtual resolution

### Pen Drawing

- Uses `/dev/input/event1` (RM2) or `/dev/input/event2` (RMPP)
- Simulates pen events via evdev
- Supports lines, rectangles, and bitmap rendering

### Touch Detection

- Monitors `/dev/input/event2` (RM2) or `/dev/input/event3` (RMPP)
- Hold one finger in the selected corner for two seconds, then lift. The target extends 88 units along each edge of the 768 × 1024 virtual screen. Small movements within it are fine.
- Default: Lower-right (LR)

### Virtual Keyboard

- Creates uinput virtual device
- Maps characters to key events
- Supports Ctrl commands for text formatting

## Historical implementation notes (v0.1)

### ✅ Page Management System

**Implementation**: Uses touch gesture simulation
- Swipes left to navigate to next page
- If at last page, xochitl auto-creates new blank page
- Swipe right to navigate back
- Methods: `create_page_right()`, `next_page()`, `previous_page()`
- **File**: `src/workflow/page_manager.rs`

### Outline preservation

**Implementation**: LLM returns separate bounding boxes
- `QUESTION_BOX`: Location of question text (erased)
- `SELECTION_CENTER`: Center of circled or highlighted content in the 768 x 1024 overview
- Only the question region is erased, outline remains visible
- **File**: `src/workflow/orchestrator.rs` (parse_bounding_box)

### Symbol pool

**Implementation**: Persistent symbol cycling
- Pool of 10 symbols: ①②③④⑤⑥⑦⑧⑨⑩
- Cycles through pool across triggers
- State persists in `/home/root/.reader-buddy-symbol-state`
- Automatically loads on startup
- **File**: `src/workflow/symbol_pool.rs`

### Bounding-box erasure

**Implementation**: Uses erase_region() with bounding box
- Erases only the question text region
- Outline shape is not affected (different bounding box)
- Falls back gracefully if no bounding box provided
- **File**: `src/workflow/orchestrator.rs` (render_answer)

### Dual symbol placement

**Implementation**: Symbol appears on both pages
- Drawn on original page at question location
- Rendered at start of Q&A on answer page
- Same symbol used for linking
- **File**: `src/workflow/orchestrator.rs` (render_answer)

## Historical follow-ups (v0.1)

These notes record the proposals for the earlier workflow.

### 🔧 Symbol Rendering Enhancement

**v0.1 approach**: Simple geometric circle
**Goal**: Render actual ①②③④⑤ glyphs

**Options to explore**:
- Font-based rendering (check if system fonts have circled numbers)
- Pre-rendered bitmap glyphs
- SVG paths for each symbol

**File**: `src/workflow/symbol_pool.rs` (symbol_to_bitmap method)

### 🔧 Improved Bounding Box Accuracy

**v0.1 approach**: LLM provides approximate boxes
**Goal**: More precise regions for better erasure

**Approaches**:
- Fine-tune LLM prompt
- Add local CV validation
- Use multiple iterations if needed

### 🔧 White Erasure Testing

**v0.1 approach**: Used pen drawing for erasure
**Goal**: Ensure it actually erases on device

**Testing Needed**:
- Verify erasure works with different pen colors
- Check if white fill is effective
- May need alternative approach (background color matching)

## Dependencies

Core crates:
- `evdev` - Input device simulation
- `image` + `imageproc` - Image processing
- `ureq` - HTTP client for OpenAI API
- `clap` - CLI parsing
- `serde_json` - JSON handling
- `base64` - Image encoding
- `anyhow` - Error handling
- `log` + `env_logger` - Logging

## Building

### Cross-Compilation

```bash
# Requires Docker and cross tool
./build.sh rm2    # armv7 for reMarkable 2
./build.sh rmpp   # aarch64 for Paper Pro
```

### Local Testing

Default execution requires reMarkable hardware. The maintained simulator runs the
same Reader orchestrator through `DeviceBackend` and `LLMEngine` interfaces:
`cargo run -- --simulate docs/simulator/scenarios/blank-answer.json`.
See [scenario format and fidelity](simulator.md). CI runs the automated desktop
and simulator checks. On the tablet, exercise the installed service through its
physical gesture, configured model and visible answer page. Use the
[tablet testing instructions](../README.md#testing) for hardware acceptance.
The [diagnostic reference](../README.md#diagnostic-reference) covers capture
and page-state inspection when investigating a failure.

The former `--input-png`, `--no-draw` and `--save-screenshot` switches are removed;
they did not provide a working offline simulator.

## CI/CD Integration

The maintained-tool pipeline is checks -> candidate build -> integration of the
retained build artifacts -> one final tag/release job on an exact merged main
source. Read-only candidate calculation may precede build; official remote tags
and releases follow all required preceding gates. A failed source is not released
by a later successful run. No maintained Cargo version or version-bump commit is
added. Pure documentation is noncompiling; ambiguous main batch history refuses.

See [release tools and recovery](../release/README.md) and
[workflow diagram](WORKFLOW_DIAGRAM.md). Native/physical qualification remains
separate from emulator/package integration. Canonical requirements live in Docs.

## Testing Strategy

### Current Testing
- Behavioral tests cover configuration, hold timing, page decisions, Q&A composition
  and response parsing without a tablet.
- Real-device smoke remains required for input, model, navigation and rendering changes.
- Inspect service logs with `journalctl -u reader-buddy.service`; Reader Buddy debug
  diagnostics are enabled by default. `--log-level` overrides `RUST_LOG`; absent
  either, dependency logging stays at info. Image dumps remain opt-in.

### Simulator extensions
- Writer host scenarios run the production supplied-text joined export flow;
  combined/native routing remains unsupported. See [the simulator guide](simulator.md).
- REM-25 must extend the backend/scenarios for native insertion and preservation.
- REM-17 must cover final gesture arbitration and combined workflows before 1.0.

## Performance Considerations

- LLM vision calls: 5-10 seconds latency
- Screenshot capture: ~100ms
- Pen drawing: Depends on complexity
- Future: Local CV could reduce LLM calls

## Historical limitations (v0.1)

1. Single outline-question pair per trigger
2. No page creation (renders to current page)
3. Simple geometric symbols (not ①②③ yet)
4. No symbol cycling/tracking
5. No context retention between triggers
6. LLM-based detection (expensive, slow)
7. Requires internet connection

## Extension Points

### Adding LLM Providers

Implement `LLMEngine` trait in `src/llm/`:
```rust
pub trait LLMEngine {
    fn add_text_content(&mut self, text: &str);
    fn add_image_content(&mut self, base64_image: &str);
    fn clear_content(&mut self);
    fn execute(&mut self) -> Result<String>;
}
```

### Adding Local CV Detection

Implement in `src/analysis/circle_detector.rs`:
- Hough Circle Transform
- Contour detection
- Shape analysis
- Fallback to LLM if fails

## Troubleshooting

### Build Issues
- **Windows**: Cannot build natively (ARM targets only)
- **Solution**: Use `cross` with Docker

### Runtime Issues
- **No xochitl process**: Tablet in sleep mode or no document open
- **Touch not working**: Check trigger corner setting, use hand not pen
- **API errors**: Verify OPENAI_API_KEY is set

## References

- **ghostwriter**: Core device interaction code source
- **Python Semantic Release / vergen-gitcl**: Semantic releases and Git-derived application versions
- **reMarkable Community**: Device documentation
- **OpenAI**: Vision API capabilities

---

**Version**: 0.1.0  
**Last Updated**: 2025-11-01

## Highlighted selections

Reader accepts a deliberate highlighted passage as well as a closed hand-drawn
outline. A highlight needs no enclosing circle. The handwritten question must
still be readable and clearly associated with the selected topic, and an independent
transcription must agree before output. Printed gray figures, shading or an X do
not constitute a user selection. Missing or ambiguous question/selection cases
request NONE instead of a general passage summary.

The required SELECTION_CENTER response field denotes the center of either the
outlined or highlighted content in the full 768 x 1024 overview, independently
of the question box or detail crop. Exactly one finite, in-bounds pair is required;
missing, ambiguous or invalid coordinates stop processing before verification or
navigation. Rust normalizes the pair to [0, 1], rounded to two decimal places with
trailing zeros omitted, and writes matching `<Start of Q-A block for Q @ (x, y)>`
and `<End of Q-A block for Q @ (x, y)>` delimiter lines around ordinary `Q:` and
`A:` content. Both delimiters stay with the complete block through undo/redo.
Earlier plain-Q or coordinate-Q answers remain unchanged; there is no migration.
Future follow-up extraction and scrolled-page recognition are separate work and
must handle legacy text explicitly. Recognition
and approximate center placement remain model-based, not precise region detection.

Modern RM2 framebuffer capture uses neutral-preserving luminance from BGRA pixels.
Native highlighter colors exist in the framebuffer even on the monochrome tablet;
using only blue darkened yellow highlights. The conversion preserves all neutral
gray values and improves printed-text contrast under yellow marks. Legacy RM2,
Paper Pro and framebuffer allocation discovery are unchanged.

## Reader request ownership

The normal workflow has no indicator state, pen lease, status cadence or cleanup.
Failure codes are nonvisual diagnostics. A request guard retains its input observer
and page/visit/session identity across capture and provider waits. Navigation's
new observer overlaps the retained request through source verification; only the
explicit physical gesture window releases it. Keyboard operations retain the
request observer with an exact owned-keyboard exclusion and pre/post checks.

Trigger dismissal performs at most one positively observed outside-panel tap.
Its read-only capture recovery permits one fresh attempt only for a typed vanished
allocation candidate, retaining original owner/native bytes and both the 500ms
observation budget and 5s dismissal deadline. No failure retries input.

Verified navigation completion omits redundant 800ms/500ms caller waits. Legacy
navigation retains those fallbacks. Header-template capture still has a bounded
500ms fallback; this is not native save acknowledgement. Exact native Q&A history
persistence remains independently guarded. See the central responsive-reader
change and [historical findings](legacy-status-indicator-findings.md).

### Native status style restoration

**Historical diagnostic contract only.** Normal Reader never acquires this lease.
The following describes preserved legacy mechanics, not current product behavior
or authorization to run marker probes. Startup only refuses unresolved records.


The initial style UI contract is limited to RM2 firmware 3.28.0.172 in the observed portrait toolbar layout. Unsupported/hidden controls, an already-open menu, active non-pen tools or ambiguous identity suppress status. Screenshots used to inspect controls have a separate buffer, preserving clean model detail images. Before dependent UI input the lease checks page/session identity, visible page content and supported controls. Repeated status ticks never toggle tools or write recovery checkpoints.

Current controls are authoritative: native document files can retain old tool preferences while the UI shows newly selected pens. The lease captures the actual active slot before opening menus, the primary grid before selecting Fineliner, and actual Fineliner color/width before changing either. Each potentially changed dimension is recorded before input. A failed inspection restores the original grid/slot without touching color/width that were never changed. Restoration verifies actual menu values and original slot/tool controls; equality of saved files is not proof. A verified rollback suppresses status; failed rollback or restoration stops further input, including outer-loop cleanup retries.

Before mutation, `/var/cache/reader-buddy/status-style-recovery.json` is exclusively created with owner-private permissions. Its version2 newline-delimited JSON snapshots record phase, captured UI values and monotonic may-have-mutated flags; advisory metadata is clearly separate. Initial file content and the Linux parent directory are flushed before input. Each later input has a flushed intent checkpoint. Limits reserve space for worst-case rollback. The original file identity is checked before append/removal; partial records, ownership/I/O failures or interrupted restoration retain recovery evidence and stop automatic input. Reader startup refuses an unresolved journal before trigger dismissal or other UI input. Successful verified UI restoration removes the owned valid journal.

For deliberate recovery, stop Reader and diagnostic writers, inspect the last complete validated checkpoint and confirm its document/current UI. Restore only captured values for dimensions the record says may have changed; an early probe may require only closing its menu and restoring the active slot. The primary tool index is row-major in the observed three-by-three grid; Fineliner is index1. Color indices are Black, Gray, White, Blue, Red, Green, Yellow, Cyan, Magenta; width indices0/1/2 are Thin/Medium/Thick. Never use advisory file preferences as current rollback targets or apply an old snapshot over later deliberate user choices. Verify the controls before removing the recovery journal and restarting. Native ink left by a crash is not automatically claimed or erased. This journal protects interrupted Reader input; it does not force xochitl to persist its own UI state or provide transactional document undo.
