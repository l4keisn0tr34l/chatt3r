# public file send checkpoint — software-tested, not radio-verified

status (2026-12-18): **linux → iphone public file sending is implemented and
software-tested. no phone has shown a chatt3r-sent file yet.** receive
(iphone → linux) is unchanged and keeps its radio evidence in
[file-transfer-audit.md](file-transfer-audit.md).

## what you type

```text
./scripts/chatt3r --debug --receive-files ~/chatt3r-file-test
...
iphone is nearby
/send ~/Pictures/small.jpg
Sending small.jpg (3485 bytes, image/jpeg) as 8 BLE frames…
[you] file small.jpg submitted; delivery unconfirmed — check the other screen.
```

`/send` works only on the Linux phone link started with `--receive-files`,
because that is the only mode that requests ATT MTU 517. without it, or on the
BlueZ/desktop/windows paths, chatt3r says so and sends nothing. the file must
be 1..65,536 bytes. paths may be quoted and may start with `~/`. a multiline
paste is always chat text, never a command.

## data flow

```text
/send <path>
  → chatt3r.rs:file_command / load_outgoing_file   bounded read, basename only, MIME from magic bytes
  → file_packet.rs:FilePayload::encode             stock v2 TLV: name, size, mime, content
  → file_wire.rs:encode_signed                     v2 0x22, TTL 7, no recipient; canonical compression;
                                                   Ed25519 over the TTL-0 padded preimage
  → protocol.rs:fragment_encoded                   unsigned v1 0x20 frames, 469-byte chunks = 504-byte values,
                                                   original type 0x22, at most 256 parts
  → chatt3r.rs:send_frames via Room::write         ordered ATT Write Requests; stop at the first failure
```

- **signature.** stock iOS doesn't verify the received bytes directly. it
  decodes the packet, then re-runs `BinaryProtocol.encode` on the decoded TLV
  (`BitchatPacket.toBinaryDataForSigning`) and verifies that. so the sender
  must sign exactly what that re-encoding produces. `text_payload.rs:canonical_deflate`
  now holds the one Swift compression decision used by text and files:
  at least 100 bytes, fewer than 90% unique bytes over `min(len, 256)`, and
  level-5 raw DEFLATE only if it comes out strictly smaller.
- **photos aren't compressed.** a JPEG/PNG TLV uses nearly every byte value, so
  the gate says no. the four saved iPhone JPEGs measure 0.996–1.0 unique ratio.
  photo sends therefore don't depend on Apple-vs-zlib byte identity.
- **compressible files** (text, logs, some PDFs) do depend on it. Python zlib
  reproduces our outbound bytes, and the macOS stock-codec CI has already
  matched this zlib configuration for compressed text up to 16 KiB. a file
  fixture shaped for that check is in `test-vectors/outbound-file-v2.json`,
  but it has **not** been run there yet (the Swift test is on an unmerged
  branch and reads only the text fixture).
- **fragments** copy the layout the phone itself sent on this hardware:
  469-byte chunk + 13-byte fragment prefix + 22-byte v1 header = 504 bytes.
  that is under iOS's 1,280-byte fragment cap and within the observed
  517/514 negotiation. a 64 KiB file is about 142 frames, under Android's
  256-part cap.
- **MIME** comes from content, never the extension: `image/jpeg`, `image/png`,
  `image/gif`, `image/webp`, `application/pdf`, else
  `application/octet-stream`. iOS rejects a known type whose magic bytes
  disagree and has no catch-all for a missing MIME.
- **privacy.** the TLV is public plaintext, broadcast to everyone nearby. only
  the file's basename goes on the wire (control characters removed, ≤255
  bytes), never the local directory.

## upstream vs new

the envelope, TLV order, compression rule, signing preimage and fragment
layout follow the pinned Unlicensed Swift (`BLEService.sendFileBroadcast`,
`BitchatFilePacket.swift`, `BinaryProtocol.swift`, `MimeType.swift`,
`BLEFileTransferHandler.swift`). new here: the bounded Rust sender, the shared
compression helper, the raw-bytes fragmenter, the `/send` command and its
gating, and the tests.

## evidence

software only:

- `file_wire.rs`: the sender reproduces the independent Python
  `file-wire-v2.json` uncompressed frame byte-for-byte (Ed25519 is
  deterministic). a separately written iOS-style re-encoder rebuilds the
  preimage from the *decoded* TLV and verifies signatures for small,
  high-entropy, compressible and padded-compressible files.
  `outbound-file-v2.json` locks five outbound cases. Python zlib + Ed25519
  agree with all of them.
- `chatt3r.rs`: a 39,907-byte JPEG-shaped file produces 86 frames of 504 bytes
  (version 1, `0x20`, TTL 7, unsigned, original `0x22`). fed in reverse order
  into our own `--receive-files` receiver, it saves byte-identical content.
  a write failure stops the train after the failed frame, with no resend.
  loading rejects empty, oversized, missing and non-regular files.
- PTY smoke: `/send` while waiting or mid-write says "file was not sent or
  queued" and writes nothing. a real `/send` in the room reassembles and
  verifies against the session's announced key.
- 81 unit tests, launcher smoke, text-sample tests, 14 PTY cases, strict
  clippy. the Windows-target check/clippy pass as type checks only: mingw
  isn't installed on this laptop, so libz-sys's C build was stubbed for
  `cargo check`, which never links.

not established: any phone receipt, iOS display of a chatt3r file, the
installed v1.7.1 app's behavior (the source reviewed is a newer pin), Android,
Windows, compressed-file identity on the real Apple codec above 16 KiB, and
delivery receipts. GATT write success is not delivery.

## next physical check

1. quit any running chat, then `./scripts/chatt3r --build`.
2. `./scripts/chatt3r --debug --receive-files ~/chatt3r-file-test`
   (the saved-phone setting picks direct LE). check that the debug line
   shows `negotiated ATT MTU=517` and the prompt lists `/send <path>`.
3. wait for the phone's `is nearby` line. send a short text first and confirm
   it shows on the phone.
4. copy one of the 3,485-byte saved images to a `.jpg` name and `/send` it
   (8 frames). does it appear in the iPhone public chat?
5. if yes, send the 39,907-byte one (86 frames).
6. optional: a small `.txt` (compressed path, shows as a generic file).

no outbound train above 5 frames is radio-proven yet, so the 86-frame send is
new ground. the pinned iOS source shows no inbound write rate limiter.

report: whether the phone showed each file, and the `[tx]` and
`[tx-complete] frames_submitted=… elapsed_ms=…` lines. don't share device
addresses or raw logs. if nothing appears, stop. don't raise limits or resend
in a loop.
