# codex handoff: chatt3r

for a copy-paste codex-cli prompt and the next physical protocol checkpoint, see
[codex-cli-handoff.md](codex-cli-handoff.md).

current candidate (2026-12-18): **public file sending, software-tested, not
radio-verified**. the user asked for file sharing as the priority. receive
already worked (four iPhone JPEGs), so this adds the missing sender: `/send
<path>` (≤64 KiB) on the opt-in Linux direct-LE `--receive-files` link
(MTU 517). `file_wire.rs:encode_signed` builds a signed v2 `0x22` with TTL 7
and no recipient. it signs the preimage stock iOS rebuilds from the decoded
TLV; `text_payload.rs:canonical_deflate` now holds the one Swift compression
rule. `protocol.rs:fragment_encoded` emits the 504-byte v1 `0x20` layout the
phone itself used. photo TLVs fail the diversity gate, so they're sent
uncompressed and don't depend on Apple zlib identity. other link modes refuse
`/send`; nothing is queued or resent, and a failed train stops at the failed
frame. text paths, MTUs, roles and discovery are unchanged. evidence: sender
reproduces the independent `file-wire-v2.json` frame byte-for-byte; an
independent iOS-style re-encoder verifies signatures; the new
`outbound-file-v2.json` is locked and agrees with Python zlib/Ed25519; the
loopback receiver saves identical bytes; PTY covers `/send` busy, waiting and
success. the separate 16 KiB outbound text failure matches the stock
16,000-character display guard (v1.7.1 `ChatPublicConversationCoordinator.swift:457`); that is a
source finding, not a phone trace. no outbound train above 5 frames is radio-proven
yet, so the 86-frame photo send is the first real multi-fragment outbound test.
Windows-target check/clippy passed with a stubbed C compiler (no mingw on
this laptop; check never links). stop at
[the first phone file check](file-send-checkpoint.md#next-physical-check).

tooling checkpoint (2026-11-10): **reproducible text samples; production code
unchanged**. `python3 tests/text-samples.py /tmp/chatt3r-text-check --write-limit 182`
exports eight exact-byte synthetic samples and prints expected decoded/wire/
signed sizes and frame counts. it does not use Bluetooth or change the client.
four stdlib CLI tests, the existing 75 unit tests, launcher smoke and fourteen
PTY cases pass. the independent protocol review found no reproduced local codec
defect; a modeled stock offset-zero batching hazard remains unverified on radio.
the existing one-frame phone check still gates further protocol work. because
182 also makes the announcement one frame, require actual short-text receipt
on the phone before interpreting the large control. personal planning stays in
ignored `TODO.md`; native Windows hardware testing remains deferred.

current result (2026-10-26): **iPhone → Linux 16,383-byte prose confirmed;
large Linux → iPhone still fails**. the authenticated incoming message reports
1,153 wire payload bytes, compression enabled and `local_reencode_matches=true`.
that proves identical local encoding for this payload, not every possible text.
the user pasted the same paragraph back: 14/14 frames submitted in 1,329 ms,
but explicitly no iPhone receipt; its outgoing size line was not retained.
the 16,384-byte repetitive control again submitted 2/2 in 179 ms with no
receipt. neither direction is justified as a universal 16 KiB guarantee.

next gate uses the existing `--write-limit 182` override with the observed
ATT MTU 185/value 182. the repetitive control's signed packet is 156 bytes,
so it takes one write at 182 instead of two fragments at 128. source/defaults,
MTU, roles and saved-phone settings are unchanged. stop at
[the one-frame control](text-formatting-checkpoint.md#next-single-frame-check).
do not copy the user's prose, device identifiers or raw logs into public files.

latest physical result (2026-10-26): **both 16 KiB outbound samples failed;
reverse text reached a bounds rejection**. the repetitive sample submitted
2/2 frames in 268 ms and the numbered sample 71/71 in 6,598 ms. the user
explicitly saw neither on iPhone, while a three-byte short message arrived in
the same session. a separate input during the long write was rejected; that
notice did not cancel the completed 71-frame send. iPhone → laptop then
completed a seven-part text assembly but reported `invalid compressed text
bounds`; the excerpt does not expose its declared decoded size. the earlier
version is recorded in `docs/upstream-analysis.md`: app store **v1.7.1**,
not a fresh installed-version check. release source at `9edb7c26` has no
apparent 16 KiB cap explaining these shapes; it differs from the newer pinned
reference's receive limits, so do not apply those limits to the installed app.

the new diagnostic preserves the rejected assembly's metadata-only shape and
reports `declared_text_bytes`, `text_cap` and `compressed_bytes`, separating
empty, over-budget and impossible-ratio errors. raw content, keys, identities
and signatures are not logged. the 16 KiB limit and all acceptance conditions
are retained. 75 unit tests, fourteen PTY cases, launcher smoke and strict
Linux/Windows checks pass; the client is rebuilt. stop at
[the reverse-size check](text-formatting-checkpoint.md#next-reverse-size-check).
the cause of the outgoing failures remains unresolved; no message is replayed.

current follow-up (2026-10-26): **16 KiB receipt diagnostics, not a protocol fix**.
the user resumed the unresolved laptop → iPhone test. no new phone receipt,
2/8 KiB results or installed app version have been supplied. the exact numbered
sample now has an independent synthetic fixture: 16,384 decoded bytes,
6,430 compressed payload bytes and 71 frames at configured limit 128, matching
the earlier submission metadata. a second 16 KiB control uses 70 payload bytes
and two frames. metadata now reports decoded size, submission progress/timing,
completion with `delivery=unconfirmed`, actual rejected input size, and whether
authenticated incoming text locally re-encodes to identical wire bytes.
comparison is diagnostic only: verification still uses exact received bytes;
no compression, signing, fragmentation policy, BLE or file behavior changes.
73 application/library unit tests, fourteen PTY cases, launcher smoke and strict
Linux/Windows target checks pass; the launcher binary is rebuilt. stop at
[the two-sample phone comparison](text-formatting-checkpoint.md#next-diagnostic-check).
native Windows hardware testing remains deferred; 16 KiB phone receipt is
still unverified. the older phone gates below remain historical evidence.

current candidate (2026-10-13): **16 KiB public text and preserved multiline paste**.
the user requested a 16,384 UTF-8 byte limit and preservation of pasted line
breaks, blank lines, indentation and spaces. the shared text codec and text-only
frame/assembly limits now support that size; control/file limits and BLE paths
are preserved. a local Unlicensed `rustyline-async` 0.4.9 patch enables bracketed
paste and keeps it as one editable draft until Enter, with a bounded viewport
and safe control-character rendering. received/own message output preserves
newlines and tabs. 71 application/library unit tests, five terminal-library
tests, fourteen PTY cases, launcher smoke and strict Linux/Windows type checks
pass; the launcher binary is rebuilt. these are software checks, not new radio
evidence. stop at [multiline receipt and larger text on the phone](text-formatting-checkpoint.md#next-physical-check).
the earlier 1,024-byte phone success remains the physically proven text limit.
native Windows testing remains deferred; no discovery or role changes.
the user subsequently attributed flattened formatting to stock BitChat,
rather than chatt3r. treat this as an installed-app observation; separate
phone presentation from payload preservation and delivery. no further source
change is requested. the 16 KiB radio gate remains pending.

previous checkpoint (2026-10-13): **ordinary Linux ↔ iPhone discovery and recovery confirmed**.
after the completed known-phone gate, Linux chat renews empty scan windows and returns to
discovery after recoverable setup/link failures, using the existing persistent
room. `--scan-only` stays finite; Windows lifecycle and BLE roles are unchanged.
the user's earlier comparison confirmed the saved-phone direct route still works; the
bypass repeatedly saw one fresh device but zero service events/property UUID
matches and no eligible candidate. that device's identity remains unconfirmed.
the current fix verifies BitChat GATT over direct LE on bounded fresh UUID-less
Linux stock-service candidates, with a five-second probe deadline and fair
512-entry ordering. it does not read the saved phone, use names, change bonds
or alter roles. only a verified service/characteristic reaches chat; signed
announcements still gate user text. visible-UUID, desktop and Windows paths
retain their connection choices. public/random discovered address types are
supported; the explicit known-phone wrapper retains its public-address path.
70 unit tests, twelve PTY cases, launcher smoke and strict Linux/Windows type
checks pass. the user tested `2db2ebc` with the saved-phone setting bypassed:
three fresh direct-LE GATT verifications and signed announcements, short text
both ways in the initial session, and incoming short text after each of two
link recoveries in the same process. discovery continued through empty
ten-second windows between sessions. this completes the ordinary-phone
checkpoint; [evidence and remaining limits](persistent-discovery.md#physical-evidence).
the run does not establish unpaired operation, random-address behavior,
out-of-range recovery or native Windows success. stop before a new milestone.
the earlier stop/pending instructions below describe the completed phone slice.
the local graph is in ignored `graphify-out/`; use it for navigation, then verify
source because its integrity report includes unresolved raw references and
collapsed edges. personal notes and received media are excluded.

latest update (2026-10-09): **known-phone room and retry checkpoint complete**.
after the `b4f3581` timing correction, the user confirmed all three requested
physical checks: repeated retries report five seconds, opening BitChat permits
short text both ways, and another close/reopen restores text in the same laptop
process. the earlier `f8fc03b` room check also worked except retry latency.
no new transcript or measured end-to-end reconnect latency was provided;
connection setup time is additional. this supersedes pending room/retry gates
below. Windows testing remains deferred. broader discovery/roles are separate
work and have not started; stop here until further direction.

current software checkpoint: **persistent known-phone terminal room** with direct
LE `--wait-for-peer`. failed writes, disconnects and notification closure now
return to waiting for the same phone without replacing the terminal. commands
work during setup/backoff; draft and history persist; submitted text is never
queued or replayed. 61 unit tests, strict Linux/Windows
checks, launcher smoke and nine PTY cases pass; the binary is rebuilt.
the first physical app-close check on 2026-10-09 detected notification closure
and started recovery, then **exited on OS error 38** during new setup.
the candidate now retries this errno only after a previously successful
direct-LE setup, retaining fatal cold-start/configuration/unsupported-protocol
guards. socket errors include the setup stage and underlying errno; no
protocol or discovery/role changes. the subsequent physical result is recorded above.
the completed gate was
[commands with the app closed, then close/reopen and short text both ways](reconnect.md#known-phone-recovery-device-checkpoint)
without restarting the laptop. only fresh presence is sent; duplicate history
and per-run file quota persist, while keys and partial assemblies reset.
the user deferred native Windows testing until after this build. general
scanning, Windows recovery and BLE roles are unchanged. the
zero-argument lifecycle audit is complete; broader implementation remains separate.

the phone protocol checkpoint is now **user-confirmed two-way 100-, 256- and
1,024-byte numbered ASCII public text** after the reference-zlib level-5
correction in `8699b17`. the Linux transcript records outgoing compressed
payloads of 48/90/325 bytes over 2/2/5 frames and incoming decoded sizes of
100/256/1,024 bytes; the user explicitly confirmed phone-side receipt.
ATT MTU stayed 185, value limit 182, configured writes 128. the earlier
outbound 100-byte failure and software diagnosis remain recorded in
[long-text-checkpoint.md](long-text-checkpoint.md). short text also worked.
one startup missing-service retry followed by connection is observed;
known-phone app close/reopen is now user-confirmed separately. native Windows longer text,
Unicode/high-diversity radio cases and file-mode text remain untested.
stop at this hardware checkpoint. discovery and BLE roles are unchanged;
zero-argument connectivity is separate follow-up work.

current snapshot: **user-confirmed two-way public text over BLE between the
Linux laptop and Windows PC**, first on the stock service with iphone Bluetooth
off and later on the desktop-only service with iphone Bluetooth **on throughout**.
the user explicitly clarified that the phone-on run exchanged text **both
ways**. we do not have a saved simultaneous console transcript from that run.
this is not a finished multi-device link. check the working tree, current code
and [laptop-to-laptop.md](laptop-to-laptop.md) before updating claims.

## purpose and evidence

build an infrastructure-free cross-platform link for nearby **text and files**.
BitChat supplies the protocol/compatibility reference, not an invention we
claim as ours. [context.md](../context.md) describes the long-term goal, not
what is shipped. **small public file receive is opt-in; four iPhone JPEG
saves are verified locally: 3,485 bytes twice (identical hashes), 39,907 and
44,478 bytes; all fully decode**. the first pair is 252×448 and the larger
images are 336×448. the user visually confirmed the first saved image
matches the image sent. no original file is
available for byte/hash comparison. ATT MTU 517/value 514 was confirmed on an
earlier run; the successful excerpts did not include negotiated MTU or fragment
flags/count. no file sending,
private messages, delivery receipts
or general cross-platform reconnect are implemented.

| path | evidence |
| --- | --- |
| stock iphone ↔ linux | bidirectional public text user-confirmed on physical BLE, including 100/256/1,024-byte compressed numbered ASCII after `8699b17`; earlier short-text run confirmed offline operation, switch states not recorded for this longer-text run |
| windows → iphone | user-confirmed native Windows BLE client text; iphone → windows not separately confirmed |
| linux ↔ windows pc | **user-confirmed two-way public text over BLE with iphone Bluetooth off** using the stock service. Linux received signed `windows-pc` announcement and text `yo`, `ok got it`; Linux sent `hi`, `yoooooooo`. user also confirmed **two-way text** on the desktop-only service with phone Bluetooth **on throughout**; no simultaneous phone-on transcript or Wi-Fi/cellular switch states were recorded |
| linux ↔ linux | not working; this laptop's Realtek adapter rejected a temporary BlueZ advertisement (`Invalid Parameters (0x0d)`) |
| software-only simulated peers | signed two-way text, fragmented frames, duplicate/rejection tests; **not** radio evidence |
| stock iphone → linux public image | four valid JPEG saves: 3,485 bytes twice with identical hashes (252×448), plus 39,907 and 44,478 bytes (336×448); all fully decode locally. first image visually confirmed by user. repeated receive and larger content observed; original-byte comparison, encoded frame sizes and compression flags unavailable |

public text is **not encrypted**. signing identities are ephemeral for each
connection, not trusted device pairing. the software text cap is **1,024 UTF-8
bytes**; 100/256/1,024-byte numbered ASCII is now confirmed both ways on
the Linux ↔ iphone link. native Windows longer text remains unverified. the
launcher's `128`-byte frame limit is operator-selected, **not a measured MTU**.
a successful GATT write is not an application delivery receipt. never replay
an ambiguous message after link failure.

## architecture checkpoint: proven one-link text

```text
windows pc --host (WinRT GATT; stock service two-way with phone off,
                    default desktop-only service two-way with phone on)
  ↑ central writes / ↓ characteristic notifications
linux laptop (btleplug fresh scan + connect + subscribe)
  ↔ shared BitChat-compatible signed packets, Receiver, terminal chat
```

- `desktop/bitchat-terminal/src/bin/chatt3r.rs`: `discover`, `LinkWriter`,
  `send`, `Receiver::receive`, `Room::operation`, `chat_session`, and Windows `--host` entry point. same
  packet validation and UI are used for the client and host transports.
  `--desktop-peer` selects UUID `88d5ec18-2621-4233-ad22-82702a601c97`
  for Linux/Windows central discovery; no flag still scans stock BitChat.
  Windows `--host` defaults to desktop; `--host --stock-host` retains the
  original phone-off host route for explicit regression tests.
- `desktop/bitchat-terminal/src/baseline/windows_gatt.rs`: native Windows
  GATT service under the desktop-only UUID, single ordered inbound write
  worker, subscribed-client checks, targeted notifications, reported ATT MTU
  cap and explicit cleanup. the host waits for a valid signed incoming
  announcement before notifying.
- `desktop/bitchat-terminal/src/baseline/host_policy.rs`: pure single-central
  subscription rules tested without Windows hardware. a briefly empty
  subscriber list gets a grace period; a different or additional subscriber
  causes the current host to fail closed.
- `desktop/bitchat-terminal/src/baseline/protocol.rs`: upstream-compatible
  wire format, signing and fragmentation. the new pure `baseline/text_payload.rs`
  is exported by `src/lib.rs` and implements bounded text raw DEFLATE. outgoing
  public messages follow the pinned compression threshold/diversity gate;
  incoming signatures authenticate exact wire bytes before text inflation.
  `Receiver::receive` checks UTF-8 and deduplicates decoded content. control
  packets keep the old short subset; see `long-text-checkpoint.md` for exact
  paths, source attribution, bounds and compression identity limitations.
  `baseline/linux_att.rs`: working
  separate Linux-only raw-ATT workaround for the known iphone; **don't
  regress** it to change the Windows host. `baseline/discovery.rs` rejects
  BlueZ cached UUIDs until there is fresh scan evidence.
- `desktop/bitchat-terminal/src/baseline/file_packet.rs` and `src/lib.rs`:
  a **pure, bounded canonical-v2-layout file TLV codec** with independent
  layout fixture (strict reader; no legacy-length or multi-content support),
  also used by opt-in `--bin chatt3r` receive. `baseline/file_wire.rs`
  parses signed-v2 `0x22`, checks the announced peer's key, then bounds
  raw-DEFLATE expansion and TLV decoding. `baseline/file_fragments.rs` now
  holds at most eight ~65 KiB signed-file-bound `0x20` assemblies for 30s,
  and decodes strictly bounded raw-DEFLATE v1 `0x20` frames **only when their
  expanded fragment prefix marks public file `0x22`**. non-file and the
  working text reassembler remain separate. `baseline/file_store.rs` writes
  to an explicit existing directory using a random `.bin` name, MIME/magic
  checks and a 16-file-per-run quota. no
  filename from the wire becomes a path. **software tests pass; four
  stock-iPhone JPEG saves fully decode, including an identical 3,485-byte
  repeat and larger 39,907/44,478-byte content**. exact encoded outer-frame
  sizes were not retained. the earlier
  46-part image and compressed-fragment behavior still need specific radio
  evidence; the successful excerpt records value sizes but no flags/count.
  original-byte/hash comparison, Swift compression byte identity and broader
  stock media compatibility remain unproven. no file sending, private media
  or delivery ACKs.
- [upstream-analysis.md](upstream-analysis.md) records source attribution;
  [direct-le.md](direct-le.md) records phone-path design/evidence;
  [windows.md](windows.md) has native PowerShell run commands;
  [laptop-to-laptop.md](laptop-to-laptop.md) records the hardware milestone
  and duplicate-link **design, not shipped**. build `--bin chatt3r`, not the
  preserved legacy `bitchat` binary.

## hardware sequence and current blockers

prior Windows runs showed peripheral support `true`, advertising `started`
(initial `aborted/success` could precede `started/success`), subscription,
then rejected writes with ATT `0x03`. the Windows GATT host reported a
**subscriber conflict with `count=2`**; the inbound writer was not its
initially selected central. turning iphone Bluetooth off allowed the later
signed two-way text session. that does **not prove** the iphone was the
second subscriber; closing its app alone had not prevented the conflict.
`count=2` means two WinRT subscribed sessions, not necessarily two physical
devices. don't unpair/reset devices to hide this issue. a new **desktop-only
service UUID** is now used by Windows `--host`; stock BitChat's upstream
iOS central filters for its own service UUID, and the Linux client must opt
in with `--desktop-peer`. this separates discovery, not packet format or
cryptographic trust. the user explicitly confirmed **two-way public text**
on the desktop service with phone Bluetooth on throughout; no simultaneous
phone-on transcript was retained. fallback to the old stock-service host only
with explicit Windows `--host --stock-host` and Linux
`CHATT3R_LE_PEER= ./scripts/chatt3r ...`, with phone Bluetooth off.

in the successful run Linux logged two announcement fragments from
`windows-pc`, `[windows-pc] yo`, `[windows-pc] ok got it`, and outbound
`hi` / `yoooooooo`; the user confirmed the exchange worked. after a signed
`windows-pc left`, Linux's later periodic announcement failed because BlueZ's
`WriteValue` GATT D-Bus object disappeared. the user thinks they pressed
Ctrl-C on the Windows host. this is **consistent with peer shutdown**, not
a bad 128-byte limit. `chatt3r.rs` now labels that error as a disappeared
characteristic rather than suggesting MTU. do not auto-replay messages.

### next work, in order

the known-phone room and fixed retry check is **complete by user confirmation**;
see [reconnect.md](reconnect.md#known-phone-recovery-device-checkpoint).
preserve the separate phone longer-text evidence in
[long-text-checkpoint.md](long-text-checkpoint.md). native Windows tests remain
deferred; out-of-range recovery and broader discovery/roles are not established
by this result. stop before starting another implementation milestone.

1. **retain the two-way phone-on confirmation and, when practical, collect
   simultaneous console evidence in a repeat test** on the same pair.
   Windows runs `--host`; Linux runs `./scripts/chatt3r --desktop-peer
   --scan-only --scan-seconds 30` and then `./scripts/chatt3r --desktop-peer
   --debug --scan-seconds 90 --name laptop` (each on one shell line). the
   launcher bypasses its saved phone for this flag. the user already confirmed
   text in both directions with phone Bluetooth on throughout; collecting
   sanitized logs would improve provenance, not establish two-way text for
   the first time. don't infer Wi-Fi/cellular switch states or multi-subscriber
   resilience from that run.
2. if `count=2` persists on the desktop service, design competing-subscriber
   handling: bind fragments and notifications to a selected GATT session
   after validation, reject/ignore others without blacklisting the chosen
   one, and don't silently switch peers or replay ambiguous writes. this
   would be a separate subsystem; a unique UUID alone is not authentication
   or general laptop-to-laptop role negotiation. keep the phone-off proven
   session as regression evidence. record Wi-Fi/cellular switch states if
   measuring a fully offline run.
3. test Windows `/quit`/Ctrl-C and Linux teardown, out-of-range behavior and
   restart explicitly. only known-phone direct-LE wait mode has a
   software-tested reconnect candidate. desktop/Windows recovery and
   application delivery ACKs remain absent.
4. **compare known sender bytes and retain specific compression evidence:** one
   small public iPhone JPEG has now been saved after rebuilding. local checks
   found **3,485 bytes, JPEG 252×448 RGB, mode 0600**, with the SHA-256 matching
   the receiver's output and full image decode passing. the user visually
   confirmed it matches the image sent. no original file is available, so
   original-byte equality is not established. subsequent sends produced an
   identical 3,485-byte repeat (matching hash) and 39,907/44,478-byte JPEGs
   that both fully decode at 336×448 RGB. repeated receive and larger decoded
   content are confirmed; encoded outer-frame sizes were not retained.
   the excerpt contains type-`0x20` values of 458/328/80/168/504/431 bytes,
   but no flags, fragment counts or negotiated MTU; do not infer those from
   this successful save. retain only sanitized metadata in git.
   the earlier image run showed `0x22`-marked `0x20` parts 2..5/46 declared 504
   but arriving as 182 (negotiated MTU 185). the user then **confirmed real
   ATT MTU 517/value limit 514**, signed iPhone text (`yo`), full 504-byte
   file fragments, two valid-sized v1 `0x20` frames with compression flag
   `0x04` (original type unknown), and failure at `file frame exceeds
   first-radio budget` around fragment 36/46. no saved image was reported.
   stock Swift `TransportConfig.bleDefaultFragmentSize=469` explains the
   504-byte fragment layout, not general delivery. `file_fragments.rs` now
   uses `file_wire.rs`'s existing bounded outer-frame ceiling (~65 KiB)
   instead of 16 KiB, and only decompresses v1 `0x20` in file-opted mode
   with exact stream length/end/ratio and <=1024-byte expanded prefix, then
   checks for original `0x22`. the full v2 packet still requires peer-key
   signature, size, MIME and safe file-store validation. the new collector
   path has saved small and larger JPEGs on radio; **exact >16 KiB encoded
   assembly and compressed fragments lack specific recorded radio metadata**.
   rebuild before a physical repeat, use one harmless public image with user
   consent, and compare saved bytes with known sender bytes when available.
   share only sanitized error/size/fragment metadata and whether a
   `.bin` was saved, never raw bytes/IDs or the device address the user
   included in their local transcript. if an image remains too large after
   reassembly, keep the bounds and report a clear rejection; don't raise
   limits or replay messages blindly. text default stays 185; no bonds or
   adapters were changed. Linux ↔ Linux still needs a capable advertiser.

## local checks and safety

```bash
cargo test --offline --locked --manifest-path desktop/bitchat-terminal/Cargo.toml --bin chatt3r --lib
cargo clippy --offline --locked --manifest-path desktop/bitchat-terminal/Cargo.toml --bin chatt3r -- -D warnings
python3 tests/launcher-smoke.py
python3 tests/test-text-samples.py
python3 desktop/bitchat-terminal/tests/ui-smoke.py
cargo check --offline --locked --target x86_64-pc-windows-gnu --manifest-path desktop/bitchat-terminal/Cargo.toml --bin chatt3r
cargo clippy --offline --locked --target x86_64-pc-windows-gnu --manifest-path desktop/bitchat-terminal/Cargo.toml --bin chatt3r -- -D warnings
```

Windows-target checks **do not test the PC radio**. the Windows PC must
build/run the host natively. don't recommend WSL as a substitute for its
Bluetooth adapter. use lowercase architectural checkpoints with code paths,
data flow and evidence. don't edit/stage/commit the user's untracked
`codexguide.md`, real phone address, `~/.zshrc`, raw sensitive logs or Pi
session export. avoid bond deletion or adapter resets as routine fixes;
review staged changes and push tested, honestly labeled updates.
