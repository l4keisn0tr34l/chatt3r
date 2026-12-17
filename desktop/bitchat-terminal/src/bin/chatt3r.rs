//! Minimal hardware interoperability harness, not a full BitChat client.
#[path = "../baseline/discovery.rs"]
mod discovery;
#[path = "../baseline/file_fragments.rs"]
mod file_fragments;
#[cfg(any(windows, test))]
#[path = "../baseline/host_policy.rs"]
mod host_policy;
#[cfg(target_os = "linux")]
#[path = "../baseline/linux_att.rs"]
mod linux_att;
#[path = "../baseline/protocol.rs"]
mod protocol;
#[path = "../baseline/ui.rs"]
mod ui;
#[cfg(windows)]
#[path = "../baseline/windows_gatt.rs"]
mod windows_gatt;

use bitchat_poc::{
    file_packet::{FilePayload, MAX_FILE_BYTES},
    file_store::IncomingFiles,
    file_wire::FileWire,
};
use btleplug::api::{
    BDAddr, Central, CentralEvent, CharPropFlags, Characteristic, Manager as _, Peripheral as _,
    ScanFilter, ValueNotification, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use discovery::{Evidence, FreshScan, ProbeOrder};
use ed25519_dalek::{SigningKey, VerifyingKey};
use futures::{stream::BoxStream, StreamExt};
use protocol::{
    Packet, Reassembler, ANNOUNCE, FILE_TRANSFER, FRAGMENT, LEAVE, MAX_TEXT_BYTES, MESSAGE,
};
use rand::rngs::OsRng;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::time::{sleep, timeout, Duration, Instant};
use uuid::Uuid;
use x25519_dalek::{PublicKey, StaticSecret};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const SERVICE: Uuid = Uuid::from_u128(0xF47B5E2D_4A9E_4C5A_9B3F_8E1D2C3A4B5C);
// Desktop-only discovery: stock BitChat scans the upstream service UUID,
// so it should not subscribe to the Windows test host. Packet format stays
// BitChat-compatible; this is transport separation, not authenticated pairing.
const DESKTOP_SERVICE: Uuid = Uuid::from_u128(0x88D5EC18_2621_4233_AD22_82702A601C97);
const CHARACTERISTIC: Uuid = Uuid::from_u128(0xA1B2C3D4_E5F6_4A5B_8C9D_0E1F2A3B4C5D);

struct Options {
    name: String,
    write_limit: Option<usize>,
    scan_only: bool,
    desktop_peer: bool,
    host: bool,
    stock_host: bool,
    scan_seconds: u64,
    direct_le: Option<BDAddr>,
    wait_for_peer: bool,
    debug: bool,
    receive_files: Option<PathBuf>,
}

fn options() -> Result<Option<Options>> {
    parse_options(std::env::args().skip(1))
}

fn parse_options(args: impl IntoIterator<Item = String>) -> Result<Option<Options>> {
    let mut options = Options {
        name: "chatt3r-linux".into(),
        write_limit: None,
        scan_only: false,
        desktop_peer: false,
        host: false,
        stock_host: false,
        scan_seconds: 30,
        direct_le: None,
        wait_for_peer: false,
        debug: false,
        receive_files: None,
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!(
                    "chatt3r — experimental BitChat BLE public-text baseline\n\
Usage: chatt3r --write-limit <bytes> [--name <nickname>] [--debug]\n\
       chatt3r --scan-only [--scan-seconds <seconds>]\n\
       chatt3r --desktop-peer --write-limit <bytes> [--scan-seconds <seconds>] (scan for desktop host)\n\
       chatt3r --host --write-limit <bytes> [--name <nickname>] (windows desktop gatt server)\n\
       chatt3r --host --stock-host --write-limit <bytes> (proven phone-off service fallback)\n\
       chatt3r --direct-le <phone-address> [--wait-for-peer] [--debug] (linux LE-only link)\n\
--write-limit: operator-provided characteristic value limit, NOT measured MTU (36..512).\n\
--scan-seconds: scan window length; Linux chat keeps scanning, --scan-only ends after one window.\n\
--receive-files <existing-dir>: opt-in small public files on the Linux phone link; saves .bin only and enables /send.\n\
Public text up to 16384 UTF-8 bytes (16 KiB; phone confirmed through 1024 bytes, larger text pending). No confidentiality, DMs or relaying.\n\
For phone mode keep stock BitChat open on iPhone in its public room; desktop mode needs Windows --host.\n\
Commands: /peers, /announce, /send <path> (public file up to 64 KiB, with --receive-files), /quit. Ctrl-C / Ctrl-D exit. Run without sudo first.\n\
Quiet by default; --debug shows BLE diagnostics. Nicknames are colored per peer.\n\
Arrow keys edit/recall input; incoming messages preserve your draft. Multiline paste stays one draft; Enter sends. NO_COLOR disables colors."
                );
                return Ok(None);
            }
            "--name" => options.name = args.next().ok_or("missing nickname")?,
            "--write-limit" => {
                options.write_limit = Some(args.next().ok_or("missing write limit")?.parse()?)
            }
            "--scan-seconds" => {
                options.scan_seconds = args.next().ok_or("missing scan duration")?.parse()?
            }
            "--scan-only" => options.scan_only = true,
            "--desktop-peer" => options.desktop_peer = true,
            "--host" => options.host = true,
            "--stock-host" => options.stock_host = true,
            "--direct-le" => {
                options.direct_le = Some(args.next().ok_or("missing LE phone address")?.parse()?)
            }
            "--wait-for-peer" => options.wait_for_peer = true,
            "--debug" | "-d" => options.debug = true,
            "--receive-files" => {
                options.receive_files = Some(args.next().ok_or("missing receive directory")?.into())
            }
            _ => return Err(format!("unknown argument: {arg}; use --help").into()),
        }
    }
    if options.name.is_empty() || options.name.len() > 24 {
        return Err("nickname must be 1..24 UTF-8 bytes".into());
    }
    if options.wait_for_peer && options.direct_le.is_none() {
        return Err("--wait-for-peer requires --direct-le <phone-address>".into());
    }
    if options.direct_le.is_some() && options.scan_only {
        return Err("--direct-le connects; it cannot be combined with --scan-only".into());
    }
    if options.receive_files.is_some()
        && (!cfg!(target_os = "linux") || options.host || options.desktop_peer || options.scan_only)
    {
        return Err("--receive-files currently requires a Linux phone client session (no --host, --desktop-peer or --scan-only)".into());
    }
    if options.stock_host && !options.host {
        return Err("--stock-host requires --host".into());
    }
    if options.desktop_peer
        && (options.host || options.direct_le.is_some() || options.wait_for_peer)
    {
        return Err("--desktop-peer scans; it cannot be combined with --host or direct LE".into());
    }
    if options.host && (options.scan_only || options.direct_le.is_some() || options.wait_for_peer) {
        return Err(
            "--host cannot be combined with scanning, --direct-le or --wait-for-peer".into(),
        );
    }
    if !(1..=300).contains(&options.scan_seconds) {
        return Err("scan seconds must be 1..300".into());
    }
    if !options.scan_only && !matches!(options.write_limit, Some(36..=512)) {
        return Err(
            "provide --write-limit <36..512>; btleplug cannot report a portable negotiated MTU"
                .into(),
        );
    }
    Ok(Some(options))
}

fn scanned_service(options: &Options) -> Uuid {
    if options.desktop_peer {
        DESKTOP_SERVICE
    } else {
        SERVICE
    }
}

#[cfg(any(windows, test))]
fn hosted_service(options: &Options) -> Uuid {
    if options.stock_host {
        SERVICE
    } else {
        DESKTOP_SERVICE
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Never let hostile nicknames/messages inject terminal control sequences.
fn display(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

/// Message whitespace is content; other terminal controls remain escaped.
fn display_message(text: &str) -> String {
    text.replace("\r\n", "\n")
        .chars()
        .flat_map(|c| {
            if c.is_control() && !matches!(c, '\n' | '\t') {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

async fn discover(
    adapter: &Adapter,
    events: &mut BoxStream<'_, CentralEvent>,
    scan: &mut FreshScan<btleplug::platform::PeripheralId>,
    service: Uuid,
    scan_only: bool,
    output: &ui::Output,
    probe_order: &ProbeOrder<btleplug::platform::PeripheralId>,
) -> Result<Option<DiscoveryCandidate>> {
    let mut first_match = None;
    let mut diagnostic_at = Instant::now();
    loop {
        // The adapter can enumerate cached profiles without hearing the phone.
        // Only a new device or a radio update *during this scan* makes it eligible.
        if let Some(event) = scan_event(events).await? {
            match event {
                CentralEvent::DeviceDiscovered(id) => scan.observe(id, Evidence::DeviceDiscovered),
                CentralEvent::ServicesAdvertisement { id, services } => scan.observe(
                    id,
                    if services.contains(&service) {
                        Evidence::MatchingService
                    } else {
                        Evidence::RadioUpdate
                    },
                ),
                CentralEvent::DeviceUpdated(id)
                | CentralEvent::ServiceDataAdvertisement { id, .. }
                | CentralEvent::ManufacturerDataAdvertisement { id, .. } => {
                    scan.observe(id, Evidence::RadioUpdate);
                }
                _ => {}
            }
        }
        let mut candidates = Vec::new();
        let mut cached_uuid_matches = 0;
        for peripheral in adapter.peripherals().await? {
            if let Some(properties) = peripheral.properties().await? {
                let has_service = properties.services.contains(&service);
                cached_uuid_matches += usize::from(has_service);
                let advertised_rank = scan.rank(&peripheral.id(), has_service);
                let probe_address = if advertised_rank.is_none()
                    && cfg!(target_os = "linux")
                    && service == SERVICE
                    && !scan_only
                {
                    properties
                        .address_type
                        .map(|kind| (properties.address, kind))
                } else {
                    None
                };
                let rank = advertised_rank
                    .or_else(|| probe_address.and_then(|_| scan.probe_rank(&peripheral.id())));
                if let Some(rank) = rank {
                    if scan.report_once(peripheral.id()) && (scan_only || output.debug) {
                        output.line(&format!(
                            "[scan] {} candidate; name={}",
                            if probe_address.is_some() {
                                "fresh unverified LE"
                            } else if service == DESKTOP_SERVICE {
                                "live chatt3r desktop"
                            } else {
                                "live BitChat"
                            },
                            display(properties.local_name.as_deref().unwrap_or("(unnamed)"))
                        ))?;
                    }
                    let priority = if probe_address.is_some() {
                        probe_order.priority(&peripheral.id())
                    } else {
                        0
                    };
                    candidates.push((
                        u8::from(probe_address.is_some()),
                        priority,
                        rank,
                        DiscoveryCandidate {
                            peripheral,
                            probe_address,
                        },
                    ));
                }
            }
        }
        if output.debug && diagnostic_at.elapsed() >= Duration::from_secs(5) {
            let (observed, matching_advertisements) = scan.counts();
            output.diagnostic(&format!("[scan-state] observed={observed} matching_advertisements={matching_advertisements} cached_uuid_matches={cached_uuid_matches} eligible={}", candidates.len()))?;
            diagnostic_at = Instant::now();
        }
        if !scan_only {
            candidates.sort_by_key(|(probe, priority, rank, _)| (*probe, *priority, *rank));
            if candidates.is_empty() {
                first_match = None;
            } else {
                // Collect a short burst of updates so a cached/system profile
                // cannot win just because its event arrived first.
                let since = first_match.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_millis(750) {
                    return Ok(candidates
                        .into_iter()
                        .next()
                        .map(|(_, _, _, candidate)| candidate));
                }
            }
        }
    }
}

async fn scan_event(events: &mut BoxStream<'_, CentralEvent>) -> Result<Option<CentralEvent>> {
    match timeout(Duration::from_millis(500), events.next()).await {
        Ok(Some(event)) => Ok(Some(event)),
        Ok(None) => Err("BLE discovery event stream ended; check the adapter".into()),
        Err(_) => Ok(None),
    }
}

enum LinkWriter<'a> {
    BlueZ(&'a Peripheral, &'a Characteristic),
    #[cfg(target_os = "linux")]
    Direct(std::sync::Arc<linux_att::DirectAtt>),
    #[cfg(windows)]
    WindowsHost(std::sync::Arc<windows_gatt::GattHost>),
    #[cfg(test)]
    Test(&'a TestLink),
}

#[cfg(test)]
struct TestLink {
    writes: std::cell::RefCell<Vec<Vec<u8>>>,
    fail_after: usize,
}

impl LinkWriter<'_> {
    async fn connected(&self) -> Result<bool> {
        match self {
            LinkWriter::BlueZ(peripheral, _) => Ok(peripheral.is_connected().await?),
            #[cfg(target_os = "linux")]
            LinkWriter::Direct(link) => Ok(link.is_connected()),
            #[cfg(windows)]
            LinkWriter::WindowsHost(host) => host.connected(),
            #[cfg(test)]
            LinkWriter::Test(_) => Ok(true),
        }
    }
    fn write_limit(&self, configured: usize) -> Result<usize> {
        match self {
            LinkWriter::BlueZ(_, _) => Ok(configured),
            #[cfg(target_os = "linux")]
            LinkWriter::Direct(link) => Ok(configured.min(link.max_value())),
            #[cfg(windows)]
            LinkWriter::WindowsHost(host) => Ok(configured.min(host.max_value()?)),
            #[cfg(test)]
            LinkWriter::Test(_) => Ok(configured),
        }
    }
    /// Outgoing files reuse the fragment layout stock iOS itself emitted on
    /// this hardware (504-byte values), only on a link negotiated for it.
    fn file_limit(&self) -> Option<usize> {
        let value_limit = match self {
            // btleplug cannot report the negotiated MTU; the Windows host is
            // desktop-only and has no file path yet.
            LinkWriter::BlueZ(_, _) => 0,
            #[cfg(target_os = "linux")]
            LinkWriter::Direct(link) => link.max_value(),
            #[cfg(windows)]
            LinkWriter::WindowsHost(_) => 0,
            #[cfg(test)]
            LinkWriter::Test(_) => FILE_WRITE_LIMIT,
        };
        (value_limit >= FILE_WRITE_LIMIT).then_some(FILE_WRITE_LIMIT)
    }
    fn wait_for_announcement(&self) -> bool {
        #[cfg(windows)]
        {
            matches!(self, LinkWriter::WindowsHost(_))
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
    async fn write(&self, frame: &[u8]) -> Result<()> {
        match self {
            LinkWriter::BlueZ(peripheral, characteristic) => {
                let write_type = if characteristic.properties.contains(CharPropFlags::WRITE) {
                    WriteType::WithResponse
                } else {
                    WriteType::WithoutResponse
                };
                peripheral.write(characteristic, frame, write_type).await?;
            }
            #[cfg(target_os = "linux")]
            LinkWriter::Direct(link) => link.write(frame).await?,
            #[cfg(windows)]
            LinkWriter::WindowsHost(host) => host.write(frame).await?,
            #[cfg(test)]
            LinkWriter::Test(link) => {
                let mut writes = link.writes.borrow_mut();
                if writes.len() == link.fail_after {
                    return Err(std::io::Error::other("simulated ATT write rejection").into());
                }
                writes.push(frame.to_vec());
            }
        }
        Ok(())
    }
}

/// Only transport failures enter the known-phone recovery loop. Local UI,
/// configuration and protocol errors remain fatal rather than retrying forever.
#[derive(Debug)]
struct LinkFailure(String);

impl std::fmt::Display for LinkFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for LinkFailure {}

fn link_failure(details: impl Into<String>) -> Box<dyn Error> {
    Box::new(LinkFailure(details.into()))
}

fn write_error_message(details: &str) -> String {
    if details.contains("WriteValue")
        && (details.contains("doesn't exist") || details.contains("UnknownObject"))
    {
        format!("BLE GATT characteristic disappeared; the peer may have exited. restart to reconnect; no message was replayed. original error: {details}")
    } else {
        format!("BLE write failed: {details}; check link and --write-limit (not measured MTU)")
    }
}

async fn send(
    writer: &LinkWriter<'_>,
    packet: &Packet,
    limit: usize,
    output: &ui::Output,
) -> Result<()> {
    let frames = protocol::frames(packet, limit)?;
    let payload_bytes = if packet.kind == MESSAGE && packet.is_compressed() {
        bitchat_poc::text_payload::original_size(&packet.payload, packet.version)?
    } else {
        packet.payload.len()
    };
    output.diagnostic(&format!(
        "[tx] type=0x{:02x} payload_bytes={payload_bytes} wire_payload_bytes={} compressed={} frames={} configured_limit={limit}",
        packet.kind,
        packet.payload.len(),
        packet.is_compressed(),
        frames.len()
    ))?;
    send_frames(writer, frames, packet.kind == MESSAGE, output).await
}

/// Submit frames in order and stop at the first failure. A later frame is
/// never written after an earlier one fails, and nothing is retried.
async fn send_frames(
    writer: &LinkWriter<'_>,
    frames: Vec<Vec<u8>>,
    report: bool,
    output: &ui::Output,
) -> Result<()> {
    let total = frames.len();
    let started = Instant::now();
    for (index, frame) in frames.into_iter().enumerate() {
        timeout(Duration::from_secs(10), writer.write(&frame))
            .await
            .map_err(|_| link_failure("BLE write timed out; delivery is unknown"))?
            .map_err(|e| link_failure(write_error_message(&e.to_string())))?;
        sleep(Duration::from_millis(20)).await;
        if report && (index + 1).is_multiple_of(32) && index + 1 < total {
            output.diagnostic(&format!(
                "[tx-progress] frames_submitted={}/{total} elapsed_ms={}",
                index + 1,
                started.elapsed().as_millis()
            ))?;
        }
    }
    if report {
        output.diagnostic(&format!(
            "[tx-complete] frames_submitted={total}/{total} elapsed_ms={} delivery=unconfirmed",
            started.elapsed().as_millis()
        ))?;
    }
    Ok(()) // GATT success is not a remote message delivery acknowledgement.
}

/// Stock iOS public-file fragment value: 469-byte chunk + 13-byte fragment
/// prefix + 22-byte v1 header, as observed from the phone on radio.
const FILE_WRITE_LIMIT: usize = 504;

/// A local file chosen by `/send`, before signing. Only the basename goes on
/// the wire: the TLV is broadcast in plaintext to every nearby peer.
fn load_outgoing_file(argument: &str) -> std::result::Result<FilePayload, String> {
    let argument = argument.trim();
    let unquoted = ['"', '\'']
        .into_iter()
        .find_map(|q| {
            argument
                .strip_prefix(q)
                .and_then(|rest| rest.strip_suffix(q))
        })
        .unwrap_or(argument);
    if unquoted.is_empty() {
        return Err("usage: /send <path-to-file>".into());
    }
    let path = match unquoted.strip_prefix("~/") {
        Some(rest) => dirs::home_dir()
            .ok_or("cannot resolve ~ without a home directory")?
            .join(rest),
        None => PathBuf::from(unquoted),
    };
    let describe =
        |e: std::io::Error| format!("cannot read {}: {e}", display(&path.to_string_lossy()));
    let meta = std::fs::metadata(&path).map_err(describe)?;
    if !meta.is_file() {
        return Err(format!(
            "{} is not a regular file",
            display(&path.to_string_lossy())
        ));
    }
    if meta.len() == 0 || meta.len() > MAX_FILE_BYTES as u64 {
        return Err(format!(
            "files must be 1..{MAX_FILE_BYTES} bytes; {} is {} bytes",
            display(&path.to_string_lossy()),
            meta.len()
        ));
    }
    let mut content = Vec::with_capacity(meta.len() as usize);
    use std::io::Read;
    std::fs::File::open(&path)
        .and_then(|file| {
            file.take(MAX_FILE_BYTES as u64 + 1)
                .read_to_end(&mut content)
        })
        .map_err(describe)?;
    if content.is_empty() || content.len() > MAX_FILE_BYTES {
        return Err("file changed size while reading; not sent".into());
    }
    Ok(FilePayload {
        file_name: outgoing_name(&path),
        mime_type: Some(sniff_mime(&content).into()),
        content,
    })
}

fn outgoing_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy();
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    let mut end = name.len().min(255);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    (end > 0).then(|| name[..end].to_owned())
}

/// MIME from content, never from the extension: stock iOS rejects a type
/// whose magic bytes disagree, and treats anything else as a generic file.
fn sniff_mime(content: &[u8]) -> &'static str {
    if content.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg"
    } else if content.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if content.starts_with(b"GIF87a") || content.starts_with(b"GIF89a") {
        "image/gif"
    } else if content.len() >= 12 && content.starts_with(b"RIFF") && &content[8..12] == b"WEBP" {
        "image/webp"
    } else if content.starts_with(b"%PDF-") {
        "application/pdf"
    } else {
        "application/octet-stream"
    }
}

/// Sign and fragment a public file for the current link. Errors here are
/// local (nothing was written); transport errors come from `send_frames`.
fn file_frames(
    file: &FilePayload,
    local: [u8; 8],
    signing: &SigningKey,
    limit: usize,
) -> std::result::Result<(Vec<Vec<u8>>, usize, bool), &'static str> {
    let timestamp = now_ms();
    let wire = bitchat_poc::file_wire::encode_signed(file, local, timestamp, signing)?;
    let compressed = wire[11] & 0x04 != 0;
    let mut outer = Packet::new(FILE_TRANSFER, local, timestamp, Vec::new());
    outer.version = 2;
    let frames = protocol::fragment_encoded(&wire, &outer, limit, 256)?;
    Ok((frames, wire.len(), compressed))
}

struct Receiver {
    local: [u8; 8],
    assembler: Reassembler,
    file_fragments: file_fragments::FileFragments,
    incoming_files: Option<IncomingFiles>,
    peers: HashMap<[u8; 8], (String, VerifyingKey)>,
    seen: HashSet<[u8; 32]>,
    order: VecDeque<[u8; 32]>,
}

impl Receiver {
    fn new(local: [u8; 8]) -> Self {
        Self {
            local,
            assembler: Reassembler::default(),
            file_fragments: file_fragments::FileFragments::default(),
            incoming_files: None,
            peers: HashMap::new(),
            seen: HashSet::new(),
            order: VecDeque::new(),
        }
    }

    fn begin_session(&mut self, local: [u8; 8]) {
        self.local = local;
        self.peers.clear();
        self.assembler = Reassembler::default();
        self.file_fragments = file_fragments::FileFragments::default();
        // Keep decoded-message deduplication and the file store's per-run quota.
        // Never carry partial assemblies or announced keys across BLE links.
    }

    fn receive(&mut self, bytes: &[u8], output: &ui::Output) -> Result<()> {
        if self.incoming_files.is_some() && bytes.len() >= 2 {
            if bytes[1] == 0x22 {
                return self.receive_file(bytes, None, output);
            }
            if bytes[1] == FRAGMENT {
                if let Some(fragment) = file_fragments::decode_file_candidate(bytes)? {
                    if let Some(complete) = self.file_fragments.accept(&fragment)? {
                        return self.receive_file(
                            &complete,
                            Some((fragment.sender, fragment.timestamp)),
                            output,
                        );
                    }
                    return Ok(());
                }
            }
        }
        // Text-only without opt-in; other media/Noise/sync is ignored.
        if bytes.len() >= 2 && !matches!(bytes[1], ANNOUNCE | MESSAGE | LEAVE | FRAGMENT) {
            return Ok(());
        }
        let Some(packet) = self.assembler.accept(Packet::decode(bytes)?)? else {
            return Ok(());
        };
        if packet.sender == self.local || !packet.is_broadcast() {
            return Ok(());
        }
        if now_ms().abs_diff(packet.timestamp) > 300_000 {
            return Err("stale/future packet (>5 minutes); check clocks".into());
        }
        if packet.kind == ANNOUNCE {
            let (name, key) = protocol::decode_announcement(&packet)?;
            if let Some((_, previous)) = self.peers.get(&packet.sender) {
                if previous != &key {
                    return Err("refusing signing-key change for known peer".into());
                }
            } else if self.peers.len() >= 128 {
                return Err("peer limit reached".into());
            }
            if self.peers.get(&packet.sender).map(|(n, _)| n) != Some(&name) {
                output.line(&format!("{} is nearby", output.peer(&name, &packet.sender)))?;
                output.diagnostic(&format!(
                    "[peer] {} ({}) — signed announcement, not Noise-authenticated",
                    display(&name),
                    hex::encode(packet.sender)
                ))?;
            }
            self.peers.insert(packet.sender, (name, key));
            return Ok(());
        }
        let (name, key) = self
            .peers
            .get(&packet.sender)
            .ok_or("unknown signing key; wait for peer announcement")?;
        let payload = packet.verified_payload(key)?;
        let text = if packet.kind == MESSAGE {
            Some(std::str::from_utf8(&payload)?)
        } else {
            None
        };
        let mut digest = Sha256::new();
        digest.update(packet.sender);
        digest.update(packet.timestamp.to_be_bytes());
        digest.update([packet.kind]);
        digest.update(&payload);
        let digest: [u8; 32] = digest.finalize().into();
        if !self.seen.insert(digest) {
            return Ok(());
        }
        self.order.push_back(digest);
        if self.order.len() > 1024 {
            self.seen.remove(&self.order.pop_front().unwrap());
        }
        match packet.kind {
            MESSAGE => {
                if output.debug {
                    let comparison = match packet.text_reencoding_matches(&payload) {
                        Ok(true) => "true",
                        Ok(false) => "false",
                        Err(_) => "unavailable",
                    };
                    output.diagnostic(&format!(
                        "[rx-text] payload_bytes={} wire_payload_bytes={} compressed={} local_reencode_matches={comparison}",
                        payload.len(), packet.payload.len(), packet.is_compressed()
                    ))?;
                }
                output.line(&output.message(name, &packet.sender, text.unwrap()))?;
            }
            LEAVE => {
                output.line(&format!("{} left", output.peer(name, &packet.sender)))?;
                self.peers.remove(&packet.sender);
            }
            _ => {}
        }
        Ok(())
    }

    fn receive_file(
        &mut self,
        raw: &[u8],
        fragment: Option<([u8; 8], u64)>,
        output: &ui::Output,
    ) -> Result<()> {
        let outer = FileWire::parse(raw)?;
        if fragment.is_some_and(|(sender, timestamp)| {
            outer.sender != sender || outer.timestamp != timestamp
        }) {
            return Err("file fragments disagree with signed outer identity".into());
        }
        if outer.sender == self.local || now_ms().abs_diff(outer.timestamp) > 300_000 {
            return Err("file sender or timestamp rejected".into());
        }
        let (name, key) = self
            .peers
            .get(&outer.sender)
            .ok_or("file requires a previously verified peer announcement")?;
        // A valid signature over the received bytes does not establish that
        // Apple would produce identical compressed bytes when re-encoding.
        let file = outer.decode_verified(key)?;
        let digest: [u8; 32] = Sha256::digest(raw).into();
        if self.seen.contains(&digest) {
            return Ok(());
        }
        let (path, hash) = self
            .incoming_files
            .as_mut()
            .ok_or("file receiving disabled")?
            .save(&file)?;
        self.seen.insert(digest);
        self.order.push_back(digest);
        if self.order.len() > 1024 {
            self.seen.remove(&self.order.pop_front().unwrap());
        }
        output.line(&format!(
            "{} sent {} bytes; saved quarantined .bin: {} (sha256 {})",
            output.peer(name, &outer.sender),
            file.content.len(),
            display(&path.to_string_lossy()),
            hex::encode(hash)
        ))?;
        Ok(())
    }
}

fn transient_connect_error(error: &btleplug::Error) -> bool {
    matches!(
        error,
        btleplug::Error::TimedOut(_) | btleplug::Error::NotConnected
    ) || error.to_string().contains("org.bluez.Error.InProgress")
        || error.to_string().contains("br-connection-busy")
}

type ReadyLink = (Characteristic, BoxStream<'static, ValueNotification>);

struct DiscoveryCandidate {
    peripheral: Peripheral,
    probe_address: Option<(BDAddr, btleplug::api::AddressType)>,
}

enum ClientLink {
    BlueZ(ReadyLink),
    #[cfg(target_os = "linux")]
    Direct(std::sync::Arc<linux_att::DirectAtt>),
}

struct ScanSession {
    selected: Option<Peripheral>,
    scanning: bool,
    probe_order: ProbeOrder<btleplug::platform::PeripheralId>,
}

#[derive(Debug)]
struct StartupError {
    stage: &'static str,
    cause: Box<dyn Error>,
    retryable: bool,
    missing_service: bool,
}

impl std::fmt::Display for StartupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.stage, self.cause)
    }
}

impl Error for StartupError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

impl StartupError {
    fn fatal_output(cause: std::io::Error) -> Self {
        Self {
            stage: "terminal output",
            cause: cause.into(),
            retryable: false,
            missing_service: false,
        }
    }

    fn service_not_ready(desktop_peer: bool) -> Self {
        Self {
            stage: "GATT discovery",
            cause: if desktop_peer {
                "desktop GATT characteristic unavailable; keep the Windows host running (discovery can match cached UUIDs)"
            } else {
                "BitChat characteristic unavailable; keep the iPhone app open (discovery can match cached UUIDs)"
            }.into(),
            retryable: true,
            missing_service: true,
        }
    }

    fn fatal(stage: &'static str, cause: &'static str) -> Self {
        Self {
            stage,
            cause: cause.into(),
            retryable: false,
            missing_service: false,
        }
    }
}

async fn startup_stage<T>(
    stage: &'static str,
    limit: Duration,
    operation: impl Future<Output = btleplug::Result<T>>,
) -> std::result::Result<T, StartupError> {
    let result = match timeout(limit, operation).await {
        Ok(result) => result,
        Err(_) => Err(btleplug::Error::TimedOut(limit)),
    };
    result.map_err(|cause| StartupError {
        stage,
        retryable: transient_connect_error(&cause),
        missing_service: false,
        cause: cause.into(),
    })
}

async fn prepare_link(
    peripheral: &Peripheral,
    service: Uuid,
    output: &ui::Output,
) -> std::result::Result<ReadyLink, StartupError> {
    startup_stage("connection", Duration::from_secs(20), peripheral.connect()).await?;
    output
        .diagnostic("[ble] connection established; discovering GATT services")
        .map_err(StartupError::fatal_output)?;
    startup_stage(
        "GATT discovery",
        Duration::from_secs(15),
        peripheral.discover_services(),
    )
    .await?;
    let characteristics = peripheral.characteristics();
    if output.debug {
        output
            .diagnostic(&format!(
                "[ble] GATT discovery complete; {} characteristics",
                characteristics.len()
            ))
            .map_err(StartupError::fatal_output)?;
    }
    let characteristic = characteristics
        .iter()
        .find(|c| c.uuid == CHARACTERISTIC && c.service_uuid == service)
        .ok_or_else(|| StartupError::service_not_ready(service == DESKTOP_SERVICE))?
        .clone();
    if !characteristic.properties.contains(CharPropFlags::NOTIFY)
        || !characteristic
            .properties
            .intersects(CharPropFlags::WRITE | CharPropFlags::WRITE_WITHOUT_RESPONSE)
    {
        return Err(StartupError::fatal(
            "GATT discovery",
            "characteristic lacks notify/write properties",
        ));
    }
    let notifications = startup_stage(
        "notification stream",
        Duration::from_secs(5),
        peripheral.notifications(),
    )
    .await?;
    if output.debug {
        output
            .diagnostic(&format!(
                "[ble] subscribing to BitChat notifications; properties={:?}",
                characteristic.properties
            ))
            .map_err(StartupError::fatal_output)?;
    }
    startup_stage(
        "notification subscription",
        Duration::from_secs(10),
        peripheral.subscribe(&characteristic),
    )
    .await?;
    output
        .diagnostic(&format!(
            "[ble] connected and subscribed; characteristic={CHARACTERISTIC}"
        ))
        .map_err(StartupError::fatal_output)?;
    Ok((characteristic, notifications))
}

/// Retry setup only. Once chat starts, never replay a possibly delivered message.
async fn retry_startup<T, P, D>(
    output: &ui::Output,
    pause: Duration,
    mut prepare: impl FnMut() -> P,
    mut disconnect: impl FnMut() -> D,
) -> Result<T>
where
    P: Future<Output = std::result::Result<T, StartupError>>,
    D: Future<Output = ()>,
{
    for attempt in 1..=3 {
        output.diagnostic(&format!("[ble] setting up link (attempt {attempt}/3)"))?;
        match prepare().await {
            Ok(link) => return Ok(link),
            Err(error) => {
                output.line(&format!("[ble] startup attempt {attempt} failed: {error}"))?;
                if error.missing_service || !error.retryable || attempt == 3 {
                    return Err(error.into());
                }
                // Dropping a timed-out D-Bus future doesn't cancel BlueZ. Reset
                // only this peer's pending link, not the adapter or its pairing.
                disconnect().await;
                output.line(&format!(
                    "[ble] retrying this peer in {}s; keep BitChat open and the iPhone unlocked",
                    pause.as_secs()
                ))?;
                sleep(pause).await;
            }
        }
    }
    unreachable!()
}

async fn connect_with_retry(
    peripheral: &Peripheral,
    service: Uuid,
    output: &ui::Output,
) -> Result<ReadyLink> {
    retry_startup(
        output,
        Duration::from_secs(2),
        || prepare_link(peripheral, service, output),
        || async {
            let _ = timeout(Duration::from_secs(5), peripheral.disconnect()).await;
        },
    )
    .await
}

fn recoverable_scan_setup(error: &(dyn Error + 'static)) -> bool {
    error.downcast_ref::<StartupError>().is_some_and(|error| {
        error.retryable
            || error.missing_service
            || matches!(
                error.cause.downcast_ref::<btleplug::Error>(),
                Some(btleplug::Error::DeviceNotFound)
            )
            || (error.stage == "connection"
                && error.cause.to_string().contains("br-connection-canceled"))
    })
}

fn resume_client_scan(persistent: bool, result: &Result<()>) -> bool {
    persistent
        && result.as_ref().err().is_some_and(|error| {
            error.is::<LinkFailure>() || recoverable_scan_setup(error.as_ref())
        })
}

async fn scan_ready_peer(
    adapter: &Adapter,
    options: &Options,
    output: &ui::Output,
    state: &mut ScanSession,
    persistent: bool,
) -> Result<Option<ClientLink>> {
    let service = scanned_service(options);
    // New subscription and evidence each window: old cache/rejections must
    // neither manufacture a live peer nor permanently exclude a returning one.
    let mut events = adapter.events().await?;
    let initial = adapter.peripherals().await?.into_iter().map(|p| p.id());
    let mut scan = FreshScan::new(initial);
    let filter = ScanFilter {
        services: vec![service],
    };
    state.scanning = true;
    adapter.start_scan(filter.clone()).await?;
    let deadline = Instant::now() + Duration::from_secs(options.scan_seconds);
    if options.debug || options.scan_only {
        output.line(&format!(
            "[scan] service={service}; window={}s; no pairing required",
            options.scan_seconds
        ))?;
    } else {
        output.line(&format!(
            "Looking for nearby {} peers…{}",
            if options.desktop_peer {
                "chatt3r desktop"
            } else {
                "BitChat"
            },
            if persistent {
                " /peers · /announce · /quit"
            } else {
                ""
            }
        ))?;
    }
    let mut last_error = None;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let found = timeout(
            remaining,
            discover(
                adapter,
                &mut events,
                &mut scan,
                service,
                options.scan_only,
                output,
                &state.probe_order,
            ),
        )
        .await;
        let candidate = match found {
            Ok(Ok(Some(candidate))) => candidate,
            Ok(Ok(None)) | Err(_) => break,
            Ok(Err(error)) => return Err(error),
        };
        let peripheral = candidate.peripheral;
        if candidate.probe_address.is_none() {
            state.selected = Some(peripheral.clone());
        }
        state.probe_order.record(peripheral.id());
        adapter.stop_scan().await?;
        state.scanning = false;
        #[cfg(target_os = "linux")]
        if let Some((address, address_type)) = candidate.probe_address {
            output.diagnostic("[probe] verifying BitChat over direct LE; 5s deadline; no chat frames before GATT verification")?;
            let address_type = match address_type {
                btleplug::api::AddressType::Public => linux_att::AddressType::Public,
                btleplug::api::AddressType::Random => linux_att::AddressType::Random,
            };
            let probe = timeout(
                Duration::from_secs(5),
                linux_att::DirectAtt::connect_discovered(
                    address.into_inner(),
                    address_type,
                    service,
                    CHARACTERISTIC,
                    if options.receive_files.is_some() {
                        linux_att::FILE_ATT_MTU
                    } else {
                        linux_att::TEXT_ATT_MTU
                    },
                ),
            )
            .await;
            match probe {
                Ok(Ok(link)) => {
                    output.diagnostic("[probe] BitChat GATT verified; using direct LE without BlueZ profile auto-connect")?;
                    return Ok(Some(ClientLink::Direct(link)));
                }
                Ok(Err(error)) if linux_att::fatal_probe_error(&error) => return Err(error.into()),
                Ok(Err(error)) => {
                    output.diagnostic(&format!("[probe] candidate rejected: {error}"))?
                }
                Err(_) => output
                    .diagnostic("[probe] candidate timed out; trying another fresh candidate")?,
            }
            scan.reject(peripheral.id());
            if Instant::now() >= deadline {
                break;
            }
            state.scanning = true;
            adapter.start_scan(filter.clone()).await?;
            continue;
        }
        match connect_with_retry(&peripheral, service, output).await {
            Ok(link) => return Ok(Some(ClientLink::BlueZ(link))),
            Err(error)
                if error
                    .downcast_ref::<StartupError>()
                    .is_some_and(|e| e.missing_service)
                    || (persistent && recoverable_scan_setup(error.as_ref())) =>
            {
                scan.reject(peripheral.id());
                output.line("[scan] candidate not ready; looking for another live peer")?;
                last_error = Some(error);
                let _ = timeout(Duration::from_secs(5), peripheral.disconnect()).await;
                state.selected = None;
                if Instant::now() >= deadline {
                    break;
                }
                state.scanning = true;
                adapter.start_scan(filter.clone()).await?;
            }
            Err(error) => return Err(error),
        }
    }
    match last_error {
        Some(error) => Err(error),
        None => Ok(None),
    }
}

const UNSUPPORTED_COMMAND: &str = "Unsupported command; use /peers, /announce, /send <path>, /quit";

/// `/send <path>` on one line. Multiline paste always stays chat text.
fn file_command(line: &str) -> Option<&str> {
    if line.contains('\n') {
        return None;
    }
    let rest = line.strip_prefix("/send")?;
    (rest.is_empty() || rest.starts_with(' ')).then_some(rest)
}

// A peripheral has no reason to notify on a link until the central has sent
// a validated peer announcement. The established phone-client path stays eager.
fn can_announce(wait_for_peer: bool, known_peers: usize) -> bool {
    !wait_for_peer || known_peers > 0
}

/// The terminal belongs to the application, not to a particular BLE link.
struct Room {
    input: ui::Input,
    output: ui::Output,
    announce_requested: bool,
}

impl Room {
    fn open(debug: bool) -> Result<Self> {
        let (input, output) = ui::open(debug)?;
        Ok(Self {
            input,
            output,
            announce_requested: false,
        })
    }

    fn show_peers(&self, receiver: &Receiver) -> Result<()> {
        self.output
            .line(&format!("{} nearby peers", receiver.peers.len()))?;
        for (id, (name, _)) in &receiver.peers {
            let label = self.output.peer(name, id);
            self.output.line(&if self.output.debug {
                format!("  {label} ({})", hex::encode(id))
            } else {
                format!("  {label}")
            })?;
        }
        Ok(())
    }

    /// Poll input while a connect, backoff or write is pending. Submitted text
    /// is rejected here; it is never queued or replayed when the link returns.
    async fn operation<F: Future>(
        &mut self,
        future: F,
        receiver: &Receiver,
        link_available: bool,
    ) -> Result<Option<F::Output>> {
        tokio::pin!(future);
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => return Ok(None),
                result = &mut future => return Ok(Some(result)),
                line = self.input.next_line() => {
                    let Some(line) = line? else { return Ok(None); };
                    match line.as_str() {
                        "/quit" => return Ok(None),
                        "/peers" => self.show_peers(receiver)?,
                        "/announce" if link_available => {
                            self.announce_requested = true;
                            self.output.line("Will announce after the current BLE write finishes.")?;
                        }
                        "/announce" => self.output.line("Waiting for a connection; nothing announced.")?,
                        "" => {},
                        _ if file_command(&line).is_some() => self.output.line(if link_available {
                            "BLE write in progress; file was not sent or queued."
                        } else { "Waiting for a connection; file was not sent or queued." })?,
                        _ if line.starts_with('/') => self.output.line(UNSUPPORTED_COMMAND)?,
                        _ => self.output.line(if link_available {
                            "BLE write in progress; message was not sent or queued."
                        } else { "Waiting for a connection; message was not sent or queued." })?,
                    }
                }
            }
        }
    }

    async fn write<F: Future<Output = Result<()>>>(
        &mut self,
        future: F,
        receiver: &Receiver,
        persistent: bool,
    ) -> Result<bool> {
        if !persistent {
            future.await?;
            return Ok(true);
        }
        Ok(self
            .operation(future, receiver, true)
            .await?
            .transpose()?
            .is_some())
    }
}

async fn chat(
    writer: LinkWriter<'_>,
    notifications: BoxStream<'static, ValueNotification>,
    options: &Options,
    receiver: &mut Receiver,
) -> Result<()> {
    // Existing BlueZ/Windows sessions still open their terminal after setup.
    let mut room = Room::open(options.debug)?;
    chat_session(writer, notifications, options, receiver, &mut room, false).await
}

async fn chat_session(
    writer: LinkWriter<'_>,
    mut notifications: BoxStream<'static, ValueNotification>,
    options: &Options,
    receiver: &mut Receiver,
    room: &mut Room,
    persistent: bool,
) -> Result<()> {
    let output = room.output.clone();
    let secret = StaticSecret::random_from_rng(OsRng);
    let noise_public = PublicKey::from(&secret).to_bytes();
    let local = protocol::peer_id(&noise_public);
    let signing = SigningKey::generate(&mut OsRng);
    let announce_payload =
        protocol::announcement(&options.name, &noise_public, &signing.verifying_key())?;
    let wait_for_announcement = writer.wait_for_announcement();
    let configured_limit = options.write_limit.unwrap();
    // A Windows subscriber can appear before its ATT MTU settles. Do not
    // query/cap notifications or transmit on that session until an inbound
    // signed announcement proves the central can actually exchange frames.
    let mut limit = if wait_for_announcement {
        configured_limit
    } else {
        writer.write_limit(configured_limit)?
    };
    if options.debug {
        output.line(&format!(
            "[identity] {} ({}) — ephemeral for this connection",
            display(&options.name),
            hex::encode(local)
        ))?;
        match &writer {
            LinkWriter::BlueZ(_, _) => {
                output.line(&format!("[ble] configured frame limit={limit} bytes; negotiated MTU unknown"))?
            }
            #[cfg(windows)]
            LinkWriter::WindowsHost(_) => {
                output.line(&format!("[ble] configured notification limit={limit} bytes; checking session ATT MTU after inbound announcement"))?
            }
            #[cfg(target_os = "linux")]
            LinkWriter::Direct(link) => output.line(&format!(
                "[ble] configured write limit={limit} bytes; negotiated ATT MTU={} bytes",
                link.max_value() + 3
            ))?,
            #[cfg(test)]
            LinkWriter::Test(_) => {}
        }
    }
    output.line(&format!(
        "Connected as {}. Public chat — not encrypted; max {MAX_TEXT_BYTES} UTF-8 bytes.",
        display(&options.name)
    ))?;
    receiver.begin_session(local);
    if let Some(directory) = &options.receive_files {
        output.line(&format!("Public files enabled: incoming signed files saved as .bin in {} (no auto-open); /send <path> shares a file with everyone nearby", display(&directory.to_string_lossy())))?;
    }
    let mut initial_announce = Packet::new(ANNOUNCE, local, now_ms(), announce_payload.clone());
    initial_announce.sign(&signing)?;
    let mut initial_sent = false;
    if can_announce(wait_for_announcement, receiver.peers.len()) {
        if !room
            .write(
                send(&writer, &initial_announce, limit, &output),
                receiver,
                persistent,
            )
            .await?
        {
            return Ok(());
        }
        initial_sent = true;
    } else if options.debug {
        output.diagnostic("[host] waiting for a signed peer announcement before notifying")?;
    }
    output.line(if writer.file_limit().is_some() {
        "/peers · /announce · /send <path> · /quit"
    } else {
        "/peers · /announce · /quit"
    })?;
    let mut announce_tick = tokio::time::interval(Duration::from_secs(15));
    announce_tick.tick().await; // Schedule later announcements in 15s.
    let mut link_tick = tokio::time::interval(Duration::from_secs(2));
    let mut observed_fragments = 0_usize;
    let mut reported_fragment_errors = HashSet::new();
    loop {
        if std::mem::take(&mut room.announce_requested) {
            announce_tick.reset_immediately();
        }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = link_tick.tick() => {
                if !writer.connected().await.map_err(|e| link_failure(e.to_string()))? { return Err(link_failure("BLE disconnected")); }
            }
            _ = announce_tick.tick() => {
                if !can_announce(wait_for_announcement, receiver.peers.len()) { continue; }
                let mut packet = Packet::new(ANNOUNCE, local, now_ms(), announce_payload.clone());
                packet.sign(&signing)?;
                if !room.write(send(&writer, &packet, limit, &output), receiver, persistent).await? { return Ok(()); }
            }
            line = room.input.next_line() => {
                let Some(line) = line? else { break; };
                if line.is_empty() { continue; }
                match line.as_str() {
                    "/quit" => break,
                    "/peers" => {
                        room.show_peers(receiver)?;
                        continue;
                    }
                    "/announce" => { announce_tick.reset_immediately(); continue; }
                    _ if file_command(&line).is_some() => {}
                    _ if line.starts_with('/') && !line.contains('\n') => { output.line(UNSUPPORTED_COMMAND)?; continue; }
                    _ => {}
                }
                if let Some(argument) = file_command(&line) {
                    if receiver.peers.is_empty() { output.line("Waiting for a peer announcement; file not sent.")?; continue; }
                    let Some(file_limit) = writer.file_limit() else {
                        output.line("File sending needs the Linux phone link started with --receive-files <existing-dir>, which negotiates the larger ATT MTU. File not sent.")?;
                        continue;
                    };
                    let file = match load_outgoing_file(argument) {
                        Ok(file) => file,
                        Err(error) => { output.line(&format!("File not sent: {error}"))?; continue; }
                    };
                    let (frames, wire_bytes, compressed) = match file_frames(&file, local, &signing, file_limit) {
                        Ok(planned) => planned,
                        Err(error) => { output.line(&format!("File not sent: {error}"))?; continue; }
                    };
                    let label = display(file.file_name.as_deref().unwrap_or("file"));
                    output.line(&format!(
                        "Sending {label} ({} bytes, {}) as {} BLE frames…",
                        file.content.len(),
                        file.mime_type.as_deref().unwrap_or("?"),
                        frames.len()
                    ))?;
                    output.diagnostic(&format!(
                        "[tx] type=0x22 payload_bytes={} wire_bytes={wire_bytes} compressed={compressed} frames={} file_limit={file_limit}",
                        file.content.len(),
                        frames.len()
                    ))?;
                    match room.write(send_frames(&writer, frames, true, &output), receiver, persistent).await {
                        Ok(true) => {}
                        Ok(false) => return Ok(()),
                        Err(error) => {
                            output.line(&format!("File {label} was interrupted; delivery is unknown and it will not be resent."))?;
                            return Err(error);
                        }
                    }
                    output.line(&format!("[{}] file {label} submitted; delivery unconfirmed — check the other screen.", output.own()))?;
                    continue;
                }
                if receiver.peers.is_empty() { output.line("Waiting for a peer announcement. Check the other peer is running, then resend.")?; continue; }
                if line.len() > MAX_TEXT_BYTES { output.line(&format!("Limit: {MAX_TEXT_BYTES} UTF-8 bytes; got {} bytes. Shorten the message.", line.len()))?; continue; }
                let sent_text = display_message(&line);
                let mut packet = Packet::new(MESSAGE, local, now_ms(), line.into_bytes());
                packet.sign(&signing)?;
                if !room.write(send(&writer, &packet, limit, &output), receiver, persistent).await? { return Ok(()); }
                output.line(&format!("[{}] {sent_text}", output.own()))?;
                output.diagnostic("[tx] BLE frames submitted; verify receipt on the other peer (no application ACK).")?;
            }
            notification = notifications.next() => {
                let Some(notification) = notification else { return Err(link_failure("notification stream ended")); };
                if notification.uuid != CHARACTERISTIC { continue; }
                let is_fragment = notification.value.get(1) == Some(&FRAGMENT);
                if is_fragment { observed_fragments += 1; }
                // File trains can contain hundreds of frames. Show only a few
                // structural samples and every 50th; never print content or IDs.
                let sample = !is_fragment || observed_fragments <= 6 || observed_fragments.is_multiple_of(50);
                if sample {
                    output.diagnostic(&format!("[rx] value_bytes={} type={:?}", notification.value.len(), notification.value.get(1)))?;
                }
                if let Err(error) = receiver.receive(&notification.value, &output) {
                    let rejected_shape = receiver.assembler.take_rejected_shape();
                    let first_error = is_fragment && reported_fragment_errors.len() < 16 && reported_fragment_errors.insert(error.to_string());
                    if sample || first_error {
                        output.diagnostic(&format!("[rx-shape] {}", protocol::frame_shape(&notification.value)))?;
                        if let Some(shape) = rejected_shape { output.diagnostic(&format!("[rx-assembled-shape] {shape}"))?; }
                        output.diagnostic(&format!("[drop] {error}"))?;
                    }
                }
                if !initial_sent && can_announce(wait_for_announcement, receiver.peers.len()) {
                    limit = writer.write_limit(configured_limit)?;
                    #[cfg(windows)]
                    if let LinkWriter::WindowsHost(host) = &writer {
                        output.diagnostic(&format!("[host] inbound signed peer; session ATT MTU={} bytes, notification limit={limit}", host.att_mtu()?))?;
                    }
                    if !room.write(send(&writer, &initial_announce, limit, &output), receiver, persistent).await? { return Ok(()); }
                    initial_sent = true;
                }
            }
        }
    }
    let mut leave = Packet::new(LEAVE, local, now_ms(), vec![]);
    leave.sign(&signing)?;
    if persistent {
        // Quitting must release the room promptly even if the phone vanishes.
        let _ = timeout(
            Duration::from_secs(1),
            send(&writer, &leave, limit, &output),
        )
        .await;
    } else {
        let _ = send(&writer, &leave, limit, &output).await;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn retryable_direct_startup(error: &std::io::Error, previously_connected: bool) -> bool {
    // Linux bt_to_errno also uses ENOSYS for unmapped Bluetooth statuses.
    // Once this same setup has succeeded, do not mistake that reconnect
    // failure for proof of permanently missing syscall/adapter support.
    // Cold startup still fails closed, and all other Unsupported errors stay fatal.
    if previously_connected && linux_att::setup_errno(error) == Some(libc::ENOSYS) {
        return true;
    }
    !matches!(
        error.kind(),
        std::io::ErrorKind::PermissionDenied
            | std::io::ErrorKind::InvalidInput
            | std::io::ErrorKind::InvalidData
            | std::io::ErrorKind::Unsupported
            | std::io::ErrorKind::AddrNotAvailable
    ) && !matches!(
        linux_att::setup_errno(error),
        Some(libc::ENODEV | libc::ENETDOWN | libc::EPROTONOSUPPORT)
    )
}

#[cfg(target_os = "linux")]
const DIRECT_RETRY_DELAY: Duration = Duration::from_secs(5);

#[cfg(target_os = "linux")]
fn retry_direct_session(wait: bool, result: &Result<()>) -> bool {
    wait && result
        .as_ref()
        .err()
        .is_some_and(|error| error.is::<LinkFailure>())
}

#[cfg(target_os = "linux")]
fn file_frame_fits(value_limit: usize) -> bool {
    value_limit >= FILE_WRITE_LIMIT // observed iPhone public-file fragment, not a general size guarantee
}

#[cfg(target_os = "linux")]
async fn connect_direct(
    address: BDAddr,
    wait: bool,
    output: &ui::Output,
    receive_files: bool,
    previously_connected: bool,
) -> Result<Option<std::sync::Arc<linux_att::DirectAtt>>> {
    if wait {
        output.line("Waiting for the known phone's BitChat service… open the app when ready; /peers · /announce · /quit")?;
    }
    let mut attempt = 0u64;
    loop {
        attempt = attempt.saturating_add(1);
        let result = tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(None),
            result = linux_att::DirectAtt::connect(
                address.into_inner(), SERVICE, CHARACTERISTIC,
                if receive_files { linux_att::FILE_ATT_MTU } else { linux_att::TEXT_ATT_MTU },
            ) => result,
        };
        match result {
            Ok(link) => return Ok(Some(link)),
            Err(error) if wait && retryable_direct_startup(&error, previously_connected) => {
                let pause = DIRECT_RETRY_DELAY;
                if output.debug {
                    output.diagnostic(&format!(
                        "[ble] phone not ready (setup attempt {attempt}: {error}); retrying in {}s",
                        pause.as_secs()
                    ))?;
                } else if attempt % 6 == 1 {
                    output.line(
                        "Still waiting for BitChat on the known phone; /peers · /announce · /quit",
                    )?;
                }
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => return Ok(None),
                    _ = sleep(pause) => {},
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(target_os = "linux")]
async fn direct_notifications(
    link: &linux_att::DirectAtt,
) -> Result<BoxStream<'static, ValueNotification>> {
    let receiver = link.take_notifications().await?;
    Ok(futures::stream::unfold(receiver, |mut rx| async move {
        rx.recv().await.map(|value| {
            (
                ValueNotification {
                    uuid: CHARACTERISTIC,
                    value,
                },
                rx,
            )
        })
    })
    .boxed())
}

#[tokio::main]
async fn main() -> Result<()> {
    let Some(options) = options()? else {
        return Ok(());
    };
    let mut chat_receiver = Receiver::new([0; 8]);
    if let Some(directory) = &options.receive_files {
        chat_receiver.incoming_files = Some(IncomingFiles::new(directory)?);
    }
    #[cfg(not(windows))]
    if options.host {
        return Err("--host requires native Windows GATT server support".into());
    }
    #[cfg(windows)]
    if options.host {
        let (host, receiver) = windows_gatt::GattHost::start(hosted_service(&options)).await?;
        println!("[host] Windows GATT host started; check the service in a Linux scan; waiting for one subscriber; ctrl-c cancels");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            result = host.wait_for_client() => result?,
        }
        println!("[host] one central subscribed; exchanging signed public text frames (peer identity not yet verified)");
        let notifications: BoxStream<'static, ValueNotification> =
            futures::stream::unfold(receiver, |mut rx| async move {
                rx.recv().await.map(|value| {
                    (
                        ValueNotification {
                            uuid: CHARACTERISTIC,
                            value,
                        },
                        rx,
                    )
                })
            })
            .boxed();
        return chat(
            LinkWriter::WindowsHost(host),
            notifications,
            &options,
            &mut chat_receiver,
        )
        .await;
    }
    #[cfg(not(target_os = "linux"))]
    if options.direct_le.is_some() {
        return Err("--direct-le is Linux-only".into());
    }
    #[cfg(target_os = "linux")]
    if let Some(address) = options.direct_le {
        let mut room = Room::open(options.debug)?;
        let output = room.output.clone();
        if options.debug {
            output.diagnostic(&format!("[ble] direct LE ATT for {address}; no BlueZ profile auto-connect, pairing unchanged"))?;
        }
        let mut recovery_attempt = 0u64;
        loop {
            let Some(setup) = room
                .operation(
                    connect_direct(
                        address,
                        options.wait_for_peer,
                        &output,
                        options.receive_files.is_some(),
                        recovery_attempt > 0,
                    ),
                    &chat_receiver,
                    false,
                )
                .await?
            else {
                return Ok(());
            };
            let Some(link) = setup? else {
                return Ok(());
            };
            if options.debug {
                output.diagnostic(&format!("[ble] direct LE connected, GATT verified, notifications enabled; negotiated ATT MTU={} (value limit={})", link.max_value() + 3, link.max_value()))?;
            }
            if options.receive_files.is_some() && !file_frame_fits(link.max_value()) {
                return Err(format!("negotiated ATT value limit {} is below the observed 504-byte iPhone file fragment; cannot safely receive this image on this link. text remains available without --receive-files. no pairing changes needed", link.max_value()).into());
            }
            let notifications = direct_notifications(&link).await?;
            let result = chat_session(
                LinkWriter::Direct(link),
                notifications,
                &options,
                &mut chat_receiver,
                &mut room,
                true,
            )
            .await;
            if !retry_direct_session(options.wait_for_peer, &result) {
                return result;
            }
            // Drop old peer trust and partial assemblies immediately. Keep the
            // terminal, duplicate history and file quota across connection changes.
            chat_receiver.begin_session([0; 8]);
            room.announce_requested = false;
            recovery_attempt = recovery_attempt.saturating_add(1);
            let pause = DIRECT_RETRY_DELAY;
            if options.debug {
                output.diagnostic(&format!("[ble] session ended: {}", result.unwrap_err()))?;
            }
            output.line(&format!("Phone link ended; waiting for the same phone again in {}s. No message was replayed; check the other screen before resending. /peers · /announce · /quit", pause.as_secs()))?;
            if room
                .operation(sleep(pause), &chat_receiver, false)
                .await?
                .is_none()
            {
                return Ok(());
            }
        }
    }
    if options.debug {
        println!("[debug] BLE diagnostics enabled; --help prints usage");
    }
    let manager = Manager::new().await?;
    let adapter = manager
        .adapters()
        .await?
        .into_iter()
        .next()
        .ok_or("no Bluetooth adapter; check bluetoothctl list")?;
    if options.debug {
        println!("[ble] adapter={}", adapter.adapter_info().await?);
    }
    let persistent = cfg!(target_os = "linux") && !options.scan_only;
    let mut room = if persistent {
        Some(Room::open(options.debug)?)
    } else {
        None
    };
    let output = room
        .as_ref()
        .map(|room| room.output.clone())
        .unwrap_or_else(|| ui::Output::plain(options.debug));
    let mut scan_state = ScanSession {
        selected: None,
        scanning: false,
        probe_order: ProbeOrder::new(),
    };
    loop {
        let setup = scan_ready_peer(&adapter, &options, &output, &mut scan_state, persistent);
        let setup = if let Some(room) = &mut room {
            room.operation(setup, &chat_receiver, false).await
        } else {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => Ok(None),
                result = setup => Ok(Some(result)),
            }
        };
        // Cancelling a D-Bus future doesn't stop BlueZ's scan or pending link.
        let stopped = if scan_state.scanning {
            timeout(Duration::from_secs(5), adapter.stop_scan())
                .await
                .unwrap_or_else(|_| Err(btleplug::Error::TimedOut(Duration::from_secs(5))))
        } else {
            Ok(())
        };
        scan_state.scanning = false;
        let result = match setup {
            Ok(Some(Ok(Some(ClientLink::BlueZ((characteristic, notifications)))))) => {
                match scan_state.selected.as_ref() {
                    Some(peripheral) => {
                        if let Some(room) = &mut room {
                            chat_session(
                                LinkWriter::BlueZ(peripheral, &characteristic),
                                notifications,
                                &options,
                                &mut chat_receiver,
                                room,
                                true,
                            )
                            .await
                        } else {
                            chat(
                                LinkWriter::BlueZ(peripheral, &characteristic),
                                notifications,
                                &options,
                                &mut chat_receiver,
                            )
                            .await
                        }
                    }
                    None => Err("scan setup returned a link without a selected peer".into()),
                }
            }
            #[cfg(target_os = "linux")]
            Ok(Some(Ok(Some(ClientLink::Direct(link))))) => {
                if options.receive_files.is_some() && !file_frame_fits(link.max_value()) {
                    Err("negotiated ATT value limit is below the observed 504-byte file fragment; use text mode without --receive-files".into())
                } else {
                    let notifications = direct_notifications(&link).await?;
                    chat_session(
                        LinkWriter::Direct(link),
                        notifications,
                        &options,
                        &mut chat_receiver,
                        room.as_mut().unwrap(),
                        true,
                    )
                    .await
                }
            }
            Ok(Some(Ok(None))) => {
                stopped?;
                if options.debug || options.scan_only {
                    output.line("[scan] window ended")?;
                }
                if persistent {
                    output.line(
                        "No live peer yet; continuing discovery. /peers · /announce · /quit",
                    )?;
                    continue;
                }
                if options.scan_only {
                    return Ok(());
                }
                return Err(if options.desktop_peer {
                    "no live chatt3r desktop host found; start Windows --host, then rerun"
                } else { "no live BitChat peer found; keep iPhone unlocked with BitChat open in its Bluetooth public room, then rerun" }.into());
            }
            Ok(Some(Err(error))) | Err(error) => Err(error),
            Ok(None) => Ok(()),
        };
        let resume = resume_client_scan(persistent, &result);
        if resume {
            chat_receiver.begin_session([0; 8]);
            if let Some(room) = &mut room {
                room.announce_requested = false;
            }
        }
        if let Some(peripheral) = scan_state.selected.take() {
            let _ = timeout(Duration::from_secs(5), peripheral.disconnect()).await;
        }
        if !resume {
            return result;
        }
        stopped?;
        output.diagnostic(&format!(
            "[ble] returning to discovery: {}",
            result.unwrap_err()
        ))?;
        output.line("Link unavailable; discovering again in 5s. No message was replayed; check the other screen before resending. /peers · /announce · /quit")?;
        if room
            .as_mut()
            .unwrap()
            .operation(sleep(Duration::from_secs(5)), &chat_receiver, false)
            .await?
            .is_none()
        {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn exact_16_kib_sample_submits_71_frames_and_stops_on_failure() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../test-vectors/public-text-long.json")).unwrap();
        let case = fixture["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|case| case["label"] == "hardware-numbered-16384")
            .unwrap();
        let packet =
            Packet::decode(&hex::decode(case["wire_hex"].as_str().unwrap()).unwrap()).unwrap();
        assert_eq!(packet.payload.len(), 6430); // Matches the recorded radio submission.
        let output = ui::Output::plain(true);
        for fail_after in [usize::MAX, 32] {
            let link = TestLink {
                writes: Default::default(),
                fail_after,
            };
            let result = send(&LinkWriter::Test(&link), &packet, 128, &output).await;
            if fail_after == 32 {
                assert!(result.unwrap_err().is::<LinkFailure>());
                assert_eq!(link.writes.borrow().len(), 32);
            } else {
                result.unwrap();
                assert_eq!(link.writes.borrow().len(), 71);
                let mut collector = Reassembler::default();
                let completed = link
                    .writes
                    .borrow()
                    .iter()
                    .filter_map(|wire| collector.accept(Packet::decode(wire).unwrap()).unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(completed, [packet.clone()]);
                let key = SigningKey::from_bytes(&[0x42; 32]).verifying_key();
                assert_eq!(
                    completed[0].verified_payload(&key).unwrap().len(),
                    MAX_TEXT_BYTES
                );
            }
        }
    }

    #[tokio::test]
    #[ignore = "requires an interactive PTY"]
    async fn empty_scan_windows_keep_one_room_and_cancel_cleanly() {
        let mut room = Room::open(false).unwrap();
        let receiver = Receiver::new([0; 8]);
        for index in 1..=2 {
            room.output
                .line(&format!("test: scan window {index}"))
                .unwrap();
            assert!(room
                .operation(sleep(Duration::from_millis(600)), &receiver, false)
                .await
                .unwrap()
                .is_some());
        }
        room.output.line("test: waiting for a late peer").unwrap();
        assert!(room
            .operation(std::future::pending::<()>(), &receiver, false)
            .await
            .unwrap()
            .is_none());
        assert!(receiver.peers.is_empty());
        room.output.line("test: empty scan room complete").unwrap();
    }

    #[tokio::test]
    async fn ended_scan_stream_returns_error_instead_of_polling_forever() {
        let mut events = futures::stream::empty().boxed();
        let error = scan_event(&mut events).await.unwrap_err();
        assert!(error.to_string().contains("discovery event stream ended"));
        assert!(!resume_client_scan(true, &Err(error)));
    }

    #[tokio::test]
    async fn scan_recovery_keeps_permanent_errors_and_manual_quit_fatal_or_final() {
        for cause in [
            btleplug::Error::DeviceNotFound,
            btleplug::Error::NotConnected,
            btleplug::Error::TimedOut(Duration::from_secs(20)),
            btleplug::Error::Other("D-Bus error: br-connection-canceled".into()),
        ] {
            let error = startup_stage("connection", Duration::from_secs(1), async {
                Err::<(), _>(cause)
            })
            .await
            .unwrap_err();
            let result = Err(error.into());
            assert!(resume_client_scan(true, &result));
            assert!(!resume_client_scan(false, &result));
        }
        assert!(resume_client_scan(
            true,
            &Err(StartupError::service_not_ready(false).into())
        ));
        assert!(resume_client_scan(
            true,
            &Err(link_failure("write failed; delivery unknown"))
        ));
        for cause in [
            btleplug::Error::PermissionDenied,
            btleplug::Error::Other("org.bluez.Error.AuthenticationFailed".into()),
        ] {
            let error = startup_stage("connection", Duration::from_secs(1), async {
                Err::<(), _>(cause)
            })
            .await
            .unwrap_err();
            assert!(!resume_client_scan(true, &Err(error.into())));
        }
        assert!(!resume_client_scan(
            true,
            &Err(StartupError::fatal("GATT discovery", "unsupported properties").into())
        ));
        assert!(!resume_client_scan(
            true,
            &Err(StartupError::fatal_output(std::io::ErrorKind::BrokenPipe.into()).into())
        ));
        assert!(!resume_client_scan(
            true,
            &Err("invalid protocol configuration".into())
        ));
        assert!(!resume_client_scan(true, &Ok(()))); // /quit, Ctrl-C, EOF
    }

    #[tokio::test]
    async fn failed_fragment_write_stops_packet_and_allows_only_opted_in_recovery() {
        let options = parse_options(["--write-limit", "64"].map(str::to_owned))
            .unwrap()
            .unwrap();
        let link = TestLink {
            writes: Default::default(),
            fail_after: 1,
        };
        let mut receiver = Receiver::new([0; 8]);
        let result = chat(
            LinkWriter::Test(&link),
            futures::stream::pending().boxed(),
            &options,
            &mut receiver,
        )
        .await;
        assert!(result.as_ref().unwrap_err().is::<LinkFailure>());
        // The first announcement fragment was submitted; subsequent parts
        // stop on rejection, and there is no automatic second packet attempt.
        assert_eq!(link.writes.borrow().len(), 1);
        assert_eq!(
            Packet::decode(&link.writes.borrow()[0]).unwrap().kind,
            FRAGMENT
        );
        #[cfg(target_os = "linux")]
        {
            assert!(retry_direct_session(true, &result));
            assert!(!retry_direct_session(false, &result));
            assert!(!retry_direct_session(true, &Ok(()))); // /quit, Ctrl-C, EOF
            assert!(!retry_direct_session(
                true,
                &Err("invalid configuration".into())
            ));
        }
    }

    #[test]
    fn new_session_requires_fresh_keys_and_preserves_duplicate_cache_and_file_quota() {
        use bitchat_poc::file_packet::FilePayload;
        let directory = std::env::temp_dir().join(format!(
            "chatt3r-session-test-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        std::fs::create_dir(&directory).unwrap();
        let key = SigningKey::from_bytes(&[0x42; 32]);
        let noise = [9; 32];
        let sender = protocol::peer_id(&noise);
        let mut receiver = Receiver::new([8; 8]);
        receiver.incoming_files = Some(IncomingFiles::new(&directory).unwrap());
        let output = ui::Output::plain(false);
        let mut announce = Packet::new(
            ANNOUNCE,
            sender,
            now_ms(),
            protocol::announcement("test", &noise, &key.verifying_key()).unwrap(),
        );
        announce.sign(&key).unwrap();
        receiver
            .receive(&announce.encode().unwrap(), &output)
            .unwrap();
        let mut message = Packet::new(MESSAGE, sender, now_ms(), b"already received".to_vec());
        message.sign(&key).unwrap();
        let wire = message.encode().unwrap();
        receiver.receive(&wire, &output).unwrap();
        let file = FilePayload {
            file_name: None,
            mime_type: Some("application/octet-stream".into()),
            content: vec![1],
        };
        for index in 0..16 {
            if index == 8 {
                receiver.begin_session([7; 8]);
                assert!(receiver.peers.is_empty());
                assert_eq!(receiver.seen.len(), 1);
                assert!(receiver.receive(&wire, &output).is_err()); // needs a fresh announcement
                receiver
                    .receive(&announce.encode().unwrap(), &output)
                    .unwrap();
                receiver.receive(&wire, &output).unwrap(); // remains a duplicate
                assert_eq!(receiver.seen.len(), 1);
            }
            receiver
                .incoming_files
                .as_mut()
                .unwrap()
                .save(&file)
                .unwrap();
        }
        assert!(receiver
            .incoming_files
            .as_mut()
            .unwrap()
            .save(&file)
            .is_err());
        for entry in std::fs::read_dir(&directory).unwrap() {
            std::fs::remove_file(entry.unwrap().path()).unwrap();
        }
        std::fs::remove_dir(directory).unwrap();
    }

    #[tokio::test]
    #[ignore = "requires an interactive PTY"]
    async fn persistent_room_wait_loss_return_and_write_cancellation() {
        let options = parse_options(["--write-limit", "128"].map(str::to_owned))
            .unwrap()
            .unwrap();
        let link = TestLink {
            writes: Default::default(),
            fail_after: usize::MAX,
        };
        let mut receiver = Receiver::new([0; 8]);
        let mut room = Room::open(false).unwrap();
        room.output.line("test: initial waiting").unwrap();
        assert!(room
            .operation(std::future::pending::<()>(), &receiver, false)
            .await
            .unwrap()
            .is_none());
        assert!(link.writes.borrow().is_empty());

        let key = SigningKey::from_bytes(&[0x42; 32]);
        let noise = [9; 32];
        let mut announce = Packet::new(
            ANNOUNCE,
            protocol::peer_id(&noise),
            now_ms(),
            protocol::announcement("iphone", &noise, &key.verifying_key()).unwrap(),
        );
        announce.sign(&key).unwrap();
        let notification = ValueNotification {
            uuid: CHARACTERISTIC,
            value: announce.encode().unwrap(),
        };
        let first = futures::stream::once(std::future::ready(notification.clone()))
            .chain(
                futures::stream::once(async {
                    // Give the PTY driver time to start an unfinished draft.
                    sleep(Duration::from_millis(500)).await;
                    None::<ValueNotification>
                })
                .filter_map(std::future::ready),
            )
            .boxed();
        let result = chat_session(
            LinkWriter::Test(&link),
            first,
            &options,
            &mut receiver,
            &mut room,
            true,
        )
        .await;
        assert!(result.unwrap_err().is::<LinkFailure>());
        assert_eq!(receiver.peers.len(), 1);
        receiver.begin_session([0; 8]);
        room.announce_requested = false;
        room.output
            .line("test: link lost; same room waiting")
            .unwrap();
        assert!(room
            .operation(std::future::pending::<()>(), &receiver, false)
            .await
            .unwrap()
            .is_none());
        assert!(receiver.peers.is_empty());

        room.output.line("test: link returned").unwrap();
        let second = futures::stream::once(std::future::ready(notification))
            .chain(futures::stream::pending())
            .boxed();
        chat_session(
            LinkWriter::Test(&link),
            second,
            &options,
            &mut receiver,
            &mut room,
            true,
        )
        .await
        .unwrap();
        let mut assemblies = Reassembler::default();
        let mut file_parts = file_fragments::FileFragments::default();
        let mut files = Vec::new();
        let mut packets = Vec::new();
        for wire in link.writes.borrow().iter() {
            if let Some(part) = file_fragments::decode_file_candidate(wire).unwrap() {
                files.extend(file_parts.accept(&part).unwrap());
            } else if let Some(packet) = assemblies.accept(Packet::decode(wire).unwrap()).unwrap() {
                packets.push(packet);
            }
        }
        let messages: Vec<_> = packets
            .iter()
            .filter(|packet| packet.kind == MESSAGE)
            .collect();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].payload, b"fresh text");
        // The PTY driver ran `/send pty-photo.jpg` from its scratch directory
        // once, while connected; the busy/waiting attempts wrote nothing.
        assert_eq!(files.len(), 1);
        let sent = FileWire::parse(&files[0]).unwrap();
        let signer = packets
            .iter()
            .rev()
            .find(|packet| packet.kind == ANNOUNCE && packet.sender == sent.sender)
            .map(|packet| protocol::decode_announcement(packet).unwrap().1)
            .unwrap();
        let file = sent.decode_verified(&signer).unwrap();
        assert_eq!(file.file_name.as_deref(), Some("pty-photo.jpg"));
        assert_eq!(file.mime_type.as_deref(), Some("image/jpeg"));
        assert_eq!(file.content, std::fs::read("pty-photo.jpg").unwrap());

        // Cancellation drops a pending transport operation rather than waiting
        // for its timeout: the same cancellation boundary as fragmented writes.
        struct OnDrop<'a>(&'a std::cell::Cell<bool>);
        impl Drop for OnDrop<'_> {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let dropped = std::cell::Cell::new(false);
        let guard = OnDrop(&dropped);
        room.output.line("test: blocked write").unwrap();
        let write = async move {
            let _guard = guard;
            std::future::pending::<Result<()>>().await
        };
        assert!(!room.write(write, &receiver, true).await.unwrap());
        assert!(dropped.get());
        room.output.line("test: persistent room complete").unwrap();
    }

    #[tokio::test]
    #[ignore = "requires an interactive PTY"]
    async fn stream_closure_restores_terminal_then_fresh_session_exits() {
        let options = parse_options(["--write-limit", "128"].map(str::to_owned))
            .unwrap()
            .unwrap();
        let link = TestLink {
            writes: Default::default(),
            fail_after: usize::MAX,
        };
        let mut receiver = Receiver::new([0; 8]);
        let result = chat(
            LinkWriter::Test(&link),
            futures::stream::empty().boxed(),
            &options,
            &mut receiver,
        )
        .await;
        assert!(result.as_ref().unwrap_err().is::<LinkFailure>());
        #[cfg(target_os = "linux")]
        assert!(retry_direct_session(true, &result));
        println!("stream closed; starting fresh session");
        chat(
            LinkWriter::Test(&link),
            futures::stream::pending().boxed(),
            &options,
            &mut receiver,
        )
        .await
        .unwrap();
        // Only presence/leave traffic was sent, never a user message replay.
        assert!(link.writes.borrow().iter().all(|wire| {
            let packet = Packet::decode(wire).unwrap();
            packet.kind == LEAVE || (packet.kind == FRAGMENT && packet.payload[12] == ANNOUNCE)
        }));
    }

    #[test]
    fn disappeared_gatt_object_is_not_misdiagnosed_as_frame_size() {
        let error = write_error_message("Method \"WriteValue\" with signature \"aya{sv}\" on interface \"org.bluez.GattCharacteristic1\" doesn't exist");
        assert!(error.contains("characteristic disappeared"));
        assert!(!error.contains("--write-limit"));
        assert!(
            write_error_message("Operation failed with ATT error: 0x0d").contains("--write-limit")
        );
    }

    #[test]
    fn host_waits_for_a_validated_peer_before_initial_notification() {
        assert!(can_announce(false, 0)); // Existing phone-client behavior.
        assert!(!can_announce(true, 0));
        assert!(can_announce(true, 1));
    }

    #[test]
    fn desktop_service_is_opt_in_and_separate_from_the_phone_service() {
        let normal = parse_options(["--write-limit", "128"].into_iter().map(str::to_owned))
            .unwrap()
            .unwrap();
        assert_eq!(scanned_service(&normal), SERVICE);
        let desktop = parse_options(
            ["--desktop-peer", "--write-limit", "128"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap()
        .unwrap();
        assert_eq!(scanned_service(&desktop), DESKTOP_SERVICE);
        let scan = parse_options(
            ["--desktop-peer", "--scan-only"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap()
        .unwrap();
        assert_eq!(scanned_service(&scan), DESKTOP_SERVICE);
        assert!(parse_options(["--stock-host"].into_iter().map(str::to_owned)).is_err());
        let fallback = parse_options(
            ["--host", "--stock-host", "--write-limit", "128"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap()
        .unwrap();
        assert!(fallback.host && fallback.stock_host);
        assert_eq!(hosted_service(&fallback), SERVICE);
        for flags in [
            vec!["--desktop-peer", "--host"],
            vec!["--desktop-peer", "--direct-le", "11:22:33:44:55:66"],
        ] {
            assert!(parse_options(flags.into_iter().map(str::to_owned)).is_err());
        }
    }

    #[test]
    fn host_mode_is_explicit_and_exclusive() {
        let args = ["--host", "--write-limit", "128"];
        let config = parse_options(args.into_iter().map(str::to_owned))
            .unwrap()
            .unwrap();
        assert!(config.host);
        assert_eq!(hosted_service(&config), DESKTOP_SERVICE);
        assert!(!config.scan_only);
        for flags in [
            vec!["--host", "--scan-only"],
            vec!["--host", "--direct-le", "11:22:33:44:55:66"],
            vec!["--host", "--wait-for-peer"],
            vec!["--host", "--write-limit", "20"],
        ] {
            assert!(parse_options(flags.into_iter().map(str::to_owned)).is_err());
        }
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn direct_startup_wait_retries_only_missing_or_transient_links() {
        use std::io::{Error as IoError, ErrorKind};
        for kind in [
            ErrorKind::NotFound,
            ErrorKind::TimedOut,
            ErrorKind::ConnectionRefused,
            ErrorKind::ConnectionReset,
        ] {
            assert!(
                retryable_direct_startup(&IoError::from(kind), false),
                "{kind:?}"
            );
        }
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::InvalidInput,
            ErrorKind::InvalidData,
            ErrorKind::Unsupported,
        ] {
            assert!(
                !retryable_direct_startup(&IoError::from(kind), false),
                "{kind:?}"
            );
        }
        assert!(!retryable_direct_startup(
            &IoError::from_raw_os_error(libc::ENODEV),
            false
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reconnect_survives_reported_enosys_without_hiding_unsupported_startup() {
        use std::io::{Error as IoError, ErrorKind};
        // Hardware sequence: verified link -> notification EOF -> failed new
        // setup with OS error 38. Both raw and contextual forms must recover.
        for error in [
            IoError::from_raw_os_error(libc::ENOSYS),
            linux_att::socket_setup_error(
                "connection completion",
                IoError::from_raw_os_error(libc::ENOSYS),
            ),
        ] {
            assert!(!retryable_direct_startup(&error, false));
            assert!(retryable_direct_startup(&error, true));
        }
        for code in [
            libc::EACCES,
            libc::EINVAL,
            libc::ENODEV,
            libc::ENETDOWN,
            libc::EOPNOTSUPP,
            libc::EPROTONOSUPPORT,
        ] {
            let error = linux_att::socket_setup_error("connect", IoError::from_raw_os_error(code));
            assert!(!retryable_direct_startup(&error, true), "{code}");
        }
        assert!(!retryable_direct_startup(
            &IoError::from(ErrorKind::InvalidData),
            true
        ));
        let lost: Result<()> = Err(link_failure("notification stream ended"));
        assert!(retry_direct_session(true, &lost));
        assert!(!retry_direct_session(false, &lost));
        assert!(!retry_direct_session(true, &Ok(())));
    }

    #[test]
    fn only_transient_connection_errors_are_retried() {
        assert!(transient_connect_error(&btleplug::Error::Other(
            "D-Bus error: br-connection-busy (org.bluez.Error.InProgress)".into()
        )));
        assert!(transient_connect_error(&btleplug::Error::TimedOut(
            Duration::from_secs(20)
        )));
        assert!(!transient_connect_error(&btleplug::Error::PermissionDenied));
        assert!(!transient_connect_error(&btleplug::Error::DeviceNotFound));
        assert!(!transient_connect_error(&btleplug::Error::Other(
            "org.bluez.Error.AuthenticationFailed".into()
        )));
    }

    #[tokio::test]
    async fn subscription_timeout_is_retryable_and_has_stage_context() {
        let error = startup_stage(
            "notification subscription",
            Duration::ZERO,
            std::future::pending::<btleplug::Result<()>>(),
        )
        .await
        .unwrap_err();
        assert!(error.retryable);
        assert!(error.to_string().contains("notification subscription"));
        assert!(error.to_string().contains("Timed out"));
    }

    #[tokio::test]
    async fn permanent_startup_errors_are_not_retried() {
        let error = startup_stage("notification subscription", Duration::from_secs(1), async {
            Err::<(), _>(btleplug::Error::PermissionDenied)
        })
        .await
        .unwrap_err();
        assert!(!error.retryable);
        assert!(
            !StartupError::fatal("GATT discovery", "unsupported characteristic properties")
                .retryable
        );
        assert!(StartupError::service_not_ready(false).retryable);
        let value = startup_stage("connection", Duration::from_secs(1), async { Ok(42) })
            .await
            .unwrap();
        assert_eq!(value, 42);
    }

    #[tokio::test]
    async fn startup_retries_are_bounded_and_reset_only_between_attempts() {
        use std::cell::Cell;
        for (success_on, retryable, expected_attempts, expected_resets) in [
            (Some(1), true, 1, 0),
            (Some(2), true, 2, 1),
            (None, true, 3, 2),
            (None, false, 1, 0),
        ] {
            let attempts = Cell::new(0);
            let resets = Cell::new(0);
            let result = retry_startup(
                &ui::Output::plain(false),
                Duration::ZERO,
                || {
                    attempts.set(attempts.get() + 1);
                    std::future::ready(if success_on == Some(attempts.get()) {
                        Ok(42)
                    } else {
                        Err(StartupError {
                            stage: "notification subscription",
                            cause: "test failure".into(),
                            retryable,
                            missing_service: false,
                        })
                    })
                },
                || {
                    resets.set(resets.get() + 1);
                    std::future::ready(())
                },
            )
            .await;
            assert_eq!(result.is_ok(), success_on.is_some());
            assert_eq!(attempts.get(), expected_attempts);
            assert_eq!(resets.get(), expected_resets);
        }
    }

    #[tokio::test]
    async fn missing_service_returns_to_scanner_without_retrying_same_peer() {
        let attempts = std::cell::Cell::new(0);
        let resets = std::cell::Cell::new(0);
        let result = retry_startup(
            &ui::Output::plain(false),
            Duration::ZERO,
            || {
                attempts.set(attempts.get() + 1);
                std::future::ready(Err::<(), _>(StartupError::service_not_ready(false)))
            },
            || {
                resets.set(resets.get() + 1);
                std::future::ready(())
            },
        )
        .await;
        assert!(
            result
                .unwrap_err()
                .downcast_ref::<StartupError>()
                .unwrap()
                .missing_service
        );
        assert_eq!(attempts.get(), 1);
        assert_eq!(resets.get(), 0); // scanner owns the per-peer disconnect in this case
    }

    #[test]
    fn two_simulated_peers_exchange_signed_text_over_fragmented_frames() {
        // This drives the real chat receiver and protocol codec, not the BLE
        // backend. It does NOT prove that two laptops can advertise/connect.
        fn deliver(receiver: &mut Receiver, packet: &Packet, output: &ui::Output) {
            for frame in protocol::frames(packet, 64).unwrap() {
                receiver.receive(&frame, output).unwrap();
            }
        }
        let output = ui::Output::plain(false);
        let key_a = SigningKey::from_bytes(&[3; 32]);
        let key_b = SigningKey::from_bytes(&[4; 32]);
        let noise_a = [7; 32];
        let noise_b = [8; 32];
        let id_a = protocol::peer_id(&noise_a);
        let id_b = protocol::peer_id(&noise_b);
        let mut a = Receiver::new(id_a);
        let mut b = Receiver::new(id_b);
        for (name, noise, id, key, remote) in [
            ("laptop-a", noise_a, id_a, &key_a, &mut b),
            ("laptop-b", noise_b, id_b, &key_b, &mut a),
        ] {
            let mut announce = Packet::new(
                ANNOUNCE,
                id,
                now_ms(),
                protocol::announcement(name, &noise, &key.verifying_key()).unwrap(),
            );
            announce.sign(key).unwrap();
            deliver(remote, &announce, &output); // 64-byte frames require fragmentation
            assert_eq!(remote.peers.get(&id).unwrap().0, name);
        }
        let mut from_a = Packet::new(MESSAGE, id_a, now_ms(), b"hello from a".to_vec());
        from_a.sign(&key_a).unwrap();
        deliver(&mut b, &from_a, &output);
        deliver(&mut b, &from_a, &output); // duplicate delivery is not printed twice
        assert_eq!(b.seen.len(), 1);
        let mut from_b = Packet::new(MESSAGE, id_b, now_ms(), b"hello from b".to_vec());
        from_b.sign(&key_b).unwrap();
        deliver(&mut a, &from_b, &output);
        assert_eq!(a.seen.len(), 1);
        let mut tampered = from_a.clone();
        tampered.payload = b"modified by relay".to_vec();
        assert!(b.receive(&tampered.encode().unwrap(), &output).is_err());
        let unsigned = Packet::new(MESSAGE, id_b, now_ms(), b"unsigned".to_vec());
        assert!(a.receive(&unsigned.encode().unwrap(), &output).is_err());
        assert_eq!(a.seen.len(), 1);
        assert_eq!(b.seen.len(), 1);
    }

    #[test]
    fn long_text_reaches_both_receivers_with_file_opt_in_and_mixed_fragment_compression() {
        use bitchat_poc::text_payload;
        let output = ui::Output::plain(false);
        let keys = [
            SigningKey::from_bytes(&[3; 32]),
            SigningKey::from_bytes(&[4; 32]),
        ];
        let noise = [[7; 32], [8; 32]];
        let ids = noise.map(|key| protocol::peer_id(&key));
        let mut receivers = [Receiver::new(ids[0]), Receiver::new(ids[1])];
        // Text must behave identically when the separate file receiver is on.
        // This existing directory is configured only; this test saves no files.
        receivers[1].incoming_files = Some(IncomingFiles::new(&std::env::temp_dir()).unwrap());
        for sender in 0..2 {
            let mut announce = Packet::new(
                ANNOUNCE,
                ids[sender],
                now_ms(),
                protocol::announcement("test", &noise[sender], &keys[sender].verifying_key())
                    .unwrap(),
            );
            announce.sign(&keys[sender]).unwrap();
            for wire in protocol::frames(&announce, 128).unwrap() {
                receivers[1 - sender].receive(&wire, &output).unwrap();
            }
        }
        let fixtures: serde_json::Value =
            serde_json::from_str(include_str!("../../test-vectors/public-text-long.json")).unwrap();
        let diverse = hex::decode(
            fixtures["cases"].as_array().unwrap().last().unwrap()["decoded_hex"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        let payloads = [
            vec![b'a'; 100],
            vec![b'b'; 256],
            "🙂".repeat(256).into_bytes(),
            "🙂".repeat(MAX_TEXT_BYTES / 4).into_bytes(),
            b"  first line  \n\n\tindented line  \nlast line\n".to_vec(),
            diverse,
        ];
        let mut compressed_fragments = 0;
        for (index, payload) in payloads.iter().enumerate() {
            for sender in 0..2 {
                let timestamp = now_ms() + index as u64;
                let mut text = Packet::new(MESSAGE, ids[sender], timestamp, payload.clone());
                text.sign(&keys[sender]).unwrap();
                let parts = protocol::frames(&text, 128).unwrap();
                let mut wire_parts = Vec::new();
                for bytes in parts {
                    let fragment = Packet::decode(&bytes).unwrap();
                    let compressed = if fragment.kind == FRAGMENT {
                        text_payload::compress_text(&fragment.payload, 1).unwrap()
                    } else {
                        None
                    };
                    wire_parts.push(if let Some(payload) = compressed {
                        // Independently wrap unsigned v1 text fragments as a
                        // stock-style compressed notification, alongside plain
                        // fragments. The complete text is still signed.
                        compressed_fragments += 1;
                        let mut wire = bytes[..11].to_vec();
                        wire.push(4);
                        wire.extend((payload.len() as u16).to_be_bytes());
                        wire.extend(fragment.sender);
                        wire.extend(payload);
                        wire
                    } else {
                        bytes
                    });
                }
                let receiver = &mut receivers[1 - sender];
                for _ in 0..2 {
                    // Exact duplicate deliveries produce one accepted message.
                    for wire in &wire_parts {
                        receiver.receive(wire, &output).unwrap();
                    }
                }
                let mut digest = Sha256::new();
                digest.update(ids[sender]);
                digest.update(timestamp.to_be_bytes());
                digest.update([MESSAGE]);
                digest.update(payload);
                let expected: [u8; 32] = digest.finalize().into();
                assert!(receiver.seen.contains(&expected));
                assert_eq!(receiver.seen.len(), index + 1);
            }
        }
        assert!(compressed_fragments > 0);
        let mut invalid = Packet::new(MESSAGE, ids[0], now_ms() + 10, vec![0xff]);
        invalid.sign(&keys[0]).unwrap();
        assert!(receivers[1]
            .receive(&invalid.encode().unwrap(), &output)
            .is_err());
        assert_eq!(receivers[1].seen.len(), payloads.len());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn observed_file_frame_requires_at_least_507_byte_att_mtu() {
        assert!(!file_frame_fits(182));
        assert!(!file_frame_fits(503));
        assert!(file_frame_fits(504));
        assert!(file_frame_fits(514));
    }

    #[test]
    fn file_receive_is_linux_phone_only_and_explicit() {
        let parse = |args: &[&str]| parse_options(args.iter().map(|s| (*s).to_owned()));
        let plain = parse(&["--write-limit", "128"]).unwrap().unwrap();
        assert!(plain.receive_files.is_none());
        assert!(parse(&["--write-limit", "128", "--receive-files", "/tmp", "--host"]).is_err());
        assert!(parse(&[
            "--write-limit",
            "128",
            "--receive-files",
            "/tmp",
            "--desktop-peer"
        ])
        .is_err());
        assert!(parse(&["--scan-only", "--receive-files", "/tmp"]).is_err());
        if cfg!(target_os = "linux") {
            assert!(parse(&["--write-limit", "128", "--receive-files", "/tmp"])
                .unwrap()
                .unwrap()
                .receive_files
                .is_some());
        }
    }

    #[test]
    fn opt_in_phone_file_receiver_validates_then_saves_fragmented_file() {
        use ed25519_dalek::Signer;
        use std::fs;
        let directory = std::env::temp_dir().join(format!(
            "chatt3r-rx-test-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        fs::create_dir(&directory).unwrap();
        let output = ui::Output::plain(false);
        let key = SigningKey::from_bytes(&[0x42; 32]);
        let noise = [9; 32];
        let sender = protocol::peer_id(&noise);
        let mut rx = Receiver::new([8; 8]);
        rx.incoming_files = Some(IncomingFiles::new(&directory).unwrap());
        let mut announce = Packet::new(
            ANNOUNCE,
            sender,
            now_ms(),
            protocol::announcement("iphone", &noise, &key.verifying_key()).unwrap(),
        );
        announce.sign(&key).unwrap();
        for frame in protocol::frames(&announce, 128).unwrap() {
            rx.receive(&frame, &output).unwrap();
        }
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("../../test-vectors/file-wire-v2.json")).unwrap();
        let mut wire = hex::decode(vectors["cases"][1]["wire_hex"].as_str().unwrap()).unwrap();
        wire[3..11].copy_from_slice(&now_ms().to_be_bytes());
        wire[16..24].copy_from_slice(&sender);
        let signature = key
            .sign(&FileWire::parse(&wire).unwrap().signing_bytes())
            .to_bytes();
        let offset = wire.len() - 64;
        wire[offset..].copy_from_slice(&signature);
        let mut without_opt_in = Receiver::new([8; 8]);
        without_opt_in.receive(&wire, &output).unwrap(); // existing text-only behavior
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
        let mut unknown = Receiver::new([8; 8]);
        unknown.incoming_files = Some(IncomingFiles::new(&directory).unwrap());
        assert!(unknown.receive(&wire, &output).is_err()); // no verified announcement
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
        let mut frames = Vec::new();
        for (index, chunk) in wire.chunks(75).enumerate() {
            let mut payload = vec![0x55; 8];
            payload.extend((index as u16).to_be_bytes());
            payload.extend((wire.len().div_ceil(75) as u16).to_be_bytes());
            payload.push(0x22);
            payload.extend(chunk);
            frames.push(
                Packet::new(
                    FRAGMENT,
                    sender,
                    FileWire::parse(&wire).unwrap().timestamp,
                    payload,
                )
                .encode()
                .unwrap(),
            );
        }
        assert!(frames.len() > 1);
        // Last fragment first, then a duplicate: no file until the whole
        // signed outer packet is available and verified.
        rx.receive(frames.last().unwrap(), &output).unwrap();
        rx.receive(frames.last().unwrap(), &output).unwrap();
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
        for frame in &frames[..frames.len() - 1] {
            rx.receive(frame, &output).unwrap();
        }
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        for frame in &frames {
            rx.receive(frame, &output).unwrap();
        }
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1); // dedup
        let saved = fs::read_dir(&directory)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(fs::read(&saved).unwrap(), vec![b'A'; 400]);
        let mut tampered = wire;
        tampered[offset] ^= 1;
        assert!(rx.receive(&tampered, &output).is_err());
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        fs::remove_file(saved).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    fn scratch_dir(label: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "chatt3r-{label}-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        std::fs::create_dir(&directory).unwrap();
        directory
    }

    #[test]
    fn outgoing_file_uses_stock_fragment_layout_and_loops_back_through_receiver() {
        use std::fs;
        let directory = scratch_dir("tx-loopback");
        let output = ui::Output::plain(false);
        let key = SigningKey::from_bytes(&[0x24; 32]);
        let noise = [7; 32];
        let sender = protocol::peer_id(&noise);
        let mut rx = Receiver::new([8; 8]);
        rx.incoming_files = Some(IncomingFiles::new(&directory).unwrap());
        let mut announce = Packet::new(
            ANNOUNCE,
            sender,
            now_ms(),
            protocol::announcement("laptop", &noise, &key.verifying_key()).unwrap(),
        );
        announce.sign(&key).unwrap();
        rx.receive(&announce.encode().unwrap(), &output).unwrap();
        // Shape of the observed 39,907-byte phone JPEG: high byte diversity,
        // so stock Swift's canonical encoding leaves it uncompressed.
        let mut content = vec![0xff, 0xd8, 0xff, 0xe0];
        content.extend((0..39_903).map(|_| rand::random::<u8>()));
        let file = FilePayload {
            file_name: Some(String::from("photo.jpg")),
            mime_type: Some(sniff_mime(&content).into()),
            content: content.clone(),
        };
        let (frames, wire_bytes, compressed) =
            file_frames(&file, sender, &key, FILE_WRITE_LIMIT).unwrap();
        assert!(!compressed);
        assert_eq!(frames.len(), wire_bytes.div_ceil(469));
        assert!((80..=90).contains(&frames.len()));
        for (index, frame) in frames.iter().enumerate() {
            if index + 1 < frames.len() {
                assert_eq!(frame.len(), FILE_WRITE_LIMIT);
            }
            let part = Packet::decode(frame).unwrap();
            assert_eq!(
                (
                    part.version,
                    part.kind,
                    part.ttl,
                    part.signature,
                    part.recipient
                ),
                (1, FRAGMENT, 7, None, None)
            );
            assert_eq!(
                u16::from_be_bytes(part.payload[8..10].try_into().unwrap()) as usize,
                index
            );
            assert_eq!(
                u16::from_be_bytes(part.payload[10..12].try_into().unwrap()) as usize,
                frames.len()
            );
            assert_eq!(part.payload[12], FILE_TRANSFER);
        }
        // Reverse order, as a link could reorder; nothing saves until whole.
        for frame in frames.iter().rev() {
            rx.receive(frame, &output).unwrap();
        }
        let saved: Vec<_> = fs::read_dir(&directory).unwrap().collect();
        assert_eq!(saved.len(), 1);
        let path = saved[0].as_ref().unwrap().path();
        assert_eq!(fs::read(&path).unwrap(), content);
        fs::remove_file(path).unwrap();
        fs::remove_dir(directory).unwrap();

        // The whole first-transfer budget stays within the 256-fragment cap.
        let largest = FilePayload {
            file_name: Some("x".repeat(255)),
            mime_type: Some("application/octet-stream".into()),
            content: (0..MAX_FILE_BYTES).map(|_| rand::random()).collect(),
        };
        let (frames, _, _) = file_frames(&largest, sender, &key, FILE_WRITE_LIMIT).unwrap();
        assert!(frames.len() <= 256 && frames.iter().all(|f| f.len() <= FILE_WRITE_LIMIT));
        let over = FilePayload {
            content: vec![0; MAX_FILE_BYTES + 1],
            ..largest
        };
        assert!(file_frames(&over, sender, &key, FILE_WRITE_LIMIT).is_err());
    }

    #[test]
    fn send_command_reads_bounded_local_files_and_puts_only_the_basename_on_the_wire() {
        use std::fs;
        assert_eq!(file_command("/send a.jpg"), Some(" a.jpg"));
        assert_eq!(file_command("/send"), Some(""));
        assert_eq!(file_command("/sender"), None);
        assert_eq!(file_command("/send a\nb"), None); // multiline paste stays text
        assert_eq!(file_command("send a"), None);
        assert!(load_outgoing_file("").unwrap_err().contains("usage"));

        assert_eq!(sniff_mime(&[0xff, 0xd8, 0xff, 0xdb]), "image/jpeg");
        assert_eq!(sniff_mime(b"\x89PNG\r\n\x1a\n...."), "image/png");
        assert_eq!(sniff_mime(b"GIF89a.."), "image/gif");
        assert_eq!(sniff_mime(b"RIFF\0\0\0\0WEBPVP8 "), "image/webp");
        assert_eq!(sniff_mime(b"%PDF-1.7"), "application/pdf");
        assert_eq!(sniff_mime(b"hello"), "application/octet-stream");
        // An extension never overrides content: iOS checks magic bytes.
        assert_eq!(sniff_mime(b"not really a jpeg"), "application/octet-stream");

        let directory = scratch_dir("tx-load");
        let photo = directory.join("holiday photo.jpg");
        fs::write(&photo, [0xff, 0xd8, 0xff, 0xe0, 1, 2, 3]).unwrap();
        for argument in [
            photo.to_string_lossy().into_owned(),
            format!("  \"{}\"  ", photo.display()),
            format!("'{}'", photo.display()),
        ] {
            let file = load_outgoing_file(&argument).unwrap();
            assert_eq!(file.file_name.as_deref(), Some("holiday photo.jpg"));
            assert_eq!(file.mime_type.as_deref(), Some("image/jpeg"));
            assert_eq!(file.content.len(), 7);
        }
        let empty = directory.join("empty");
        fs::write(&empty, []).unwrap();
        let large = directory.join("large");
        fs::write(&large, vec![0; MAX_FILE_BYTES + 1]).unwrap();
        let exact = directory.join("exact");
        fs::write(&exact, vec![0; MAX_FILE_BYTES]).unwrap();
        assert!(load_outgoing_file(&empty.to_string_lossy()).is_err());
        assert!(load_outgoing_file(&large.to_string_lossy())
            .unwrap_err()
            .contains("65536"));
        assert_eq!(
            load_outgoing_file(&exact.to_string_lossy())
                .unwrap()
                .content
                .len(),
            MAX_FILE_BYTES
        );
        assert!(load_outgoing_file(&directory.to_string_lossy())
            .unwrap_err()
            .contains("not a regular file"));
        assert!(load_outgoing_file(&directory.join("missing").to_string_lossy()).is_err());
        assert_eq!(
            outgoing_name(Path::new("/home/someone/private/dir/a\u{1b}[31mb.png")).as_deref(),
            Some("a[31mb.png")
        );
        let long = format!("{}é.bin", "x".repeat(254));
        let trimmed = outgoing_name(Path::new(&long)).unwrap();
        assert!(trimmed.len() <= 255 && trimmed.starts_with("xxx"));
        for path in [photo, empty, large, exact] {
            fs::remove_file(path).unwrap();
        }
        fs::remove_dir(directory).unwrap();
    }

    #[tokio::test]
    async fn failed_file_write_stops_the_train_without_resending() {
        let output = ui::Output::plain(false);
        let key = SigningKey::from_bytes(&[0x24; 32]);
        let file = FilePayload {
            file_name: Some("a.bin".into()),
            mime_type: Some("application/octet-stream".into()),
            content: (0..5000).map(|_| rand::random()).collect(),
        };
        let (frames, _, _) = file_frames(&file, [3; 8], &key, FILE_WRITE_LIMIT).unwrap();
        assert!(frames.len() > 5);
        let link = TestLink {
            writes: Default::default(),
            fail_after: 4,
        };
        let writer = LinkWriter::Test(&link);
        assert_eq!(writer.file_limit(), Some(FILE_WRITE_LIMIT));
        let result = send_frames(&writer, frames.clone(), true, &output).await;
        assert!(result.unwrap_err().is::<LinkFailure>());
        assert_eq!(*link.writes.borrow(), frames[..4].to_vec());
    }

    #[test]
    fn signed_file_over_old_sixteen_kib_limit_is_saved_after_full_assembly() {
        use ed25519_dalek::Signer;
        use std::fs;
        let directory = std::env::temp_dir().join(format!(
            "chatt3r-large-rx-test-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        fs::create_dir(&directory).unwrap();
        let key = SigningKey::from_bytes(&[0x42; 32]);
        let noise = [9; 32];
        let sender = protocol::peer_id(&noise);
        let timestamp = now_ms();
        let mut receiver = Receiver::new([8; 8]);
        receiver.incoming_files = Some(IncomingFiles::new(&directory).unwrap());
        let output = ui::Output::plain(false);
        let mut announce = Packet::new(
            ANNOUNCE,
            sender,
            timestamp,
            protocol::announcement("iphone", &noise, &key.verifying_key()).unwrap(),
        );
        announce.sign(&key).unwrap();
        for frame in protocol::frames(&announce, 128).unwrap() {
            receiver.receive(&frame, &output).unwrap();
        }
        let content = vec![0x47; 21_500];
        let tlv = bitchat_poc::file_packet::FilePayload {
            file_name: Some("../../not-a-path".into()),
            mime_type: Some("application/octet-stream".into()),
            content: content.clone(),
        }
        .encode()
        .unwrap();
        let mut wire = vec![2, 0x22, 7];
        wire.extend(timestamp.to_be_bytes());
        wire.push(2); // signed, public, no compression on the synthetic outer frame
        wire.extend((tlv.len() as u32).to_be_bytes());
        wire.extend(sender);
        wire.extend(tlv);
        wire.extend([0; 64]);
        let signature = key
            .sign(&FileWire::parse(&wire).unwrap().signing_bytes())
            .to_bytes();
        let signature_start = wire.len() - 64;
        wire[signature_start..].copy_from_slice(&signature);
        assert!(wire.len() > 16 * 1024);
        let chunks: Vec<_> = wire.chunks(469).collect();
        assert_eq!(chunks.len(), 47); // stock-sized chunks, includes TLV and signed v2 overhead
        for (index, chunk) in chunks.iter().enumerate() {
            let mut payload = vec![0x33; 8];
            payload.extend((index as u16).to_be_bytes());
            payload.extend((chunks.len() as u16).to_be_bytes());
            payload.push(0x22);
            payload.extend_from_slice(chunk);
            let fragment = Packet::new(FRAGMENT, sender, timestamp, payload)
                .encode()
                .unwrap();
            receiver.receive(&fragment, &output).unwrap();
        }
        let mut entries = fs::read_dir(&directory).unwrap();
        let saved = entries.next().unwrap().unwrap().path();
        assert!(entries.next().is_none());
        assert_eq!(fs::read(&saved).unwrap(), content);
        fs::remove_file(saved).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn terminal_controls_are_escaped() {
        assert_eq!(display("a\x1b[31m\n"), "a\\u{1b}[31m\\n");
    }
}
