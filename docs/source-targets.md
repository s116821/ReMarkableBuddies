# Historical source targets

A source target records the inferred subject and explicit bounded region against
an exact retained image and coordinate frame. `About:` describes that inference;
it does not confirm handwriting. An uncertain target cannot supply regional Writer
input. Typed follow-ups inherit the exact target revision without adding another
About entry. Subject correction retains the target scope; retargeting creates a
new scope and retains the previous history and images.

The source-target feature uses domain schema4 in storage family6, with an immutable
ordinary-notebook or compound-selected base. Startup preparation preserves the
original actor and generation. Legacy sync stays on its existing route. Older
storage readers must refuse this family. No record or command grants native page
mutation authority.

## Stored-target Writer

The existing `--writer-note` command accepts bounded strict JSON on stdin:

```json
{
  "command": "generate-target",
  "conversation": "<conversation UUID>",
  "operation": "<new deliberate operation UUID>",
  "expected_root": ["<current root revision UUID>"],
  "target": {
    "namespace": "source",
    "record": "<stored target UUID>",
    "revision": "<exact target revision UUID>",
    "object": {"sha256": "<exact envelope SHA-256>", "bytes": 1234}
  },
  "request": "Make study notes from this selected region",
  "guidance": null
}
```

The placeholders must be replaced with exact stored identities. The command
resolves retained original bytes, masks outside the proven region to white on the
unchanged canvas and calls the existing complete-image handwriting normalization.
Only the resulting regional source units enter note generation. A durable admission
precedes recognition; an uncertain earlier operation must be reconciled using its
original records, never repeated with a replacement UUID.

Existing `refine`, `prepare-export` and deliberate export-draft flows retain the
saved regional source. Its export scope is
`normalized-document:<historical document UUID>:target:<stable target UUID>`.
The export revision also binds the target revision, image recipe, normalization
and draft. A different target has a different scope even when its image bytes
match. The existing export backend and correlation rules continue to apply.

## Continue the current target in the installed conversation

The ordinary installed Writer slot accepts a `generate-current-target-on-tablet`
request. It names the observed document and page, a new operation, the literal
note request and optional explicit guidance. The receiver resolves the local
conversation binding and its current interpreted target internally. It uses the
retained image on the binding's original source page and sends the saved draft
through the existing guarded Writer placement path.

The lower-right hold consumes a matching queued request first. An expired,
foreign or unresolved queued request stops the attempt.

In a local conversation, typing “Make a note from just the circled part” selects
the mark from the earlier question. Buddy uses the saved outline and original
page image directly. The typed request needs no additional hold and does not
create a pending command. If Buddy cannot identify or read the selection, it
explains that on the conversation page. A general request for a conversation
note still uses the transcript. Shared notebooks currently show the selection
notice for this typed request.

With the queue empty, the combined preview interprets the handwritten request on
the open source page. A reading question goes to Reader when Reader is enabled.
For a note on part of a page, circle the subject or highlight a single passage
and name that mark in the request. If the mark is missing or ambiguous,
Writer stops before drafting or saving. Printed shading alone does not select
a passage. See [using Writer on the tablet](../README.md#using-writer-on-the-tablet).

## Explicit target changes

Use `--conversation-operation target-change --conversation-input -` for a deliberate
ordinary historical subject correction or bounded retarget. Strict stdin JSON has
`operation`, `conversation`, `user` (three distinct nonnil UUIDs), `expected_root`
(one exact root revision), `text` (the literal typed intent) and `change`.

A subject change is
`{"action":"correct-subject","target":<exact reference above>,"subject":"Corrected subject"}`.
A retarget is
`{"action":"retarget","source":"<retained capture UUID>","candidate":<explicit target candidate>}`.
A candidate includes `subject`, canonical `geometry.components` and
`understanding.status` (`interpreted`, or `uncertain` with `reason`). Coordinates
use the original full frame and integer edge scale1,000,000. A point alone cannot
supply a region. Subject changes never update the handwriting profile.

These commands edit the stored target. The handwritten source-page flow above
can establish its first target from the circle on the open page.

Joined generation/export uses the same `--writer-note` dispatch with
`command: "generate-target-and-export"`, a nested `generation` object matching
`generate-target` above, and distinct `outer_operation`, `correlation` and
`effect_operation` UUIDs. It uses the configured export destination and the existing
export/reconciliation rules. The regional recognition/generation window is300s;
joined export is bounded by the original345s parent and the existing destination
and request limits. It does not retry recognition or writes on replay.

An expired live request does not prevent completion of an interrupted selected
storage promotion. Local repair retains its original operation, Config/mode/source
and selection pins, and spends its saved reserved proof allowance. It preserves
the expired timestamps and creates no live model, policy or HTTP permit. A later
application request must obtain its own normal admission.
