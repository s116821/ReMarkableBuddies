# ReMarkableBuddies

ReMarkableBuddies (Buddy) is one reMarkable tablet app with two workflows.
Reader answers handwritten questions about circled or highlighted content.
Writer generates and refines note drafts from source text in a conversation.
See [using Writer on the tablet](#using-writer-on-the-tablet) or the
[Writer draft commands](docs/reference/writer-drafts.md).

The Vellum package is named `remarkable-buddies`. The executable and systemd
service keep their original names, `reader-buddy` and `reader-buddy.service`.
ReMarkableBuddies Manager runs in a browser or as an Electron desktop app and
has its own releases. [Manager repository](https://github.com/s116821/ReMarkableBuddiesManager)

See [application documentation](docs/README.md) for development, technical, release
and fixture guides.

The [public ecosystem hub](https://github.com/s116821/RemarkableBuddiesDocs) owns
all OpenSpec specs, active changes, archives, config and workflow skills.
Start with its [contributor guide](https://github.com/s116821/RemarkableBuddiesDocs/blob/main/CONTRIBUTING.md)
and [central specs](https://github.com/s116821/RemarkableBuddiesDocs/tree/main/openspec/specs).
Legacy `openspec/...` references in component guides resolve there after migration.

## Reader features

- **Selected Content Detection**: Recognizes deliberate highlights or closed outlines (circles, rectangles, or other closed shapes)
- **Question Extraction**: Uses vision AI to read your handwritten question near the selected content
- **Intelligent Answers**: Queries ChatGPT with the selected content and your question
- **On-Device Rendering**: Displays question and answer directly on your reMarkable tablet
- **Answer Page Detection**: Reopens a conversation by its notebook and page IDs. Standalone Reader uses a prepared blank page.

**Before your first question in the combined preview**, check the
[API key on the tablet](#reader-shows-my-question-but-no-answer). By default,
Buddy can answer directly or search the web when the question needs it.

**In the combined preview**, [Writer](#using-writer-on-the-tablet) also
accepts a single highlight without a circle. Highlight one passage and write
“Make a note about only the highlighted passage” beside it. Check **About**
to see what Buddy selected. To send it directly to a configured destination,
write “Save a note about only the highlighted passage” instead.

### Handwritten question marks

On a source page, a handwritten `?` anywhere in your question marks the
associated fragment. Use the same lower-right hold to submit. Buddy saves the
wording it read and the region of the screenshot for later correction. If the
fragment is readable but Buddy cannot answer, it can send the saved question
alone to the Buddy page when page output is available.

Automatic question erasure remains disabled in the standard installation.
The mark gives permission for a future question-only erase after capture,
without a separate confirmation prompt. Your source handwriting, circles,
highlights, and underlying content stay in place today.

Tablet support and live handwriting recognition still require qualification.
See [the technical notes](docs/TECHNICAL.md#marked-questions-and-erasure).

## Using Reader on the tablet

Use the signed resident installation or the stock notebook Reader preview
described in [Firmware and installation](#installation).

1. Start with a one-page portrait Blank notebook. Circle `24 / 6` and write “What is the answer to this?” beside it.
2. Hold one finger in the **lower-right corner** for two seconds, then release once.
3. On the adjacent Buddy page, look for your question and the answer **4**. The circle and expression stay on the original page.

**Typed follow-up (combined preview only).** If the
[Return shortcut is enabled for the keyboard trial](https://github.com/s116821/ReMarkableBuddies/blob/3813dce95229e5623399a23691974a509587e50a/docs/package-build-inputs.md#L246-L258),
type `double that` on the blank line just below **ReMarkableBuddies**.
Press Return at the end of the draft. Look for **8** above **4** on the same
page. By default, Return adds a line break. Saving alone never sends a
question. Both the on-screen keyboard and the Type Folio still need testing
on the tablet.

With the complete resident installation, Buddy captures your source page, then
opens the linked conversation or inserts one immediately to its right. Only
then does it ask the model to read your handwriting and answer. This order
shipped in v0.80.1 and also applies to the combined Reader/Writer preview.
[v0.80.1 release](https://github.com/s116821/ReMarkableBuddies/releases/tag/v0.80.1) · [Page-opening checks](https://github.com/s116821/ReMarkableBuddies/pull/364)

### Continuing a conversation in the combined preview

**Find the input.** With the [Return shortcut](docs/package-build-inputs.md#return-shortcut)
enabled, **Type below · Return to send** can appear beside the title when
the input is empty and there’s room. Type on the line below the title.
The hint can disappear as soon as you tap the field or start typing.

**If Return leaves your draft in place**, try shortening the message. The
editor accepts math symbols and curly quotes. A question can use up to
4,096 UTF-8 bytes if the exchange fits on the page. The older keyboard
fallback can echo only 508 characters. Buddy keeps the draft for editing.

**Correct a misreading.** If Buddy reads the divisor as 8, send “I wrote
24 divided by 6” as a new message. The original exchange stays below it.
Editing the old question sends nothing. A follow-up alone does not save a
handwriting example.

**Start without a handwritten question.** In a local or shared notebook in the RM2 editor preview,
place three fingers together on the open notebook page. Hold still for two
seconds, then lift them together. Buddy opens the linked conversation if one
exists. Otherwise it inserts an empty conversation immediately to the right.
Opening it sends nothing to the model. With the [Return shortcut](docs/package-build-inputs.md#return-shortcut)
enabled, type your first question under the heading and press Return.
The three-finger gesture still needs verification on the tablet.

### Switching notebooks and using standalone Reader

In the combined preview, if you switch notebooks after Buddy accepts the
question, it saves the reply with the original conversation. This behavior
passed application tests and awaits verification on the tablet.
[Notebook switching](https://github.com/s116821/ReMarkableBuddies/pull/338)

The standalone Reader and its handwriting simulator open an existing adjacent
page before the first model request, then read the original capture. Put a
blank notebook page or an empty, inserted PDF note immediately after the source. If that page cannot be opened and confirmed, Buddy sends no model request.
[Manual answer-page setup](#manual-workflow-cannot-find-an-answer-page)

You can also highlight a passage or draw another closed shape around the subject.
Answers can use surrounding page content and general knowledge. Values attributed
to the page should match what is written there. The default model is
`gpt-5.6-terra`. Use `--model` to override it.

With automatic search, the combined preview can answer this example in two model
calls. The first reads the request and identifies the circled subject. The
second answers. Earlier Reader builds used a separate handwriting verification
call. [Combined preview results](https://github.com/s116821/ReMarkableBuddies/pull/330#issuecomment-7448196171) · [Earlier verification and cost](https://github.com/s116821/ReMarkableBuddies/pull/10#issuecomment-5687876514)

## Using Writer on the tablet

For a local draft in the stock notebook preview, enable Writer with local
storage. Enable Reader as well to ask reading questions. Write “Make a note
from this page,” or circle a passage or diagram
and write “Make a note about only the circled part.” Use the same lower-right
hold. Buddy saves the editable Markdown in the conversation and displays it on
the adjacent page when it fits. Larger drafts get a short notice there. For a
circled request, check the **About** line to see what Buddy selected.
To send a note from the whole current page, write “Save a note from this
page” and use the same hold. Buddy keeps the draft and shows whether the
configured destination confirmed the save. A later save from the same page
updates the linked note. Ask for a separate note to create another one.

The resident Reader/Writer preview also supports the full set of handwritten
requests below. Enable Writer and set up a supported destination before saving.

| Source | Draft for review | Save to the configured destination |
| --- | --- | --- |
| Open page | “Make a note from this page.” | “Save a note from this page.” |
| One selection | Circle it and write “Make a note about the circled part.” | Circle it and write “Save a note about only the circled part.” |
| Entire notebook | “Make a note from this entire notebook.” | “Save a note from this entire notebook.” |

Write the request on the open source page. Hold one finger in the
**lower-right corner** for two seconds, then release. On a successful run,
the adjacent Buddy page shows what Buddy read and the draft or save result.
Check the **About** line on a circled note to confirm the selection. Ask to
review the draft first if you want to decide whether to send it later. If
Buddy cannot match a selection to an earlier save, it keeps the draft and asks
you to check the earlier note or request a separate one.

The installed save paths are covered by host tests with a test destination.
Physical tablet and live Capacities verification are pending.

## Undo and redo the latest answer

On a supported native editing contract, hold four stationary fingers for two
seconds and release all fingers to undo the last Q&A. Hold two fingers the same
way to redo it. The header, older answers and unrelated ink remain. Repeated
toggles make no model requests.

History becomes available only after the complete answer is saved by the native
app; observed RM2 saves take about 10–11 seconds after typing ends. Input during
that confirmation can cancel ownership. Leaving the page, scrolling, editing,
using other controls, starting another Reader iteration or restarting the process
forgets the record. Returning to the page does not revive it.

The initial contract is RM2 firmware 3.28.0.172, ASCII Q&As of at most 2000 characters
and 32 paragraphs. On a compatible Reader installation, larger answers can still
render normally. Missing current-document identity, unexpected text or a native
operation failure also disables history. Buddy does not repair or retry these
failures automatically. A native restart can leave identity unavailable until the
document is reopened. Only a new successful Reader iteration can create history.
Synthetic native tests do not establish physical-finger or Paper Pro acceptance.

## Installation

Check the tablet's firmware in Settings or with Manager before installing.
The signed resident package for automatic answer pages targets reMarkable 2
firmware `3.28.0.172`.

A separate, locally signed stock notebook Reader preview was installed and
started on RM2 firmware `3.29.2.1`. A visible answer from one hold on that
firmware still awaits verification. [Stock Reader source](https://github.com/s116821/ReMarkableBuddies/pull/444) · [Preview packaging](https://github.com/s116821/ReMarkableBuddies/pull/443)

### Prerequisites

- reMarkable 2 or reMarkable Paper Pro in developer mode
- SSH access to your reMarkable
- OpenAI API key
- Rust 1.96 or newer and `cross` for cross-compilation

### SSH Host Configuration

Throughout this documentation, `RM2` refers to your reMarkable 2 and `RMPP` refers to your reMarkable Paper Pro. You should replace these with your device's actual connection info.

**Option 1: Use IP address directly**

Replace `RM2` or `RMPP` with `root@<IP_ADDRESS>` in all commands:
```bash
# Example: if your IP is 10.11.99.1
ssh root@10.11.99.1
scp file.txt root@10.11.99.1:
```

**Option 2: Configure SSH host alias (recommended)**

Add an entry to your SSH config file (`~/.ssh/config` on Linux/Mac, `%USERPROFILE%\.ssh\config` on Windows):

```
Host RM2
    HostName 10.11.99.1
    User root

Host RMPP
    HostName 10.11.99.1
    User root
```

Then you can simply use `ssh RM2` or `scp file.txt RM2:` in all commands.

**Finding your reMarkable's IP address:**

1. **USB connection**: Connect via USB cable → IP is typically `10.11.99.1`
2. **Wi-Fi connection**: On your reMarkable, go to **Settings > Help > Copyrights and licenses** → scroll to the bottom to find the IP (usually starts with `192.168.x.x`)
3. **reMarkable app**: If using the reMarkable desktop app, check the connection settings

**Troubleshooting connection issues:**
- Ensure your reMarkable is awake (not in sleep mode)
- Verify developer mode is enabled
- Check that SSH is enabled in device settings
- Try both USB and Wi-Fi IPs if one doesn't work

### Building

```bash
# Install cross-compilation tool
cargo install cross --git https://github.com/cross-rs/cross

# Add targets
rustup target add armv7-unknown-linux-gnueabihf aarch64-unknown-linux-gnu

# Build for reMarkable2
./build.sh rm2

# Or build for reMarkable Paper Pro
./build.sh rmpp
```

### Deploying

#### Option 1: Download the Standalone Binary

For manual answer-page setup on supported firmware, choose the standalone archive
for your device from the [Releases page](https://github.com/s116821/ReMarkableBuddies/releases).

```bash
# Extract the binary
tar xzf reader-buddy-armv7-unknown-linux-gnueabihf.tar.gz  # For reMarkable 2
# or
tar xzf reader-buddy-aarch64-unknown-linux-gnu.tar.gz      # For Paper Pro

# Copy to reMarkable
scp reader-buddy RM2:    # or RMPP: for Paper Pro

# SSH into reMarkable
ssh RM2    # or RMPP for Paper Pro

# Set environment variables
export OPENAI_API_KEY=your-key-here

# Run the application
./reader-buddy
```

#### Option 2: Build from Source

```bash
# Build using the script
./build.sh rm2    # or ./build.sh rmpp

# Copy to reMarkable
scp target/armv7-unknown-linux-gnueabihf/release/reader-buddy RM2:
# For Paper Pro use:
# scp target/aarch64-unknown-linux-gnu/release/reader-buddy RMPP:

# SSH into reMarkable
ssh RM2    # or RMPP for Paper Pro

# Set environment variables
export OPENAI_API_KEY=your-key-here

# Run the application
./reader-buddy
```

## Configuration

### Environment Variables

- `OPENAI_API_KEY` overrides the saved key for ordinary model calls.
  [Required web research](#reader-shows-my-question-but-no-answer) uses
  the protected file on the tablet.
- `OPENAI_BASE_URL`: Custom API endpoint (optional)

### Command Line Options

```bash
reader-buddy [OPTIONS]

Options:
  --simulate <SCENARIO>     Run a bounded scenario (offline or explicit live)
  --api-key <API_KEY>       Optional key override (prefer environment)
  --model <MODEL>           Model to use [default: gpt-5.6-terra]
  --base-url <URL>          Custom OpenAI endpoint
  --log-level <LEVEL>       off/error/warn/info/debug/trace; overrides RUST_LOG
  --debug-dump              Save local page-image diagnostics
  --trigger-corner <CORNER> Trigger corner: UR, UL, LR, LL [default: LR]
  -h, --help                Print help
  -V, --version             Print version
```

## Usage Examples

### Basic Usage

```bash
# Run with default settings (requires OPENAI_API_KEY env var)
./reader-buddy

# Keep OPENAI_API_KEY in the protected service environment file or local .env
# rather than passing credentials in command arguments.

# Use different model
./reader-buddy --model gpt-4o-mini

# Change trigger corner to upper-right (default is lower-right)
./reader-buddy --trigger-corner UR
```

### Testing

On an authorized development tablet, test the installed, running Buddy service.
Use the [one-page Reader workflow](#using-reader-on-the-tablet) with a real finger
hold and the configured provider. Check that the adjacent page visibly answers
the question and that the original ink is intact. If a press produces no request,
record that failure. A saved answer and the answer seen on the display are separate
observations. [Shared tablet checklist](https://github.com/s116821/ReMarkableBuddiesDocs/blob/main/.agents/skills/reader-buddy-testing/SKILL.md)

For development while the tablet is occupied, the [local simulator](docs/simulator.md)
can exercise a recorded scenario. Automated component and regression checks run in CI.

```bash
cargo run -- --simulate docs/simulator/scenarios/blank-answer.json
```

### Diagnostic reference

The development examples below document individual operations for diagnosing a
specific failure. Tablet acceptance follows the installed-service workflow above.

For capture profiling, `./screenshot /tmp/page.png --image-only` uses the fresh
owned-pixel path used by status guards. Its diagnostic PNG save occurs after the
`capture.total` timing span; compare capture timings rather than whole command
duration when assessing this path. Normal screenshot mode retains encoded native
detail and overview output.

For older scripts, `--input-png`, `--save-screenshot`, `--no-draw`, `--once`,
`--no-trigger` and `--screenshot-only` have been removed. The development
example `reader_once` skips the gesture and uses its own default model with
environment credentials. Its output covers only that invocation.

For answer-page eligibility diagnosis without a model call or input-device
initialization, build `--example page_eligibility` and run
`./page_eligibility native /tmp/new-eligibility-evidence` on an authorized tablet.
It saves the exact classifier image/reference and bracketed page/session metadata
plus the existing classifier result. Confirm the visible page independently;
metadata alone is not UI proof. The output directory must be new. Offline replay:
`cargo run --example page_eligibility -- offline input.png reference.png new-output`.
Use `-` instead of a reference path to test the absent-cache case. An Invalid
result is evidence of refusal, not a successful Q&A or permission to loosen checks.

For no-model readiness investigation, build `--example readiness_probe`. With the
normal service stopped, `./readiness_probe current NEW_OUTPUT_DIR` observes the
current page; `next NEW_OUTPUT_DIR EXPECTED_PAGE_UUID` or
`previous NEW_OUTPUT_DIR EXPECTED_PAGE_UUID` sends one real swipe before diagnostic
navigation/classification captures and verifies the explicitly expected target.
No mode writes answer or status ink. It calls
the production pre-lease readiness check, saving its result and bracketed source
and classifier ownership. Debug refusal artifacts in
`/tmp/reader-buddy-readiness-{before,rejected}.{png,json}` are the exact compared
frames and identities. Preserve them with the source/binary/reference hashes and
visually verify the page. Use a bounded caller and restore the agreed page/service;
this diagnostic sequence is not a complete Reader iteration.

For explicit no-model append diagnosis on an already selected disposable page,
build `--example append_probe` and run
`./append_probe QA_FILE NEW_OUTPUT_DIR EXPECTED_DOCUMENT EXPECTED_PAGE` with the
normal service stopped and a bounded caller. This **writes the supplied text once**
through production body-mode/text APIs, with no status ink or undo/redo. It saves
the exact requested/expected text and native snapshots before/after body-mode setup
and typing, including page/visit/session identity, paragraph formatting and opaque
native seals. The new output directory is private; files contain document content.
An owner mismatch stops further writes; content mismatches remain failures and
are never normalized. Snapshot/logging overhead makes this diagnostic unsuitable
as a latency benchmark. Inspect the output and restore the agreed page/service.

`--api-key` overrides `OPENAI_API_KEY`; prefer the protected environment because
command arguments may appear in shell history or process listings. No real key is
needed for offline simulation. `--base-url` overrides `OPENAI_BASE_URL`.
`--log-level` overrides `RUST_LOG`; otherwise Reader Buddy emits debug messages by
default while dependencies emit info and above. No debug enable flag is needed.
`--debug-dump` enables all optional workflow and rejected-status page dumps; absent
the flag, `READER_BUDDY_DEBUG_DUMP=true` or `1` enables them (default false). Explicit
CLI values win over environment values. Simulation rejects explicit normal
key/model/endpoint/corner/dump overrides; use scenario fields, with `--log-level`
available for simulator logging.

### Background Execution

```bash
# Run in background
nohup ./reader-buddy > reader-buddy.log 2>&1 &

# Check logs
tail -f reader-buddy.log

# Stop background process
pkill reader-buddy
```

## Run at Boot (systemd)

To have Reader Buddy start automatically when your reMarkable boots:

**Prerequisites:** Install the binary to `/opt/bin/` on your reMarkable (standard location for optional software):

```bash
# SSH into reMarkable and create the directory
ssh RM2 "mkdir -p /opt/bin"

# Copy the binary to the proper location
scp reader-buddy RM2:/opt/bin/reader-buddy

# Or if building from source:
scp target/armv7-unknown-linux-gnueabihf/release/reader-buddy RM2:/opt/bin/reader-buddy
# For Paper Pro use:
# scp target/aarch64-unknown-linux-gnu/release/reader-buddy RMPP:/opt/bin/reader-buddy

# Make sure it's executable
ssh RM2 "chmod +x /opt/bin/reader-buddy"
```

**1. Create the systemd service file:**

```bash
ssh RM2
cat > /etc/systemd/system/reader-buddy.service << 'EOF'
[Unit]
Description=ReMarkableBuddies (Reader and Writer)
After=home.mount xochitl.service
Wants=xochitl.service

[Service]
Type=simple
Environment="OPENAI_API_KEY=your-api-key-here"
ExecStart=/opt/bin/reader-buddy
Restart=on-failure
RestartSec=5
StandardOutput=journal
StandardError=journal

[Install]
WantedBy=multi-user.target
EOF
```

> **Important**: Replace `your-api-key-here` with your actual OpenAI API key (starts with `sk-`).

**2. Enable and start the service:**

```bash
# Reload systemd to recognize the new service
systemctl daemon-reload

# Enable the service to start at boot
systemctl enable reader-buddy.service

# Start the service now
systemctl start reader-buddy.service

# Check service status
systemctl status reader-buddy.service
```

**3. Managing the service:**

```bash
# Stop the service
systemctl stop reader-buddy.service

# Restart the service
systemctl restart reader-buddy.service

# Disable auto-start at boot
systemctl disable reader-buddy.service

# Remove the service completely
systemctl stop reader-buddy.service
systemctl disable reader-buddy.service
rm /etc/systemd/system/reader-buddy.service
systemctl daemon-reload
```

### Viewing Logs with journalctl

When running as a systemd service, logs are captured by the journal system:

```bash
# View all Reader Buddy logs
journalctl -u reader-buddy.service

# Follow logs in real-time (like tail -f)
journalctl -u reader-buddy.service -f

# View logs since last boot
journalctl -u reader-buddy.service -b

# View last 100 lines
journalctl -u reader-buddy.service -n 100

# View logs from the last hour
journalctl -u reader-buddy.service --since "1 hour ago"

# View logs with timestamps
journalctl -u reader-buddy.service -o short-precise

# Filter journal priority (may not match Rust application log levels)
journalctl -u reader-buddy.service -p err
```

**Common debugging scenarios:**

```bash
# Check why the service failed to start
journalctl -u reader-buddy.service -b --no-pager

# Watch logs while testing (in one SSH session)
journalctl -u reader-buddy.service -f

# Then trigger Reader Buddy from your tablet and watch the output
```

**Tip**: If logs aren't appearing, ensure `StandardOutput=journal` and `StandardError=journal` are set in the service file. For more verbose output, set this in the service's environment file and restart the service during an authorized maintenance window:

```bash
RUST_LOG=remarkable_reader_buddy=debug
```

## Development

### Development Setup

```bash
# Install Rust toolchain (if not already installed)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# Install formatting and linting tools (usually included with Rust)
rustup component add rustfmt clippy

# Install cross-compilation tool
cargo install cross --git https://github.com/cross-rs/cross

# Add target architectures for reMarkable devices
rustup target add armv7-unknown-linux-gnueabihf    # reMarkable 2
rustup target add aarch64-unknown-linux-gnu         # reMarkable Paper Pro
```

### Common Development Tasks

```bash
# Format code
cargo fmt

# Check formatting without making changes
cargo fmt -- --check

# Run linter
cargo clippy

# Run clippy with strict warnings
cargo clippy -- -D warnings

# Check that code compiles
cargo check --all-targets --all-features

# Build for reMarkable
./build.sh rm2    # or rmpp for Paper Pro
```

**Architecture**: Modular design with device, llm, analysis, and workflow layers. Device interaction code adapted from [awwaiid/ghostwriter](https://github.com/awwaiid/ghostwriter).

**Technical Details**: See [docs/TECHNICAL.md](docs/TECHNICAL.md) for complete architecture documentation and implementation notes.

## Troubleshooting

### "No xochitl process found"
Make sure your reMarkable is not in sleep mode and has a document open.

### Reader shows my question but no answer

With **Automatic**, the default OpenAI model can use web search in the answer
request itself. Handwriting recognition has no search tool. Other endpoints
and unsupported models answer directly. If you explicitly selected **Required**,
the separate lookup needs a protected key file and a failed lookup stops the
answer. Connect the tablet to Manager and open **Settings → Model connection → API key**.

1. Under **Credential file reference setup**, choose **Edit file reference**.
   Keep an existing reference. If absent, choose **Set new private reference**,
   enter a file name such as `openai`, and select **Save credential reference**.
   Never put the key itself in the name field.
2. Choose **Edit API key**. If the file is absent, choose **Install new file**,
   enter the key and select **Save credential file**. Reopen the editor to
   check for **Saved file: present**. This confirms storage only.

Web research uses the standard OpenAI endpoint. To skip web searches, choose
**Settings → Research → Edit research preference → Disabled**, then
**Save research preference**. Manager saves settings without restarting
Buddy or checking authentication. Make sure Buddy has loaded the saved
configuration before retrying.

For one question, include “No web” or “Don't use the internet” in your
message. To keep search off for every request, use **Disabled**. The model
still needs a working connection and key. See [research settings](docs/saved-research-policy.md).

### "No outlined regions found"
- Make sure you've drawn a closed shape around content (circle, rectangle, or any outline)
- Write your question near the outlined area
- Try using darker/clearer pen strokes
- Ensure the outline is complete (no gaps)

### Touch trigger not working

The default target is the lower-right corner of the display, roughly the last
9% of its width and the bottom 7% of its height. If you chose a different
corner, use that one. Keep one fingertip there for two seconds, then lift it
to trigger the request. Starting with Buddy v0.78.4, your finger can shift
within the corner during the hold.

After a reboot, the notebook can appear before Buddy is listening. If a hold
does nothing, check `systemctl status reader-buddy.service`. For a running
service, look for `Initialization complete; starting main loop` from its latest
start in [this boot’s Buddy log](#viewing-logs-with-journalctl).

### Manual workflow cannot find an answer page

In the stock reMarkable UI, add a blank notebook page or PDF note page
immediately after the question page. Return to the question page and trigger
Reader Buddy. If the next page already has content, including an earlier answer, leave it intact and
insert a blank page between it and the question. A printed PDF page cannot serve as the blank note. Reader Buddy first checks whether it has
already returned to the source. If it still needs to return, it tries one swipe.

### Nothing appears after the hold

The source page can look unchanged even when Buddy recognized the gesture and
saved a draft answer in its own history. Buddy records failures in its log and
leaves status marks off the source page.

- **Automatic page insertion.** If Buddy reports an unconfirmed insertion, stop there and keep the original notebook and Buddy history. The saved page order and original request let the operator check what happened. Repeating the hold cannot confirm the earlier insertion.
- **Manual workflow.** Check how Buddy classified the next page in its log (`Blank` or `Invalid`). Use the manual setup above if the next page is occupied.

### Debug Mode
Enable debug dumps to troubleshoot rendering issues:
```bash
READER_BUDDY_DEBUG_DUMP=true RUST_LOG=remarkable_reader_buddy=debug ./reader-buddy
```

This will save to `/tmp/` on the reMarkable:
- `reader-buddy-screenshot-*.png` - Original screenshots captured
- `reader-buddy-erase-mask-*.png` - Only produced when a diagnostic caller explicitly uses the smart-erase helper; the normal Q&A workflow does not erase questions

Image dumps default off; accepted values are `true`, `false`, `1`, and `0`.
Keep dumps local and sanitize logs before sharing: normal logs include question/answer
text, and debug logs include parsed model responses. Request diagnostics do not dump
base64 page images.

**Copying debug files to your computer:**

On Windows (PowerShell):
```powershell
# Copy all debug images from reMarkable to current directory
scp RM2:/tmp/reader-buddy-*.png .

# Or copy to a specific folder
scp RM2:/tmp/reader-buddy-*.png C:\path\to\debug\folder\
```

On Linux/Mac:
```bash
# Copy all debug images from reMarkable to current directory
scp RM2:/tmp/reader-buddy-*.png .

# Or copy to a specific folder
scp RM2:/tmp/reader-buddy-*.png ~/debug/
```

**Tip**: Enable `READER_BUDDY_DEBUG_DUMP=true` only when collecting local diagnostic images. Default debug logs can include document/model text; review logs before sharing.

## Cleanup and Uninstall

### Removing Reader Buddy from your reMarkable

SSH into your reMarkable and remove the binary:
```bash
ssh RM2
rm -f /opt/bin/reader-buddy
```

### Cleaning up debug files

Remove debug images from the reMarkable:
```bash
ssh RM2
rm -f /tmp/reader-buddy-*.png
```

### Complete cleanup (all at once)

```bash
ssh RM2 "rm -f /opt/bin/reader-buddy /tmp/reader-buddy-*.png"
```

### Stopping a running instance

If Reader Buddy is running in the background:
```bash
ssh RM2
# Find the process
ps | grep reader-buddy

# Kill it (replace PID with actual process ID from the output)
kill <PID>

# Or kill using killall (kills all instances)
killall reader-buddy
```

## Known Limitations

- **Standard Installation**: The manual Reader workflow uses a blank page you prepare immediately after the source.
- **Single Question Per Trigger**: Processes one outline-question pair per trigger
- **Outline Detection**: Currently LLM-based (future: add local CV algorithms as optimization)
- **Internet Required**: Requires connection for ChatGPT API
- **Standalone Reader**: Each trigger starts an independent question.

## Pull request titles

Use a Conventional Commit title with a scope: `type(scope): description`.
Use a scope that names the area changed, such as
`fix(reader): preserve the handwritten question` or `docs(simulator): explain page turns`.
The title check runs when a pull request is opened, edited, updated, or reopened.
Link a related public issue or pull request when it helps reviewers understand the change.

## Automated Releases

The ordered pipeline runs scoped PR/path checks, lint/unit/tool qualification,
then builds packages and exercises those retained artifacts. Only its final main
release job creates the official annotated tag and publishes the already-tested
bytes. Python Semantic Release supplies candidate/tag semantics; vergen-gitcl
embeds the frozen identity. No project version is maintained in Cargo.toml.

Scoped feat increments minor; fix and supported maintenance types increment patch;
explicit breaking syntax/footer increments major even at 0.x. Reserve 1.0 for the
integrated release. Documentation-only changes do not compile or release the application.
Unknown, mixed, executable fixture and build/dependency paths remain relevant.

Main pushes must have one first-parent commit and final exact merged-PR identity,
including squash merges. Ambiguous batch/initial histories refuse. Failed earlier
commits are never backfilled by a later success. Use Actions Re-run failed jobs to
retain the successful build's exact artifact IDs and recover an interrupted draft.
Only verified missing assets are uploaded, with no overwrite. Native compatibility
and external-writer/platform immutability are separate qualifications.

Ordinary local builds report development/unavailable metadata; controlled CI
candidates embed their frozen future version but are not published releases.
See [release tools, evidence limits and recovery](docs/release-workflow.md) and the linked
central Docs contract for pins, local controls and coordinated delivery.

## Contributing

Contributions welcome! Areas for enhancement:
- Local CV outline detection (reduce LLM calls)
- Multi-question support per trigger
- Device testing and refinement
- Resident page creation and firmware coverage

**Version bumps** follow semantic squash messages as described above; branch names
do not determine the version. Public issue/PR discussions and repository specs carry
acceptance criteria. See the [contributor guide](AGENTS.md) for testing and PR conventions.

See [docs/TECHNICAL.md](docs/TECHNICAL.md) for implementation details and TODOs.

## License

See LICENSE file for details.

## Documentation

- **[Technical Documentation](docs/TECHNICAL.md)** - Architecture, implementation details, and TODOs
- **[Workflow Diagrams](docs/WORKFLOW_DIAGRAM.md)** - Visual CI/CD and app workflow diagrams
- **[Prepared note export](docs/reference/prepared-note-export.md)** - Explicit Mem export, stable correlation, re-export and reconciliation
- **[Writer drafts](docs/reference/writer-drafts.md)** - Generate/refine unrendered drafts from supplied text and deliberately prepare export content
- **[Maintenance guides](docs/maintenance.md)** - Saved configuration, memory, archives, caches and conversation maintenance

## Acknowledgments

- [awwaiid/ghostwriter](https://github.com/awwaiid/ghostwriter) - Core device interaction code
- [Python Semantic Release](https://github.com/python-semantic-release/python-semantic-release) and [vergen](https://github.com/rustyhorde/vergen) - Semantic releases and Git build metadata
- reMarkable community for documentation and tools
- OpenAI for GPT vision capabilities

For explicit provider-backed laptop runs, see [local development setup](docs/local-development.md). Normal simulator regression scenarios remain offline.

## Reader request ownership and feedback

Source-page activity triangles, circles, spokes and failure X marks are retired.
Normal Reader requests do not draw or erase status ink, change pen preferences or
create status-tool recovery records. Failure reasons remain in logs; Buddy-page
feedback is planned in REM-40.

On the verified RM2 contract, a retained read-only input/page/session guard spans
capture and model calls. Navigation acquires its own observer and verifies the
original source before the request guard is released for the physical gesture.
Header and answer typing retain the request guard while excluding only the owned
virtual keyboard. External input or source loss stops further work.

Production model requests retain the 90-second timeout. HTTP runs on its worker;
all device operations and read-only progress checks remain on the caller thread.
Unsupported layouts retain explicit heuristic limits. An unresolved historical
status recovery record still blocks startup read-only; retirement never deletes
or replays it. See [preserved experimental findings](docs/legacy-status-indicator-findings.md).
