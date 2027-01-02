# Conditional ordinary archive restore

The version 1 commands below add an [ordinary format-1 backup](ordinary-export.md)
to an initialized Buddy store in unconfigured or local-only mode. Notebook
backups have separate commands for the [original Buddy store](#same-actor-notebook-archives)
and an [empty replacement store](#replacement-tablet-preview).

Set `REMARKABLE_BUDDIES_CONFIG` to the explicit absolute configuration file. There
is no `--config` flag, default selection or file-input fallback. Each operation
reads strict bounded JSON from stdin through EOF:

```text
reader-buddy --restore-operation prepare --restore-input -
reader-buddy --restore-operation apply --restore-input -
reader-buddy --restore-operation status --restore-input -
```

Prepare takes `{restore_version:1,operation:NONNIL_UUID,source:ABSOLUTE_ARCHIVE_PATH}`.
It writes nothing and returns an additive impact plus a private original intent.
Keep that exact intent and source spelling privately. Apply/status take exactly
`{source:ABSOLUTE_ARCHIVE_PATH,intent:ORIGINAL_INTENT}`. Paths, actor/generation IDs,
hashes and intent are host-private evidence, not renderer inputs or physical
tablet identity proof. A future companion needs its own reviewed host/UI path.

One deliberate apply revalidates the original configuration/path/mode, source
metadata/content and target generation/committed history under the same Store
mutex used by the existing restore writer. It reserves the prepared new generation
exclusively, preserves existing target records and stages/verifies the additive
union before atomic CURRENT activation. A running owner is Busy. No store is
initialized/repaired, no service is stopped/restarted and no provider is contacted.

Original generation/source and partial stages are retained. A complete
`not-dispatched` result never entered the restore writer. `not-activated` means
CURRENT publication was not attempted, but partial staged files can remain.
`unknown` means CURRENT publication was attempted and its verified result is
unavailable. A missing or truncated report is not rollback. Do not reuse an
existing target stage, automatically retry, clean up retained files or apply the
same intent again. A new deliberate restore uses new original conditions and a
new prepared generation.

Verified `restored` means exact desired on-disk generation/closure readback, with
runtime activation still unverified. Explicit status acquires consistent existing
Store/mode custody and checks the original target binding plus complete desired
state; it does not reread the source archive. `desired-generation-observed` proves
only the intended current state, not historical publisher identity. A matching
UUID alone is insufficient. Nonmatching state is `unresolved`; a later status
refusal cannot settle an earlier unknown apply.

The current actor, active configuration, credentials, caches and original native
documents remain separate. An optional legacy archive configuration is kept only
as inactive `restored-config.json` inside the new generation; it is never applied
or used to resolve credentials. Media completeness preserves intentional omission
versus missing promised content. No remote group join, native-page availability,
account synchronization or service readiness follows from restore.

Input/report caps are16KiB, including whitespace and the report LF. Existing
metadata/record/object bounds and host deadlines remain in force. The full
[versioned contract](https://github.com/s116821/ReMarkableBuddiesDocs/blob/5ed60540affe670c89dac2ff4db9c61f12a2a53a/openspec/changes/restore-ordinary-owned-archive/contract.md)
defines exact shapes, fingerprints, private conditions, statuses and limits.

## Same-actor notebook archives

A ready local notebook store can restore its own complete format-4 archive
through these operations. The preview also uses them for a format-6 notebook
backup from the same Buddy identity. Both use the protected stdin and
configuration file described above.

```text
reader-buddy --restore-operation prepare-notebook --restore-input -
reader-buddy --restore-operation apply-notebook --restore-input -
reader-buddy --restore-operation status-notebook --restore-input -
```

Notebook Prepare takes
`{restore_version:2,operation:NONNIL_UUID,source:ABSOLUTE_ARCHIVE_PATH}`.
Apply/Status take the source and complete original returned intent as above;
notebook reports have `report_version:2`. Keep the returned intent unchanged.
Legacy selectors remain version1-only and continue to refuse notebook layouts.
Cross-actor archives, selected heads/retained history, shared/isolated modes and
incomplete notebook readiness remain unsupported.

The existing notebook writer preserves original records, causal revisions and
complete media alongside unrelated current history. Apply binds original
source/configuration/mode/base conditions and an absent target, then verifies
desired history, feature flags and staged configuration. The exclusive Store
lease remains held through report write and flush. Optional configuration stays
inactive; native references remain historical and runtime activation unverified.

Use original Status after a lost acknowledgement. It does not need the source
archive and never replays Apply or repairs capabilities. Preserve an earlier
`unknown` result even when Status observes desired state. An interrupted
CURRENT/capabilities gap can refuse observation and requires separately owned
recovery. Existing staging is retained and never automatically reused or cleaned.

This uses trusted local parents, quiescent archive input and cooperating Store
writers. Windows directory-sync limitations remain; no new power-loss guarantee
or single cumulative I/O budget for the entire invocation is claimed.

## Replacement tablet (preview)

In Manager, download and verify an isolated backup made after using Buddy with
a notebook and connect the destination tablet over USB. For format 6, Manager
compares the archive's original actor ID with the actor ID of the destination
Buddy store. A match uses version 2. A different ID uses version 3 and requires
an initialized, empty store in unconfigured or local-only mode. A newly initialized
store can have a different ID even on the same tablet. The destination keeps
its identity and credentials, and imported records retain their original authors.

Version 3 takes the complete, data-only format-6 notebook archive from the
isolated backup. Its source path on the destination tablet is the staged
directory containing `backup.json` and `objects/` (the package's `data/`).
A fresh profile used only for `--handwriting` corrections produces a format-1
store. Back up that profile with the [ordinary export](ordinary-export.md) and
restore it with the version 1 commands above.

```text
reader-buddy --restore-operation prepare-replacement --restore-input -
reader-buddy --restore-operation apply-replacement --restore-input -
reader-buddy --restore-operation status-replacement --restore-input -
```

Prepare reads `{"restore_version":3,"operation":"<new UUID>","source":"<absolute archive path>"}`
from stdin. Review its preview before applying. Pass the same `source` and
the complete returned `data.intent` as `intent` to Apply. If the reply is lost,
pass those same two fields to Status. `desired-generation-observed` confirms
the saved state on disk. Reopen Buddy to check its imported history and archived
media. The tablet's native reMarkable notebooks are restored separately.
[Replacement restore contract](https://github.com/s116821/ReMarkableBuddiesDocs/blob/d63f0a86ba5f867254221159e563caca70573456/openspec/changes/document-scoped-buddy-sync/design.md#L13-L17)
