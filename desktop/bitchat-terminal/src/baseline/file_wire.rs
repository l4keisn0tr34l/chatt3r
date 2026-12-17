//! Software-only v2 public file outer frames: bounded parse/verify and the
//! matching signed sender. No BLE, fragmentation or saving here.
//! Layout/padding follows the pinned Unlicensed BitFoundation BinaryProtocol.swift.
//! The compressed preimage authenticates the *wire bytes*; it does not prove
//! that another implementation would recompress to identical canonical bytes.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use flate2::{Decompress, FlushDecompress, Status};

use super::file_packet::{FilePayload, MAX_FILE_BYTES};
use super::text_payload::canonical_deflate;

const MAX_TLV_BYTES: usize = MAX_FILE_BYTES + 1024;
const HEADER: usize = 24; // v2 header (16) + sender (8); broadcast has no recipient
pub const MAX_FILE_WIRE_BYTES: usize = HEADER + MAX_TLV_BYTES + 64;
const MAX_FRAGMENT_PAYLOAD_BYTES: usize = 1024; // v1 0x20, including 13-byte fragment prefix

/// A parsed, still-untrusted frame. The caller must obtain the sender's key
/// from a separately verified announcement and call `verify_wire_signature`.
#[derive(Debug)]
pub struct FileWire<'a> {
    pub sender: [u8; 8],
    pub timestamp: u64,
    pub ttl: u8,
    pub original_size: Option<usize>,
    pub wire_payload: &'a [u8], // raw DEFLATE if original_size is Some
    signature: [u8; 64],
}

impl<'a> FileWire<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, &'static str> {
        if bytes.len() < HEADER + 64 || bytes.len() > MAX_FILE_WIRE_BYTES {
            return Err("invalid file frame length");
        }
        // Only signed v2 public file broadcasts. Reject recipient, route,
        // RSR and reserved flags instead of silently losing their context.
        let flags = bytes[11];
        if bytes[0] != 2 || bytes[1] != 0x22 || flags & !0x06 != 0 || flags & 0x02 == 0 {
            return Err("not a supported signed public v2 file frame");
        }
        let len = u32::from_be_bytes(bytes[12..16].try_into().unwrap()) as usize;
        if len > MAX_TLV_BYTES
            || HEADER.checked_add(len).and_then(|n| n.checked_add(64)) != Some(bytes.len())
        {
            return Err("invalid file payload length or trailing bytes");
        }
        let (original_size, wire_payload) = if flags & 0x04 != 0 {
            if len < 5 {
                return Err("missing original size or deflate bytes");
            }
            let size = u32::from_be_bytes(bytes[HEADER..HEADER + 4].try_into().unwrap()) as usize;
            let deflate = &bytes[HEADER + 4..HEADER + len];
            if size == 0
                || size > MAX_TLV_BYTES
                || deflate.is_empty()
                || size > deflate.len().saturating_mul(1032)
            {
                return Err("invalid compressed file bounds");
            }
            (Some(size), deflate)
        } else {
            (None, &bytes[HEADER..HEADER + len])
        };
        Ok(Self {
            sender: bytes[16..HEADER].try_into().unwrap(),
            timestamp: u64::from_be_bytes(bytes[3..11].try_into().unwrap()),
            ttl: bytes[2],
            original_size,
            wire_payload,
            signature: bytes[HEADER + len..].try_into().unwrap(),
        })
    }

    /// TTL changes on relay. Rebuild the unsigned default-padded preimage
    /// over the original wire payload; never accept this alone as a file.
    pub fn signing_bytes(&self) -> Vec<u8> {
        signing_preimage(
            self.sender,
            self.timestamp,
            self.original_size,
            self.wire_payload,
        )
    }

    pub fn verify_wire_signature(&self, key: &VerifyingKey) -> Result<(), &'static str> {
        key.verify_strict(
            &self.signing_bytes(),
            &Signature::from_bytes(&self.signature),
        )
        .map_err(|_| "invalid file wire signature")
    }

    /// Only the uncompressed case can be passed to the bounded TLV decoder.
    /// Call *after* signature verification; this method is not authentication.
    pub fn uncompressed_payload(&self) -> Result<FilePayload, &'static str> {
        if self.original_size.is_some() {
            return Err("compressed file requires a bounded raw DEFLATE decoder");
        }
        FilePayload::decode(self.wire_payload)
    }

    /// Verify before expanding untrusted bytes. The caller must first bind
    /// sender/timestamp to its live peer and a verified announcement key.
    pub fn decode_verified(&self, key: &VerifyingKey) -> Result<FilePayload, &'static str> {
        self.verify_wire_signature(key)?;
        match self.original_size {
            None => self.uncompressed_payload(),
            Some(size) => {
                let bytes = inflate_exact(self.wire_payload, size)?;
                FilePayload::decode(&bytes)
            }
        }
    }
}

/// Swift `toBinaryDataForSigning`: TTL zero, no RSR, default padding.
fn signing_preimage(
    sender: [u8; 8],
    timestamp: u64,
    original_size: Option<usize>,
    wire_payload: &[u8],
) -> Vec<u8> {
    let len = wire_payload.len() + if original_size.is_some() { 4 } else { 0 };
    let mut bytes = Vec::with_capacity(HEADER + len + 255);
    bytes.extend([2, 0x22, 0]);
    bytes.extend(timestamp.to_be_bytes());
    bytes.push(if original_size.is_some() { 0x04 } else { 0 });
    bytes.extend((len as u32).to_be_bytes());
    bytes.extend(sender);
    if let Some(size) = original_size {
        bytes.extend((size as u32).to_be_bytes());
    }
    bytes.extend(wire_payload);
    // BitFoundation MessagePadding.optimalBlockSize accounts for 16 bytes
    // of overhead; pad declines buckets requiring >255 pad bytes.
    if let Some(bucket) = [256, 512, 1024, 2048]
        .into_iter()
        .find(|n| bytes.len() + 16 <= *n)
    {
        let pad = bucket - bytes.len();
        if pad <= 255 {
            bytes.resize(bucket, pad as u8);
        }
    }
    bytes
}

/// Build a signed public v2 `0x22` broadcast the way stock Swift
/// `sendFileBroadcast` does: TTL 7, no recipient, and the payload compressed
/// exactly when `BinaryProtocol.encode` would compress it. iOS verifies the
/// signature over its own canonical re-encoding of the decoded TLV, so the
/// preimage signed here must equal that re-encoding, not merely be valid.
/// Unpadded wire bytes; the caller fragments them. Not a delivery receipt.
pub fn encode_signed(
    file: &FilePayload,
    sender: [u8; 8],
    timestamp: u64,
    key: &SigningKey,
) -> Result<Vec<u8>, &'static str> {
    let tlv = file.encode()?;
    let (original_size, wire_payload) = match canonical_deflate(&tlv)? {
        Some(deflate) => (Some(tlv.len()), deflate),
        None => (None, tlv),
    };
    let signature = key
        .sign(&signing_preimage(
            sender,
            timestamp,
            original_size,
            &wire_payload,
        ))
        .to_bytes();
    let len = wire_payload.len() + if original_size.is_some() { 4 } else { 0 };
    let mut bytes = Vec::with_capacity(HEADER + len + 64);
    bytes.extend([2, 0x22, 7]);
    bytes.extend(timestamp.to_be_bytes());
    bytes.push(0x02 | if original_size.is_some() { 0x04 } else { 0 });
    bytes.extend((len as u32).to_be_bytes());
    bytes.extend(sender);
    if let Some(size) = original_size {
        bytes.extend((size as u32).to_be_bytes());
    }
    bytes.extend(&wire_payload);
    bytes.extend(signature);
    if bytes.len() > MAX_FILE_WIRE_BYTES {
        return Err("signed file frame exceeds first-transfer budget");
    }
    Ok(bytes)
}

/// Only for a signed-file candidate's *unsigned* 0x20 frame. Never use the
/// inflated fragment as a file: the complete original v2 packet still needs
/// announcement-key binding and Ed25519 verification before persistence.
pub fn inflate_fragment_payload(
    compressed: &[u8],
    expected: usize,
) -> Result<Vec<u8>, &'static str> {
    if !(14..=MAX_FRAGMENT_PAYLOAD_BYTES).contains(&expected)
        || expected > compressed.len().saturating_mul(1032)
    {
        return Err("compressed fragment exceeds file-receive bounds");
    }
    inflate_exact(compressed, expected)
}

fn inflate_exact(compressed: &[u8], expected: usize) -> Result<Vec<u8>, &'static str> {
    if expected == 0 || expected > MAX_TLV_BYTES || compressed.is_empty() {
        return Err("invalid raw DEFLATE bounds");
    }
    // One extra output byte detects under-declared expansion. Require the
    // end marker AND full input consumption; a full output buffer is not proof
    // of completion, and trailing compressed bytes must not be accepted.
    let mut output = vec![0; expected + 1];
    let mut inflater = Decompress::new(false); // false = raw DEFLATE, no zlib header
    loop {
        let (before_in, before_out) = (inflater.total_in(), inflater.total_out());
        let status = inflater
            .decompress(
                &compressed[before_in as usize..],
                &mut output[before_out as usize..],
                FlushDecompress::Finish,
            )
            .map_err(|_| "invalid raw DEFLATE stream")?;
        let (read, written) = (inflater.total_in() as usize, inflater.total_out() as usize);
        if written > expected {
            return Err("expanded file exceeds declared size");
        }
        if status == Status::StreamEnd {
            if read != compressed.len() || written != expected {
                return Err("incomplete or trailing raw DEFLATE data");
            }
            output.truncate(expected);
            return Ok(output);
        }
        if read == before_in as usize && written == before_out as usize {
            return Err("stalled or incomplete raw DEFLATE stream");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vectors() -> serde_json::Value {
        serde_json::from_str(include_str!("../../test-vectors/file-wire-v2.json")).unwrap()
    }

    #[test]
    fn independent_signed_v2_preimages() {
        let vectors = vectors();
        let public_key: [u8; 32] = hex::decode(vectors["public_key_hex"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let key = VerifyingKey::from_bytes(&public_key).unwrap();
        for case in vectors["cases"].as_array().unwrap() {
            let bytes = hex::decode(case["wire_hex"].as_str().unwrap()).unwrap();
            let parsed = FileWire::parse(&bytes).unwrap();
            let mut expected =
                hex::decode(case["signing_input_prefix_hex"].as_str().unwrap()).unwrap();
            expected.extend(std::iter::repeat_n(
                case["signing_padding_byte"].as_u64().unwrap() as u8,
                case["signing_padding_count"].as_u64().unwrap() as usize,
            ));
            assert_eq!(parsed.signing_bytes(), expected);
            assert_eq!(
                parsed.original_size.is_some(),
                case["compressed"].as_bool().unwrap()
            );
            parsed.verify_wire_signature(&key).unwrap();
            let decoded = parsed.decode_verified(&key).unwrap();
            assert_eq!(decoded.file_name.as_deref(), Some("note.txt"));
            if parsed.original_size.is_none() {
                let file = parsed.uncompressed_payload().unwrap();
                assert_eq!(file.file_name.as_deref(), Some("note.txt"));
                assert_eq!(file.content, b"hello from nearby\n");
            } else {
                assert!(parsed.uncompressed_payload().is_err());
                assert_eq!(decoded.content, vec![b'A'; 400]);
                assert_eq!(
                    parsed.original_size,
                    Some(case["payload_length"].as_u64().unwrap() as usize)
                );
                assert_eq!(
                    hex::encode(parsed.wire_payload),
                    case["raw_deflate_hex"].as_str().unwrap()
                );
            }
            let mut changed_ttl = bytes.clone();
            changed_ttl[2] = 1;
            FileWire::parse(&changed_ttl)
                .unwrap()
                .verify_wire_signature(&key)
                .unwrap();
            let mut tampered = bytes.clone();
            tampered[HEADER + 4] ^= 1;
            assert!(FileWire::parse(&tampered)
                .unwrap()
                .verify_wire_signature(&key)
                .is_err());
            let last = tampered.len() - 1;
            tampered = bytes;
            tampered[last] ^= 1;
            assert!(FileWire::parse(&tampered)
                .unwrap()
                .verify_wire_signature(&key)
                .is_err());
        }
    }

    #[test]
    fn sender_reproduces_independent_uncompressed_fixture_byte_for_byte() {
        // Ed25519 is deterministic: same key, file and header => same wire.
        let vectors = vectors();
        let seed: [u8; 32] = hex::decode(vectors["seed_hex"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let key = SigningKey::from_bytes(&seed);
        let case = &vectors["cases"][0];
        assert_eq!(case["compressed"], false);
        let wire = hex::decode(case["wire_hex"].as_str().unwrap()).unwrap();
        let parsed = FileWire::parse(&wire).unwrap();
        let file = parsed.decode_verified(&key.verifying_key()).unwrap();
        let rebuilt = encode_signed(&file, parsed.sender, parsed.timestamp, &key).unwrap();
        assert_eq!(hex::encode(rebuilt), hex::encode(wire));
    }

    /// What stock iOS does on receipt, written independently of the sender:
    /// decode to the plain TLV, re-run BinaryProtocol.encode's compression
    /// gate (threshold 100, <90% unique of min(len,256), level-5 raw DEFLATE
    /// strictly smaller), rebuild the TTL-0 padded preimage and verify.
    fn ios_style_preimage(wire: &[u8], tlv: &[u8]) -> Vec<u8> {
        use flate2::{write::DeflateEncoder, Compression};
        use std::io::Write;
        let unique = tlv.iter().collect::<std::collections::HashSet<_>>().len();
        let eligible = tlv.len() >= 100 && (unique as f64) / (tlv.len().min(256) as f64) < 0.9;
        let deflated = eligible
            .then(|| {
                let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(5));
                encoder.write_all(tlv).unwrap();
                encoder.finish().unwrap()
            })
            .filter(|d| d.len() < tlv.len());
        let mut out = vec![2, 0x22, 0];
        out.extend(&wire[3..11]); // timestamp
        out.push(if deflated.is_some() { 4 } else { 0 });
        let body: Vec<u8> = match &deflated {
            Some(d) => [(tlv.len() as u32).to_be_bytes().to_vec(), d.clone()].concat(),
            None => tlv.to_vec(),
        };
        out.extend((body.len() as u32).to_be_bytes());
        out.extend(&wire[16..24]); // sender
        out.extend(body);
        for block in [256usize, 512, 1024, 2048] {
            if out.len() + 16 <= block {
                if block - out.len() <= 255 {
                    let pad = block - out.len();
                    out.resize(block, pad as u8);
                }
                break;
            }
        }
        out
    }

    #[test]
    fn sent_files_verify_against_an_independent_canonical_reencoding() {
        let key = SigningKey::from_bytes(&[0x37; 32]);
        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe0];
        jpeg.extend((0..40_000).map(|_| rand::random::<u8>()));
        let text: Vec<u8> = (0..5000)
            .flat_map(|i| format!("line {i}\n").into_bytes())
            .take(MAX_FILE_BYTES)
            .collect();
        let cases = [
            ("small", b"tiny".to_vec(), false),
            ("high-entropy", jpeg, false),
            ("compressible", text, true),
            ("padded-compressible", vec![b'z'; 700], true),
        ];
        for (label, content, expect_compressed) in cases {
            let file = FilePayload {
                file_name: Some(format!("{label}.bin")),
                mime_type: Some("application/octet-stream".into()),
                content,
            };
            let wire = encode_signed(&file, [0x5a; 8], 1_700_000_000_000, &key).unwrap();
            assert_eq!(wire[..3], [2, 0x22, 7], "{label}");
            assert_eq!(wire[11] & 0x04 != 0, expect_compressed, "{label}");
            let parsed = FileWire::parse(&wire).unwrap();
            assert_eq!(parsed.decode_verified(&key.verifying_key()).unwrap(), file);
            let preimage = ios_style_preimage(&wire, &file.encode().unwrap());
            assert_eq!(preimage, parsed.signing_bytes(), "{label}");
            key.verifying_key()
                .verify_strict(
                    &preimage,
                    &Signature::from_bytes(&wire[wire.len() - 64..].try_into().unwrap()),
                )
                .unwrap();
        }
        let too_big = FilePayload {
            file_name: None,
            mime_type: None,
            content: vec![1; MAX_FILE_BYTES + 1],
        };
        assert!(encode_signed(&too_big, [0; 8], 0, &key).is_err());
    }

    /// Deterministic outbound fixture: what this sender emits for fixed
    /// public test keys, headers and content. Consumed by the macOS stock
    /// BitFoundation check; regenerate only when the sender intentionally changes.
    fn outbound_vectors() -> serde_json::Value {
        let key = SigningKey::from_bytes(&[0x42; 32]);
        let (sender, timestamp) = ([0x11; 8], 0x0000_0193_0000_0000_u64);
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut noise = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    (state >> 33) as u8
                })
                .collect()
        };
        let lines = |limit: usize| -> Vec<u8> {
            (0..)
                .flat_map(|i| format!("{i:05} nearby public file line, offline\n").into_bytes())
                .take(limit)
                .collect()
        };
        let jpeg = [vec![0xff, 0xd8, 0xff, 0xe0], noise(4092)].concat();
        let cases = [
            (
                "small-octet",
                "note.txt",
                "application/octet-stream",
                b"hello from nearby\n".to_vec(),
            ),
            ("entropy-jpeg-4096", "photo.jpg", "image/jpeg", jpeg),
            (
                "padded-compressible-700",
                "z.bin",
                "application/octet-stream",
                vec![b'z'; 700],
            ),
            (
                "text-6000",
                "notes.txt",
                "application/octet-stream",
                lines(6000),
            ),
            (
                "text-60000",
                "log.txt",
                "application/octet-stream",
                lines(60_000),
            ),
        ];
        let cases: Vec<_> = cases
            .into_iter()
            .map(|(label, name, mime, content)| {
                let file = FilePayload {
                    file_name: Some(name.into()),
                    mime_type: Some(mime.into()),
                    content,
                };
                let wire = encode_signed(&file, sender, timestamp, &key).unwrap();
                let parsed = FileWire::parse(&wire).unwrap();
                serde_json::json!({
                    "label": label,
                    "compressed": parsed.original_size.is_some(),
                    "decoded_hex": hex::encode(file.encode().unwrap()),
                    "signing_hex": hex::encode(parsed.signing_bytes()),
                    "wire_hex": hex::encode(&wire),
                })
            })
            .collect();
        serde_json::json!({
            "description": "chatt3r outbound signed v2 0x22 public files; synthetic content and public test key, not radio evidence",
            "generator": "cargo test --lib -- --ignored write_outbound_file_fixture",
            "seed_hex": hex::encode([0x42; 32]),
            "public_key_hex": hex::encode(key.verifying_key().to_bytes()),
            "cases": cases,
        })
    }

    #[test]
    fn outbound_file_fixture_matches_the_sender() {
        let committed: serde_json::Value =
            serde_json::from_str(include_str!("../../test-vectors/outbound-file-v2.json")).unwrap();
        assert_eq!(committed, outbound_vectors());
        let key = VerifyingKey::from_bytes(
            &hex::decode(committed["public_key_hex"].as_str().unwrap())
                .unwrap()
                .try_into()
                .unwrap(),
        )
        .unwrap();
        let compressed: Vec<bool> = committed["cases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|case| {
                let wire = hex::decode(case["wire_hex"].as_str().unwrap()).unwrap();
                let tlv = hex::decode(case["decoded_hex"].as_str().unwrap()).unwrap();
                assert_eq!(
                    ios_style_preimage(&wire, &tlv),
                    hex::decode(case["signing_hex"].as_str().unwrap()).unwrap()
                );
                let file = FileWire::parse(&wire)
                    .unwrap()
                    .decode_verified(&key)
                    .unwrap();
                assert_eq!(file.encode().unwrap(), tlv);
                case["compressed"].as_bool().unwrap()
            })
            .collect();
        assert_eq!(compressed, [false, false, true, true, true]);
    }

    #[test]
    #[ignore = "regenerates test-vectors/outbound-file-v2.json"]
    fn write_outbound_file_fixture() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/test-vectors/outbound-file-v2.json"
        );
        let text = serde_json::to_string_pretty(&outbound_vectors()).unwrap();
        std::fs::write(path, text + "\n").unwrap();
    }

    #[test]
    fn raw_deflate_must_finish_exactly_at_declared_size_and_input_end() {
        let data = vectors();
        let case = &data["cases"][1];
        let compressed = hex::decode(case["raw_deflate_hex"].as_str().unwrap()).unwrap();
        assert_eq!(inflate_exact(&compressed, 450).unwrap().len(), 450);
        assert!(inflate_exact(&compressed, 449).is_err());
        assert!(inflate_exact(&compressed, 451).is_err());
        assert!(inflate_exact(&compressed[..compressed.len() - 1], 450).is_err());
        let mut trailing = compressed.clone();
        trailing.push(0);
        assert!(inflate_exact(&trailing, 450).is_err());
        assert!(inflate_exact(&[0xff, 0xff, 0xff], 450).is_err());
        assert!(inflate_exact(&compressed, MAX_TLV_BYTES + 1).is_err());
    }

    #[test]
    fn fail_closed_on_bad_flags_lengths_and_unsigned_files() {
        let bytes = hex::decode(vectors()["cases"][0]["wire_hex"].as_str().unwrap()).unwrap();
        for end in 0..bytes.len() {
            assert!(FileWire::parse(&bytes[..end]).is_err());
        }
        for flag in [0, 1, 8, 0x12, 0x82] {
            let mut changed = bytes.clone();
            changed[11] = flag;
            assert!(FileWire::parse(&changed).is_err());
        }
        let mut bad = bytes.clone();
        bad[15] = 0xff;
        assert!(FileWire::parse(&bad).is_err());
        let mut bad = bytes.clone();
        bad.push(0);
        assert!(FileWire::parse(&bad).is_err());
        let mut bad = bytes;
        bad[11] |= 4;
        bad[HEADER..HEADER + 4].fill(0xff);
        assert!(FileWire::parse(&bad).is_err());
        for len in 0..5_u32 {
            let mut short = bad[..HEADER].to_vec();
            short[12..16].copy_from_slice(&len.to_be_bytes());
            short.extend(vec![0; len as usize + 64]);
            assert!(FileWire::parse(&short).is_err());
        }
        for len in 0..512 {
            let bytes: Vec<u8> = (0..len).map(|_| rand::random()).collect();
            let _ = FileWire::parse(&bytes);
        }
    }
}
