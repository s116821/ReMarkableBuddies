# Repository guidance

## Pull request presentation

- Begin the PR body exactly with `# Summary`, followed by concise bullets explaining
  the changes. Do not add testing plans, validation sections, or report boilerplate.
- Put actual test evidence in grouped PR comments: embed visible screenshots,
  explain each observed result, identify the tested build, and state material limits.
  Distinguish live model tests, offline replay, and final-build regression checks.
- Prefer durable GitHub attachments. If unavailable, retain only the minimal
  repository-hosted images needed for inline comments and pin their URLs to a commit.
  Verify rendering before removing redundant evidence from the source diff; preserve
  local originals. Keep reusable fixtures/tooling, not one-off execution archives.
- Use the [scoped PR title format](README.md#pull-request-titles) and describe the
  behavior this change delivers.

## OpenSpec workflow

All OpenSpec artifacts and workflow assets live exclusively in the public
[RemarkableBuddiesDocs repository](https://github.com/s116821/RemarkableBuddiesDocs).
Read its AGENTS.md and [central workflow](https://github.com/s116821/RemarkableBuddiesDocs/blob/main/openspec/README.md).
Create proposal/design/tasks/deltas there before implementing here. Run OpenSpec
commands from the Docs checkout, and Cargo/simulator commands from this checkout.
Use the central skills or the equivalent public manual file workflow; never
generate or copy a component-local OpenSpec tree or workflow skill.

Link the Docs and Rust PRs, change ID, exact spec/code revisions, shared acceptance
evidence and coordinated merge order. Verify implementation and requirements,
sync canonical specs and archive only completed work in the linked delivery.
Do not split a feature into a completed prerequisite planning-only PR or archive
unfinished work. Legacy references to `openspec/...` in implementation guides
now resolve in Docs, including release-versioning and archived release changes.
Docs-only changes must not trigger application builds or tags. Reserve 1.0 for the
integrated release. See [contribution routing](https://github.com/s116821/RemarkableBuddiesDocs/blob/main/CONTRIBUTING.md).

## Simulator learning

Prefer supported completion events plus verified operation/page/session
postconditions for Reader/Writer sequencing. Where events are unavailable, use
paced fresh-state polling with monotonic deadlines and cancellation; elapsed time
alone is not success. Keep input serialized and ownership/recovery guards intact.
Document the reason, scope, bound and validation for necessary fixed waits;
gesture qualification, animation, polling and timeout timing are distinct from
completion assumptions. Test delayed/lost/stale/repeated signals and cancellation
through the real operation path. Keep the manual workflow usable with standard
tools and supported tablet interfaces. The final integrated
performance gate must audit later features for preservation of these properties.

For each device/workflow change or native finding, check its simulator impact.
Update the shared model, fixtures, faults or assertions as applicable in the same
implementation PR, including OpenSpec simulator deltas when behavior changes.
Use the current requirements to decide what should happen and device evidence
to reproduce failures. Correct obsolete expectations when fixing a bug. Cover
the regression in an existing workflow scenario or table where possible.
Add a separate test only for a distinct failure that existing coverage misses.
Distinguish modeled results from hardware observations and document any limits
of the simulation. Unrelated changes need no artificial simulation.

Keep simulator and SDK fixture improvements moving in parallel with bounded,
authorized native experiments. Incomplete modeled coverage is not a prerequisite
for exploratory hardware observations. Resolve concrete defects that threaten the
exact experiment or its independent rollback first, then freeze and isolate its
source, build and execution inputs from continuing fixture work. Preserve unfinished
coverage and feed hardware findings back into the model. Report exploratory evidence
as unqualified; required source, native, merge and release gates still apply.

## Tablet access

For tablet compatibility, integration, or end-to-end Reader Buddy testing, when
full unattended SSH is available to an authorized development tablet the user is
not actively using, use
[reader-buddy-testing](https://github.com/s116821/RemarkableBuddiesDocs/blob/main/.agents/skills/reader-buddy-testing/SKILL.md). It covers
device coordination, realistic test inputs and evidence. Unrelated source or
documentation edits do not require the tablet workflow. The unattended workflow
does not apply to actively used/personal tablets or without full unattended SSH.
Contributors without authorized hardware can use the documented simulator and
identify unverified native cases for a maintainer. Skills should offer equivalent
public CLI/file steps where feasible.

## Development validation

Follow the shared [development validation policy](https://github.com/s116821/RemarkableBuddiesDocs/blob/main/CONTRIBUTING.md#development-validation).
Build the changed app and exercise the relevant end-to-end behavior on the authorized
development tablet when available. Run local simulators or emulators only while
another operator uses the tablet or when you lack authorized hardware. Use the
[simulator checklist](https://github.com/s116821/RemarkableBuddiesDocs/blob/main/.agents/skills/reader-simulator-testing/SKILL.md)
to maintain regression fixtures. Run automated component and regression suites in
existing CI. Source review and formatting may proceed locally. Model-facing changes
require representative authorized live evidence before merge. Contributors without
access identify the outstanding check for a maintainer.

## Predictable device interaction

Reuse the page to the right when it belongs to the conversation. Otherwise use
native insertion directly after the source, preserving any ordinary neighbor.
The only fallback is a swipe to append at the end of a notebook. Do not
investigate, implement or test insertion through toolbar or other UI controls.

Normal Reader, Writer and future features must not autonomously navigate device
menus, including opening menus merely to inspect settings. Prefer supported direct
interfaces, verified simple gestures or a safe documented fallback. Simple left/right
page swipes are allowed; this rule does not prohibit keyboard text input or all
coordinate-based input. Do not hide menu automation behind helpers or optional
fallbacks. If a feature requires menus, document the limitation and resolve the
design explicitly before adding it. Deliberate developer/manual test setup may
operate menus with advance notice, but must remain separate from product paths
and be labeled clearly in evidence. Verify this behavior in the integrated release test.

When the no-menu rule blocks an operation, investigate relevant current open-source
reMarkable community implementations before concluding it is unavailable. Keep the
research targeted to that roadblock. Inspect actual code, issues/releases and
firmware compatibility; record links/revisions and distinguish supported direct
interfaces, native/file-format mechanisms, injected extensions and UI automation.
Evaluate safety, maintenance and scope costs; do not silently install invasive
dependencies or treat saved preferences as actual UI state. Record promising
alternatives and unresolved limits rather than conducting an endless survey.

## Documentation layout

Put documentation under `docs/`, including reusable technical findings, research,
reference and tool guides. Genuine OpenSpec change-specific artifacts stay in the
standard `openspec/` structure in the repository that owns that workflow. Root
README/CONTRIBUTING/AGENTS, license/security files and conventional tool-discovery
files (GitHub templates, skills) are exceptions. Test data remains fixtures, not
documentation by default. Preserve evidence/provenance and link canonical bodies;
limit cleanup to repository-owned artifacts and preserve unrelated archives.

## Conditional supervised native integration

XOVI remains a candidate where supported direct or native mechanisms are insufficient.
A tiny independent Buddy Supervisor and normal runtime may be separate processes
in this repository and the same release/Manager installation, with internally
managed vetted payload. Cold boot stays stock; only the first supported Buddy
gesture may activate a compatibility-gated session with bounded readiness/heartbeat,
crash-loop detection and automatic stock rollback. Require UI-independent recovery,
Manager-owned disable/update/uninstall and reboot to stock. Discard stale handles
and reacquire/validate source and cancellation after any activation restart.
No broad UI replacement or injection permission follows from read-only research.
SDK adapter/capability contracts belong to ReMarkableOpenSDK's own OpenSpec;
Buddy/Manager product requirements remain in ReMarkableBuddiesDocs.
