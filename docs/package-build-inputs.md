# Strict package build inputs

The explicit `package-build-inputs.yml` workflow is a build-input qualification
path, separate from normal release tarballs and APK generation. It has only a
manual trigger and a default-false `execute_build` gate. Ordinary pushes, PRs and
release publication do not dispatch it. Source implementation and PR checks do
not select execution.

For a separately approved operation, select the exact reviewed producer workflow
commit, published stable Buddy tag and full release commit. The workflow uses
normal full standalone Linux checkouts for producer, release source and the
independent SDK release proof. Checkout does not create safe-directory exceptions
or persist credentials. It reuses the maintained pinned Cross, stable toolchain
and immutable images. Strict host/container ownership, normal Git configuration,
raw source inventory, SDK/Cargo, compiler, executed-binary and pre/post checks
remain in the existing `apk_source_build.build` implementation.

The build-only entry is `cicd/release/apk_build_inputs.py`. It requires explicit
`--source`, `--source-sha`, `--tag`, `--sdk-source`, `--producer-sha`,
`--target-dir` and `--output` arguments. Build/output roots are fresh, disjoint
and external to all three checkouts. It builds ARMv7 resident then ordinary
AArch64, using the existing producer rather than a new compiler wrapper.

Select the SDK consumed by the Buddy release with the workflow's `sdk_tag`
choice or the producer's `--sdk-tag`. Both default to `v0.2.0`.

| OpenSDK | RM2 firmware | Archive required for packaging |
| --- | --- | --- |
| `v0.2.0` | 3.28.0.172 | [Original resident bundle](../cicd/deploy/rm2-resident/policy.json) |
| `v0.22.1` | 3.29.2.1 | [Qt editor bundle](../cicd/deploy/rm2-resident/qt-editor-policy.json) |

Both architectures must resolve the same [reviewed commit](../cicd/release/apk_contract.py)
in Cargo and the independent SDK checkout. Only ARMv7 carries the RM2 editor.
The ARMv7 ABI check still uses the 3.28.0.172 baseline. Passing it does not
establish runtime compatibility on 3.29.2.1.

For an RM2 firmware change, start with the [SDK firmware qualification guide](https://github.com/s116821/ReMarkableOpenSDK/blob/main/docs/native/resident-components.md#qualify-the-next-firmware-update).
The selected policy supplies the exact
firmware version for the recovery profile and APK dependency, and the SDK bundle
digest for both payload verification and package metadata. Payload assembly also
checks that the SDK and recovery policy identify the same stock UI build. Change
these values after qualifying the matching SDK adapter. Keep the earlier release available
for tablets on its firmware. The `PACKAGED_OUTPUT` definition lists the approved
firmware, native profile, and adapter together for installed output.
[Output approval](../src/workflow/resident_supervisor/recovery.rs)

For a source release that supports tablet-owned Drive consent, the optional
`google_desktop_client_id` workflow input supplies the approved public Google
Desktop OAuth client ID to both builds. The CLI takes the same public input
through `REMARKABLE_BUDDIES_GOOGLE_DESKTOP_CLIENT_ID`. The ordinary release
workflow reads a repository variable of that name. Omitting the input preserves
the previous build and receipt shape. Both producers require the selected ID
to be present in each executable before completing its receipt. The strict
input records bind the ID across both targets, and ordinary release provenance
records it under `toolchain.build_environment`. Users connect their own Google
Drive through Manager and approve access for the connected tablet in their
browser using the app's registration.

## Local RM1 maintenance fixture

The existing local `cicd/release/apk_builder.py` entry point accepts
`--rm1-maintenance` for the separate RM1 firmware 3.29.1.0 backup trial. Use a
clean full checkout of an existing stable tag that contains the tablet-owned
Drive maintenance command. Supply the public build input described above.
Pass the existing `--source`, `--tag`, `--apk-tool`, `--target-dir`, and
`--output` arguments. The output contains one ARMv7 test-key APK and its
index, public fixture key and checked receipt.

The package retains the `remarkable-buddies` identity and requires
`rm1` and `remarkable-os=3.29.1.0-r0`. Its only files are the executable,
license and build record in `/home/root/.local/lib/remarkable-buddies`.
Manager uses the executable for the backup flow after checking the connected
tablet and the local Vellum ownership record. This fixture qualifies the
packing and verification path. Physical installation, Drive consent and
support for the RM1 Reader remain separate.

Each target emits `reader-buddy`, canonical `build.json` and retained
`private-evidence.json`. `build-input-receipt.json` is exclusively published only
after both targets and their exact hashes/source/SDK/profile correspondence
validate. `verify(output, tag, commit, producer_commit)` rechecks the exact
inventory and bytes; a missing marker, extra file, changed payload or contradictory
metadata refuses. Partial outputs are not complete and must not be reused.
These checks establish retained byte correspondence, not authenticity of JSON
supplied outside the reviewed workflow. A hash manifest is not production trust.

Output remains `strict-build-inputs-only` / `not-qualified`. There is no APK,
private key, signature, signer/trust setup, installation or tablet operation.
The current weaker release tarballs cannot be relabeled as these strict inputs.
APK consumption uses the separate explicit entry below. Production trust remains
unqualified.

The workflow has a55-minute job limit; existing build900-second and bounded
helper/runtime phases remain. Compiler stdout/stderr retain the existing16KiB
combined cap. Optional source-probe receipts are at most8KiB per observation.
Private evidence is at most32MiB per target. Successful exact input artifacts and
bounded failure diagnostics are retained14days. Failure upload excludes source
trees, Cargo caches, compiler intermediates and incomplete binary artifacts.
Heavy caches stay on the ephemeral GitHub runner and are retired with that job;
no self-hosted cleanup or held input deletion is selected.

The Linux Cross mapping accepts the retained0.2.5/49cd054 and maintained
0.2.5/8c1a8aa revisions. The latter's reviewed
[local mounts](https://github.com/cross-rs/cross/blob/8c1a8aa4b661711f4b7b6ac07c2e8929ce2f7d27/src/docker/local.rs),
[workdir/user namespace/user](https://github.com/cross-rs/cross/blob/8c1a8aa4b661711f4b7b6ac07c2e8929ce2f7d27/src/docker/shared.rs)
and [host ID defaults](https://github.com/cross-rs/cross/blob/8c1a8aa4b661711f4b7b6ac07c2e8929ce2f7d27/src/id.rs)
retain the normally owned Linux path/UID/GID mapping. Existing environment override,
non-rootless endpoint and ordinary ownership checks still apply. Windows mapping
is unchanged; this workflow does not replay its spent ownership probe.

## Explicit packaging of accepted inputs

`cicd/release/apk_package_inputs.py` consumes completed strict inputs without a
compiler or target-runtime call. Select its execution separately from source
delivery. Supply these arguments using independently reviewed values:

```text
python -B cicd/release/apk_package_inputs.py --build-inputs INPUTS --expected-receipt-sha256 RECEIPT_SHA256 --build-producer-source ORIGINAL_PRODUCER --build-producer-sha ORIGINAL_PRODUCER_COMMIT --executor-sha THIS_EXECUTOR_COMMIT --source RELEASE_SOURCE --source-sha RELEASE_COMMIT --tag RELEASE_TAG --sdk-source SDK_RELEASE_SOURCE --pkgrel 0 --apk-tool PINNED_TOOL_DIRECTORY/apk --rm2-native-bundle PINNED_BUNDLE --work-dir NEW_WORK --output NEW_OUTPUT
```

The external receipt digest binds accepted provenance; adjacent files cannot
establish it. Both original producer and packaging executor must be clean full
canonical checkouts. They remain distinct and the original inputs are read-only.
Keep the original release and SDK checkouts in place. Recreating them on
another machine from a hosted artifact cannot reproduce the recorded paths
and filesystem identities. The retained ARMv7 record selects the bundle.
For a direct build with `apk_builder.py`, pass `--sdk-tag v0.22.1`,
`--sdk-tag-source SDK_RELEASE_SOURCE` and `--rm2-native-bundle QT_ARCHIVE`
for the Qt editor. Both paths compare the staged profile and plugin hashes
with those compiled into Buddy from the selected release.
The consumer compares every field and type in the complete historical and newly
observed independent SDK proofs. Equal proofs are recorded as
`historical-proof-equal`. Exactly a Git-directory ctime-only difference may be
recorded as `historical-git-ctime-only-revalidated`; root identity/ctime, Git
device/inode/mode, raw bytes, tag/remote/manifest/conversion, field/type/structure
changes and any second difference still refuse. This is fresh content
correspondence, with no claim of continuous historical custody. No allow-drift
flag or replacement proof is accepted. Original binary/canonical build metadata
bytes remain unchanged, including versions and profiles.

The unchanged SDK observer enforces full before/after stability within each
observation. Every later packaging recheck must match the newly admitted full
proof exactly, including ctime. A later ctime-only change refuses; it is never
reclassified. Private work evidence `sdk-proof-correspondence.json` retains both
complete proofs, classification, explicit old/current differences and
`continuous_custody_claimed=false`. Completion provenance binds that record's
name, byte count and SHA256 plus classification/differences. Preserve this private
record with operation evidence; it is not a public APK asset or production trust.

The ARMv7 resident profile requires its exact pinned native bundle; it cannot be
downgraded to ordinary packaging to bypass a missing bundle. The existing pinned
APK tool/image and generator/observer isolation remain unchanged. The generation
container's private fixture key stays in temporary storage and is disposed before
the separate public-key-only observer. Only its public key and control-channel
SPKI pin pass forward. This operation remains test-key-only and not-qualified.

Correct tool bytes also need executable permissions. Shared admission checks both
entry points and existing rechecks: on POSIX the task owner needs effective read/
execute access and the pinned image's cap-dropped UID/GID0 needs read/execute in
the applicable file permission class. Special mode bits refuse; equivalent
ordinary modes are accepted without an exact0755 whitelist. A non-executable0664
or owner-only0744 tool refuses before building or image/signing execution. The
operator may prepare an owned tool's ordinary mode separately (for example0755),
recording unchanged content/owner/inode. Production admission never chmods it.

Fresh private `generation-diagnostics` and `observation-diagnostics` work folders
retain bounded outer phase stdout/stderr on success, failure or deadline. The
existing writer additionally accepts only generation's existing64KiB-stdout/
None-combined profile; stderr remains16KiB and all command/cleanup/time limits
remain unchanged. No private key, environment dump or public artifact is added.
Outer Python/container tracebacks do not recover stderr already discarded by a
nested failing command. Preserve the first failure; do not replay to obtain logs.

Work/final directories must be fresh disjoint external roots, separate from all
source and input checkouts. Failed or changed inputs never publish the final
`test-key-build-receipt.json`. Preserve useful diagnostics and inspect partial
work before a new explicit attempt; there is no automatic retry. A successful
receipt additionally records the accepted input-receipt digest, original producer
commit and packaging executor commit. This does not publish a release or enable
installation, production signing trust or device compatibility.

Both isolated phases bind the exact admitted tool file read-only at `/tool/apk`;
the original host tool directory may remain private. Fresh packaging work is
owned/private0700; only its newly created artifact child is initialized0777 so
the unchanged cap-dropped UID/GID0 container can export root-owned files. The
private work parent prevents unrelated host traversal. Frozen input/tool/source
permissions are never normalized.

Before generation, between phases, before/after public-only observation and at
final-copy/completion boundaries, shared admission checks the private ordinary
work root and applicable UID0/GID0 access to fixed mounted directories/files.
Unknown/symlink/nonordinary or inaccessible staging refuses; admission never
chmods. Restrictive umask staging may therefore refuse before container launch.
Existing source/input/SDK proof, signing disposal, SPKI channel, root/root payload
inventory, read-only observer mounts and cleanup/resource bounds remain required.
## RM2 stock Reader preview on firmware 3.29.2.1

Use the application pipeline's retained `candidate-<sha>-<attempt>` artifact from the revision
that implements `--stock-notebook-reader`. From a checkout of that revision on
the Linux signing host, stage the ARMv7 executable, service unit, license and
build provenance. The service uses the existing Reader environment file.

```sh
sh cicd/deploy/rm2-stock/stage.sh "$artifact_dir" "$new_payload_dir"
```

On the preview signer, use its enrolled key and trusted public key directory.
Set `version` to the next available APK preview version for this build and run
in a fresh output directory. Use root ownership in the packaging environment.

```sh
set -eu
package="remarkable-buddies-${version}.armv7.apk"
source_sha=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["sha"])' \
    "$new_payload_dir/usr/share/remarkable-buddies/provenance.json")
apk mkpkg --compat 3.0.0_pre3 --no-xattrs --compression none --files "$new_payload_dir" \
    --info name:remarkable-buddies --info "version:$version" --info arch:armv7 \
    --info 'depends:remarkable-os=3.29.2.1-r0 rm2' --info license:GPL-3.0-only \
    --info "repo-commit:$source_sha" \
    --info 'description:Buddy stock notebook Reader preview' \
    --sign-key "$signing_key" --output "$package"
apk --keys-dir "$trusted_keys" mkndx --compression none --hash sha256 --pkgname-spec '${name}-${version}.${arch}.apk' \
    --sign-key "$signing_key" --output buddy-index.adb "$package"
apk --keys-dir "$trusted_keys" verify "$package" buddy-index.adb
```

The signed preview and index are local delivery artifacts. The existing release
workflow owns Git tags and published releases.

### RM2 Qt editor development preview on firmware 3.29.2.1

Use the retained ARMv7 candidate from the reviewed Buddy revision that supports
the Qt editor companion. Stage it with the approved OpenSDK Qt editor archive
on the same preview signing host:

```sh
sh cicd/deploy/rm2-stock/stage.sh "$artifact_dir" "$new_payload_dir" \
    --qt-editor-bundle "$sdk_bundle"
```

Use the OpenSDK revision pinned in [Cargo.toml](../Cargo.toml). Staging checks
the candidate against the current Buddy revision and the archive against
`sdk_bundle_sha256` in the [Qt editor policy](../cicd/deploy/rm2-resident/qt-editor-policy.json).
Submit corrections as new messages in the composer. Editing a displayed
question does not submit it or teach Buddy a handwriting example.
If focus changes before Buddy can clear a saved local draft, enter a different
question in the composer and submit it. Repeating the unchanged text sends
nothing. An attempted edit with an unknown result still needs reconciliation.
The editor uses the QML library
facade to look up the open document on 3.29. If the first observation fails, check
the `Buddy editor refused` line in `stderr.log`. A `library-facade` refusal
means the editor could not verify the facade or its readiness. The request
has not yet reached page insertion or model delivery.

The ordinary local Reader can finish a saved reply on a fresh visit to its
original conversation. The plugin checks the selected page and full editor
contents, then inserts the answer immediately after the saved question without
taking focus. The local operation journal contains that text and the surrounding
conversation. Keep this file private. Only the subsequent saved page can
confirm delivery. A refusal leaves the reply pending, and a lost acknowledgement
requires reconciliation. Reopening never sends a new model request.

After the ordinary service confirms a local reply, a four-finger Undo can
remove the newest complete exchange on that visit. A two-finger Redo restores
it. The editor checks the selected page and full text, and Buddy checks the
saved result. A restart or page change grants no undo authority. No history
gesture sends a prompt or retracts an exported note.

#### Return shortcut

For a keyboard trial in the RM2 Qt editor preview, set
`REMARKABLE_BUDDIES_PREVIEW_SUBMIT=return` in the service environment.
Leave it unset for ordinary line breaks. See the [tablet instructions](../README.md#continuing-a-conversation-in-the-combined-preview).

While waiting for input, the editor can show **Type below · Return to send**
beside the title. This requires an empty, writable input and room on the line.
The hint disappears on interaction or departure. It adds no saved text.
While waiting for an answer, Buddy requests **Working…** instead.

In local and shared notebooks, Buddy can accept the first draft after it verifies
the saved Blank Start heading. Repeating the gesture opens the linked page
without writing another heading. Opening the page sends nothing to the model.
Buddy can also queue a follow-up while a handwritten
answer is saving. Buddy processes that submission only when the saved page
and text match the expected conversation. A verified failure notice can also
allow a new question.

On return or restart, Buddy checks the saved conversation before listening
again. After the tablet editor restarts, the Shared page must match this
tablet's saved heading, Reader answer or error message and the original
page binding. Unsent text stays editable. Only a new Submit starts a request.

For a physical key with a native scan code, the editor sends the unchanged
draft on release. Committed newline
input and shortcuts without a scan code do not need a physical release.
A save or page turn alone never sends a question.
The physical keyboard events and the stock editor field still need confirmation
on the device. The stable package qualification workflow continues to require
its separately approved SDK release.

#### Staging the Qt editor bundle

To reproduce the archive, use the [OpenSDK v0.22.1 build script](https://github.com/s116821/ReMarkableOpenSDK/blob/v0.22.1/native/qt_editor/build.sh)
from a clean checkout of commit `49f3a3ad928827d459127523bdaacd1c038ff82f`
with the RM2 Qt 6.10.3 toolchain (ARM hard-float GCC 13.4.0).

```sh
QT_PROBE_SDK_ENV="$sdk_environment_file" BUDDY_EDITOR_OUTPUT="$new_output_directory" \
    sh native/qt_editor/build.sh
sha256sum "$new_output_directory/remarkable-open-sdk-rm2-3.29.2.1-qt-editor.tar.gz"
```

Compare the digest with the [Qt editor policy](../cicd/deploy/rm2-resident/qt-editor-policy.json).
Investigate a mismatch before packaging. Only when adopting a reviewed new
editor build, update `sdk_bundle_sha256` from its exact compressed archive.
In the same change, copy the reviewed `profile.json` and
`generic/libbuddyeditor.so` hashes from the SDK’s `SHA256SUMS` into
[qt-editor-profile.sha256](../cicd/deploy/rm2-resident/qt-editor-profile.sha256)
and [qt-editor-plugin.sha256](../cicd/deploy/rm2-resident/qt-editor-plugin.sha256).
The supervisor compiles these two values into Buddy. Staging checks the same
values against the archive before it creates a payload. A mismatch identifies
the file to check before signing or installation.

Staging checks the exact SDK file inventory, bundled checksums and Qt 6.10.3 editor
profile. It includes the installed Reader supervisor, its independent recovery
service, the version-6 recovery profile and the plugin under
`qt-plugins/generic/libbuddyeditor.so` in Buddy's library directory. The
recovery profile binds the application, plugin and native profile to the
3.29.2.1 editor and kernel.

The RM2 3.29.2.1 service group hierarchy uses the cgroup2 mount at
`/sys/fs/cgroup`. Firmware 3.28.0.172 used `/sys/fs/cgroup/unified`.
When qualifying another firmware, check the cgroup2 mount in
`/proc/self/mountinfo` and the editor and sync service memberships in
`/proc/<pid>/cgroup`. Startup and recovery must use the same mount selected
by the firmware profile.

Use the existing enrolled preview signer and the same firmware and model
dependency shown above. Set the description to `Buddy Qt editor development
preview` and select a fresh preview version. Verify the signed package and
index with the enrolled public keys. The explicit flag selects this companion
only for the local development preview.
