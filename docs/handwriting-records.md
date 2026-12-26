# Explicit confirmed handwriting records

`reader-buddy --handwriting` is an offline command with one strict bounded JSON
request on stdin and one JSON report on stdout. Select an existing owned configuration
with `REMARKABLE_BUDDIES_CONFIG`. It does not start a model, device or sync worker.
Stop Buddy before using this command against its local store.

With `handwriting.enabled` set to `true` and `handwriting.profile` set to the
confirmed profile ID, the running service can send up to three eligible example
images and their original and corrected text to the configured recognition model.
It excludes the target image. Writer uses the examples to read the instruction
even when Reader is disabled. For a current-page note, it reuses those examples
to extract the page content and leaves them out of the drafting request.
Ordinary follow-up messages do not register examples or train the model.

The coordinated [central change](https://github.com/s116821/ReMarkableBuddiesDocs/pull/106)
defines confirm/update/inspect/query/forget/status fields, limits and exact report
outcomes. Commands require explicit profile/key IDs; mutations require operation IDs
and exact expected heads. Confirmation includes an explicit user-confirmed assertion,
original/corrected text and a bounded inline PNG sample. Source references are
caller assertions, not verified tablet ownership. Reports contain requested text
and sample descriptors; routine logs do not contain samples or correction text.

Use status with the same profile/correction/operation after uncertain acknowledgment.
It stages/commits nothing, although ordinary Store opening can perform recovery writes.
Missing accepted history means unknown, never rollback or automatic retry permission.
A deliberately invoked mutation is a CAS submission; identical accepted replay
returns historical data without another commit. Forget tombstones active use and
retains historical samples for complete owned backup/restore.

The command holds ordinary local ownership through actual output and excludes
existing/future legacy publishers while its report is live. Selected/shared/isolated
sync modes are unsupported. Reads validate bounded retained causal closure, including
known-key tombstones, before calling metadata a usable correction. Exhausted or
incomplete closure refuses; omitted samples are not all decoded. Storing a record alone
does not enable a profile or guarantee better recognition.
