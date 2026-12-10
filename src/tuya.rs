//! Native Tuya local-LAN client (protocol 3.3, 3.4 and 3.5) — a from-scratch
//! Rust implementation of what `tinytuya` does, restricted to the two things
//! this project needs: read the datapoints (DPS) and switch a relay.
//!
//! WIRE FORMATS (all integers big-endian)
//! ---------------------------------------
//! 55AA frame (3.3 / 3.4):
//!   prefix 0x000055AA | seq u32 | cmd u32 | len u32 | payload | crc u32 (3.3)
//!   or 32-byte HMAC-SHA256 (3.4) | suffix 0x0000AA55
//!   `len` counts payload + trailer (crc/hmac + suffix).  Frames from the
//!   device carry a 4-byte return code at the start of `payload`.
//!
//! 6699 frame (3.5):
//!   prefix 0x00006699 | reserved u16 | seq u32 | cmd u32 | len u32 |
//!   iv[12] | AES-GCM ciphertext | tag[16] | suffix 0x00009966
//!   `len` counts iv + ciphertext + tag.  AAD = bytes 4..18 (reserved..len).
//!
//! ENCRYPTION
//!   3.3: AES-128-ECB (PKCS7) with the device local key; CRC32 trailer.
//!   3.4: session key negotiation (cmd 3/4/5), then AES-128-ECB + HMAC-SHA256.
//!   3.5: same negotiation, session key derived with AES-GCM; frames are GCM.
//!
//! SESSION KEY NEGOTIATION (3.4 / 3.5)
//!   1. client -> cmd 3: local_nonce[16]                 (under the *real* key)
//!   2. device -> cmd 4: remote_nonce[16] | HMAC(key, local_nonce)[32]
//!   3. client -> cmd 5: HMAC(key, remote_nonce)[32]
//!   4. session_key = Enc_real_key(local_nonce XOR remote_nonce)
//!        3.4: AES-ECB, no padding;   3.5: AES-GCM(iv = local_nonce[..12]), first 16 ct bytes.
//!
//! Every call opens a fresh TCP connection (the plug's v3.5 firmware gets
//! unreliable on long-lived sockets — see the original battery_guard notes).

use aes::cipher::{generic_array::GenericArray, BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes128;
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes128Gcm, Nonce};
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use std::fmt;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

pub const CMD_SESS_KEY_START: u32 = 3;
pub const CMD_SESS_KEY_RESP: u32 = 4;
pub const CMD_SESS_KEY_FINISH: u32 = 5;
pub const CMD_CONTROL: u32 = 7;
pub const CMD_STATUS: u32 = 8;
pub const CMD_HEARTBEAT: u32 = 9;
pub const CMD_DP_QUERY: u32 = 0x0a;
pub const CMD_CONTROL_NEW: u32 = 0x0d;
pub const CMD_DP_QUERY_NEW: u32 = 0x10;
pub const CMD_UPDATE_DPS: u32 = 0x12;

const PREFIX_55AA: u32 = 0x0000_55AA;
const SUFFIX_55AA: u32 = 0x0000_AA55;
const PREFIX_6699: u32 = 0x0000_6699;
const SUFFIX_6699: u32 = 0x0000_9966;
const MAX_FRAME: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    V33,
    V34,
    V35,
}

impl Version {
    pub fn label(self) -> &'static str {
        match self {
            Version::V33 => "3.3",
            Version::V34 => "3.4",
            Version::V35 => "3.5",
        }
    }
    /// "3.x" + 12 zero bytes — prepended to the plaintext of most commands.
    fn header(self) -> [u8; 15] {
        let mut h = [0u8; 15];
        h[..3].copy_from_slice(self.label().as_bytes());
        h
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TuyaError {
    /// TCP connect / read / write failure (message from the OS).
    Io(String),
    /// The overall time budget was exhausted.
    Timeout,
    /// Frame malformed, bad checksum, unexpected command...
    Protocol(String),
    /// Decrypt / authentication failure — almost always a wrong local key or protocol version.
    Auth(String),
    /// Device answered with an error JSON.
    Device(String),
}

impl TuyaError {
    /// Stable code from `errcodes::TABLE`; included in every displayed error so logs are searchable.
    pub fn code(&self) -> &'static str {
        match self {
            TuyaError::Io(_) => "BT-P101",
            TuyaError::Timeout => "BT-P102",
            TuyaError::Auth(_) => "BT-P103",
            TuyaError::Protocol(_) => "BT-P104",
            TuyaError::Device(_) => "BT-P105",
        }
    }
}

impl fmt::Display for TuyaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let c = self.code();
        match self {
            TuyaError::Io(s) => write!(f, "[{c}] network error: {s}"),
            TuyaError::Timeout => write!(f, "[{c}] timed out"),
            TuyaError::Protocol(s) => write!(f, "[{c}] protocol error: {s}"),
            TuyaError::Auth(s) => write!(f, "[{c}] authentication/decrypt failed ({s}) — check local_key and protocol_version"),
            TuyaError::Device(s) => write!(f, "[{c}] device error: {s}"),
        }
    }
}
impl std::error::Error for TuyaError {}

fn io_err(e: std::io::Error) -> TuyaError {
    match e.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => TuyaError::Timeout,
        _ => TuyaError::Io(e.to_string()),
    }
}

// ───────────────────────────── primitives ─────────────────────────────

/// CRC-32 (IEEE 802.3, reflected, poly 0xEDB88320) — what `binascii.crc32` returns.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("hmac accepts any key length");
    m.update(data);
    m.finalize().into_bytes().into()
}

pub fn ecb_encrypt(key: &[u8; 16], data: &[u8], pad: bool) -> Vec<u8> {
    let c = Aes128::new(GenericArray::from_slice(key));
    let mut buf = data.to_vec();
    if pad {
        let n = 16 - buf.len() % 16;
        buf.extend(std::iter::repeat(n as u8).take(n));
    }
    debug_assert!(buf.len() % 16 == 0);
    for chunk in buf.chunks_exact_mut(16) {
        c.encrypt_block(GenericArray::from_mut_slice(chunk));
    }
    buf
}

pub fn ecb_decrypt(key: &[u8; 16], data: &[u8], unpad: bool) -> Result<Vec<u8>, TuyaError> {
    if data.is_empty() || data.len() % 16 != 0 {
        return Err(TuyaError::Auth(format!("ciphertext length {} is not a multiple of 16", data.len())));
    }
    let c = Aes128::new(GenericArray::from_slice(key));
    let mut buf = data.to_vec();
    for chunk in buf.chunks_exact_mut(16) {
        c.decrypt_block(GenericArray::from_mut_slice(chunk));
    }
    if unpad {
        let n = *buf.last().unwrap() as usize;
        if n == 0 || n > 16 || n > buf.len() || buf[buf.len() - n..].iter().any(|&b| b as usize != n) {
            return Err(TuyaError::Auth("bad PKCS7 padding".into()));
        }
        buf.truncate(buf.len() - n);
    }
    Ok(buf)
}

/// Returns ciphertext || 16-byte tag.
pub fn gcm_encrypt(key: &[u8; 16], iv: &[u8; 12], aad: &[u8], pt: &[u8]) -> Vec<u8> {
    let c = Aes128Gcm::new_from_slice(key).expect("16-byte key");
    c.encrypt(Nonce::from_slice(iv), Payload { msg: pt, aad }).expect("gcm encrypt")
}

pub fn gcm_decrypt(key: &[u8; 16], iv: &[u8], aad: &[u8], ct_tag: &[u8]) -> Result<Vec<u8>, TuyaError> {
    if iv.len() != 12 || ct_tag.len() < 16 {
        return Err(TuyaError::Protocol("short GCM frame".into()));
    }
    let c = Aes128Gcm::new_from_slice(key).expect("16-byte key");
    c.decrypt(Nonce::from_slice(iv), Payload { msg: ct_tag, aad })
        .map_err(|_| TuyaError::Auth("GCM tag mismatch".into()))
}

/// Cryptographically secure random bytes from the OS.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
        let st = BCryptGenRandom(std::ptr::null_mut(), out.as_mut_ptr(), N as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG);
        if st != 0 {
            fallback_random(&mut out);
        }
    }
    #[cfg(not(windows))]
    {
        match std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut out)) {
            Ok(()) => {}
            Err(_) => fallback_random(&mut out),
        }
    }
    out
}

fn fallback_random(out: &mut [u8]) {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    for (i, b) in out.iter_mut().enumerate() {
        let mut h = RandomState::new().build_hasher();
        h.write_usize(i);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        *b = h.finish() as u8;
    }
}

// ───────────────────────────── framing ─────────────────────────────

pub fn encode_55aa(seq: u32, cmd: u32, payload: &[u8], hmac_key: Option<&[u8]>) -> Vec<u8> {
    let trailer = if hmac_key.is_some() { 32 + 4 } else { 4 + 4 };
    let mut f = Vec::with_capacity(16 + payload.len() + trailer);
    f.extend_from_slice(&PREFIX_55AA.to_be_bytes());
    f.extend_from_slice(&seq.to_be_bytes());
    f.extend_from_slice(&cmd.to_be_bytes());
    f.extend_from_slice(&((payload.len() + trailer) as u32).to_be_bytes());
    f.extend_from_slice(payload);
    match hmac_key {
        Some(k) => {
            let mac = hmac_sha256(k, &f);
            f.extend_from_slice(&mac);
        }
        None => {
            let c = crc32(&f);
            f.extend_from_slice(&c.to_be_bytes());
        }
    }
    f.extend_from_slice(&SUFFIX_55AA.to_be_bytes());
    f
}

pub fn encode_6699(seq: u32, cmd: u32, plaintext: &[u8], key: &[u8; 16], iv: &[u8; 12]) -> Vec<u8> {
    let len = 12 + plaintext.len() + 16;
    let mut f = Vec::with_capacity(18 + len + 4);
    f.extend_from_slice(&PREFIX_6699.to_be_bytes());
    f.extend_from_slice(&0u16.to_be_bytes());
    f.extend_from_slice(&seq.to_be_bytes());
    f.extend_from_slice(&cmd.to_be_bytes());
    f.extend_from_slice(&(len as u32).to_be_bytes());
    let ct_tag = gcm_encrypt(key, iv, &f[4..18], plaintext);
    f.extend_from_slice(iv);
    f.extend_from_slice(&ct_tag);
    f.extend_from_slice(&SUFFIX_6699.to_be_bytes());
    f
}

#[derive(Debug, Clone)]
pub struct Frame {
    pub seq: u32,
    pub cmd: u32,
    pub retcode: u32,
    /// 55AA: raw (still encrypted) payload after the return code.
    /// 6699: decrypted plaintext after the return code.
    pub payload: Vec<u8>,
    /// CRC / HMAC / GCM-tag verified.
    pub auth_ok: bool,
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Given the first bytes of a frame, how many bytes does the whole frame occupy?
pub fn frame_total_len(head: &[u8]) -> Result<usize, TuyaError> {
    if head.len() < 4 {
        return Err(TuyaError::Protocol("short header".into()));
    }
    match be32(head) {
        PREFIX_55AA if head.len() >= 16 => {
            let l = be32(&head[12..16]) as usize;
            if l > MAX_FRAME { return Err(TuyaError::Protocol(format!("absurd frame length {l}"))); }
            Ok(16 + l)
        }
        PREFIX_6699 if head.len() >= 18 => {
            let l = be32(&head[14..18]) as usize;
            if l > MAX_FRAME { return Err(TuyaError::Protocol(format!("absurd frame length {l}"))); }
            Ok(18 + l + 4)
        }
        PREFIX_55AA | PREFIX_6699 => Err(TuyaError::Protocol("short header".into())),
        p => Err(TuyaError::Protocol(format!("bad frame prefix {p:08X}"))),
    }
}

/// Decode one complete frame.  `hmac_key` is the HMAC key for 3.4 55AA frames
/// (None for 3.3 = CRC32); `gcm_key` is used for 6699 frames.
pub fn decode_frame(buf: &[u8], hmac_key: Option<&[u8]>, gcm_key: &[u8; 16]) -> Result<Frame, TuyaError> {
    let total = frame_total_len(buf)?;
    if buf.len() < total {
        return Err(TuyaError::Protocol("truncated frame".into()));
    }
    let buf = &buf[..total];
    match be32(buf) {
        PREFIX_55AA => {
            let seq = be32(&buf[4..8]);
            let cmd = be32(&buf[8..12]);
            let tl = if hmac_key.is_some() { 32 } else { 4 };
            if total < 16 + 4 + tl + 4 {
                return Err(TuyaError::Protocol("55AA frame too short".into()));
            }
            let body_end = total - 4 - tl;
            let auth_ok = match hmac_key {
                Some(k) => hmac_sha256(k, &buf[..body_end])[..] == buf[body_end..body_end + 32],
                None => crc32(&buf[..body_end]) == be32(&buf[body_end..body_end + 4]),
            };
            let retcode = be32(&buf[16..20]);
            Ok(Frame { seq, cmd, retcode, payload: buf[20..body_end].to_vec(), auth_ok })
        }
        PREFIX_6699 => {
            let seq = be32(&buf[6..10]);
            let cmd = be32(&buf[10..14]);
            let iv = &buf[18..30];
            let ct_tag = &buf[30..total - 4];
            let pt = gcm_decrypt(gcm_key, iv, &buf[4..18], ct_tag)?;
            // 6699 frames: the 4-byte return code is optional (tinytuya applies the same rule).
            // Present iff the plaintext does not start with '{' but has '{' at offset 4;
            // an all-zero 4-byte body is a bare ack; a 52-byte key-negotiation reply carries one.
            // Key-negotiation replies are binary (random nonce): decide by length only, never by content.
            let has_ret = if cmd == CMD_SESS_KEY_RESP {
                pt.len() == 52
            } else {
                (pt.len() >= 5 && pt[0] != b'{' && pt[4] == b'{') || (pt.len() == 4 && pt.iter().all(|&b| b == 0))
            };
            if has_ret {
                Ok(Frame { seq, cmd, retcode: be32(&pt[..4]), payload: pt[4..].to_vec(), auth_ok: true })
            } else {
                Ok(Frame { seq, cmd, retcode: 0, payload: pt, auth_ok: true })
            }
        }
        p => Err(TuyaError::Protocol(format!("bad frame prefix {p:08X}"))),
    }
}

// ───────────────────────────── device / session ─────────────────────────────

/// Parsed datapoints: `{"1": true, "18": 283, ...}`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dps(pub serde_json::Map<String, Value>);

impl Dps {
    pub fn get_bool(&self, dp: &str) -> Option<bool> {
        self.0.get(dp).and_then(|v| v.as_bool())
    }
    pub fn get_i64(&self, dp: &str) -> Option<i64> {
        self.0.get(dp).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
    }
    pub fn merge(&mut self, other: Dps) {
        for (k, v) in other.0 {
            self.0.insert(k, v);
        }
    }
}

#[derive(Clone, Debug)]
pub struct Device {
    pub addr: String, // "ip" or "ip:port"
    pub port: u16,
    pub id: String,
    pub key: [u8; 16],
    pub version: Version,
    /// Connect timeout and per-read cap.
    pub io_timeout: Duration,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn json_escape(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

struct Session {
    stream: TcpStream,
    ver: Version,
    /// Real key until a 3.4/3.5 session key has been negotiated.
    key: [u8; 16],
    seq: u32,
    deadline: Instant,
}

fn no_header_cmd(cmd: u32) -> bool {
    matches!(cmd, CMD_DP_QUERY | CMD_DP_QUERY_NEW | CMD_UPDATE_DPS | CMD_HEARTBEAT
        | CMD_SESS_KEY_START | CMD_SESS_KEY_RESP | CMD_SESS_KEY_FINISH | 0x40)
}

impl Session {
    fn remaining(&self) -> Result<Duration, TuyaError> {
        let r = self.deadline.saturating_duration_since(Instant::now());
        if r < Duration::from_millis(5) { Err(TuyaError::Timeout) } else { Ok(r) }
    }

    fn open(dev: &Device, deadline: Instant) -> Result<Session, TuyaError> {
        let target = if dev.addr.contains(':') { format!("[{}]:{}", dev.addr, dev.port) } else { format!("{}:{}", dev.addr, dev.port) };
        let sa: SocketAddr = target
            .to_socket_addrs()
            .map_err(|e| TuyaError::Io(format!("bad address {target}: {e}")))?
            .next()
            .ok_or_else(|| TuyaError::Io(format!("cannot resolve {target}")))?;
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem < Duration::from_millis(5) { return Err(TuyaError::Timeout); }
        let stream = TcpStream::connect_timeout(&sa, rem.min(dev.io_timeout)).map_err(io_err)?;
        let _ = stream.set_nodelay(true);
        let mut s = Session { stream, ver: dev.version, key: dev.key, seq: 1, deadline };
        if dev.version != Version::V33 {
            s.negotiate(dev)?;
        }
        Ok(s)
    }

    fn send(&mut self, cmd: u32, data: &[u8]) -> Result<(), TuyaError> {
        let mut plain = Vec::with_capacity(data.len() + 15);
        if self.ver != Version::V33 && !no_header_cmd(cmd) {
            plain.extend_from_slice(&self.ver.header());
        }
        plain.extend_from_slice(data);
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        let frame = match self.ver {
            Version::V33 => {
                let mut enc = ecb_encrypt(&self.key, &plain, true);
                if !no_header_cmd(cmd) {
                    let mut with_hdr = Vec::with_capacity(15 + enc.len());
                    with_hdr.extend_from_slice(&Version::V33.header());
                    with_hdr.extend_from_slice(&enc);
                    enc = with_hdr;
                }
                encode_55aa(seq, cmd, &enc, None)
            }
            Version::V34 => {
                let enc = ecb_encrypt(&self.key, &plain, true);
                encode_55aa(seq, cmd, &enc, Some(&self.key))
            }
            Version::V35 => encode_6699(seq, cmd, &plain, &self.key, &random_bytes::<12>()),
        };
        let rem = self.remaining()?;
        let _ = self.stream.set_write_timeout(Some(rem));
        self.stream.write_all(&frame).map_err(io_err)
    }

    fn read_exact_deadline(&mut self, buf: &mut [u8]) -> Result<(), TuyaError> {
        let mut got = 0;
        while got < buf.len() {
            let rem = self.remaining()?;
            let _ = self.stream.set_read_timeout(Some(rem));
            match self.stream.read(&mut buf[got..]) {
                Ok(0) => return Err(TuyaError::Io("connection closed by device".into())),
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(io_err(e)),
            }
        }
        Ok(())
    }

    /// Read and verify one frame.  Resyncs on garbage before the prefix.
    fn recv_frame(&mut self) -> Result<Frame, TuyaError> {
        // Hunt for a prefix, one byte at a time, within a small garbage allowance.
        let mut head = [0u8; 4];
        self.read_exact_deadline(&mut head)?;
        let mut skipped = 0;
        loop {
            let p = be32(&head);
            if p == PREFIX_55AA || p == PREFIX_6699 {
                break;
            }
            skipped += 1;
            if skipped > 64 {
                return Err(TuyaError::Protocol("no frame prefix found in stream".into()));
            }
            head.copy_within(1.., 0);
            self.read_exact_deadline(&mut head[3..4])?;
        }
        let hdr_len = if be32(&head) == PREFIX_55AA { 16 } else { 18 };
        let mut buf = vec![0u8; hdr_len];
        buf[..4].copy_from_slice(&head);
        self.read_exact_deadline(&mut buf[4..hdr_len])?;
        let total = frame_total_len(&buf)?;
        buf.resize(total, 0);
        self.read_exact_deadline(&mut buf[hdr_len..total])?;
        let hmac_key = if self.ver == Version::V34 { Some(self.key) } else { None };
        decode_frame(&buf, hmac_key.as_ref().map(|k| &k[..]), &self.key)
    }

    /// Turn a received frame into plaintext application data (JSON bytes).
    fn frame_plaintext(&self, f: &Frame) -> Result<Vec<u8>, TuyaError> {
        let mut data = f.payload.clone();
        match self.ver {
            Version::V33 => {
                if data.starts_with(b"3.3") && data.len() >= 15 {
                    data.drain(..15);
                }
                if data.is_empty() {
                    return Ok(data);
                }
                if data.first() == Some(&b'{') {
                    return Ok(data); // already plaintext (error strings)
                }
                data = ecb_decrypt(&self.key, &data, true)?;
            }
            Version::V34 => {
                if data.is_empty() {
                    return Ok(data);
                }
                data = ecb_decrypt(&self.key, &data, true)?;
                if data.starts_with(b"3.4") && data.len() >= 15 {
                    data.drain(..15);
                }
            }
            Version::V35 => {
                if data.starts_with(b"3.5") && data.len() >= 15 {
                    data.drain(..15);
                }
            }
        }
        Ok(data)
    }

    fn negotiate(&mut self, dev: &Device) -> Result<(), TuyaError> {
        let real = dev.key;
        let local_nonce = random_bytes::<16>();
        self.key = real;
        self.send(CMD_SESS_KEY_START, &local_nonce)?;
        let f = self.recv_frame()?;
        if f.cmd != CMD_SESS_KEY_RESP {
            return Err(TuyaError::Protocol(format!("expected session-key response, got cmd {}", f.cmd)));
        }
        if self.ver == Version::V34 && !f.auth_ok {
            return Err(TuyaError::Auth("HMAC mismatch on session-key response".into()));
        }
        let payload = if self.ver == Version::V34 {
            ecb_decrypt(&real, &f.payload, true)?
        } else {
            f.payload.clone()
        };
        if payload.len() < 48 {
            return Err(TuyaError::Protocol(format!("session-key response too short ({} bytes)", payload.len())));
        }
        let remote_nonce = &payload[..16];
        if hmac_sha256(&real, &local_nonce)[..] != payload[16..48] {
            return Err(TuyaError::Auth("session-key HMAC check failed".into()));
        }
        let fin = hmac_sha256(&real, remote_nonce);
        self.send(CMD_SESS_KEY_FINISH, &fin)?;

        let mut x = [0u8; 16];
        for i in 0..16 {
            x[i] = local_nonce[i] ^ remote_nonce[i];
        }
        self.key = match self.ver {
            Version::V34 => {
                let e = ecb_encrypt(&real, &x, false);
                let mut k = [0u8; 16];
                k.copy_from_slice(&e[..16]);
                k
            }
            _ => {
                let mut iv = [0u8; 12];
                iv.copy_from_slice(&local_nonce[..12]);
                let ct = gcm_encrypt(&real, &iv, &[], &x);
                let mut k = [0u8; 16];
                k.copy_from_slice(&ct[..16]);
                k
            }
        };
        Ok(())
    }

    /// Parse JSON application data into datapoints, if it contains any.
    fn dps_from_json(data: &[u8]) -> Result<Option<Dps>, TuyaError> {
        if data.is_empty() {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(data);
        let v: Value = serde_json::from_str(&text)
            .map_err(|_| TuyaError::Auth(format!("payload is not JSON after decrypt ({} bytes)", data.len())))?;
        if let Some(d) = v.get("dps").and_then(|d| d.as_object()) {
            return Ok(Some(Dps(d.clone())));
        }
        if let Some(d) = v.get("data").and_then(|d| d.get("dps")).and_then(|d| d.as_object()) {
            return Ok(Some(Dps(d.clone())));
        }
        let lower = text.to_ascii_lowercase();
        if lower.contains("data unvalid") || lower.contains("json obj data unvalid") {
            return Err(TuyaError::Device("data unvalid".into()));
        }
        if v.get("Error").is_some() || v.get("Err").is_some() || v.get("errorCode").is_some() {
            return Err(TuyaError::Device(text.into_owned()));
        }
        Ok(None)
    }
}

impl Device {
    pub fn new(ip: &str, port: u16, id: &str, key: &str, version: Version, io_timeout: Duration) -> Result<Device, String> {
        let kb = key.as_bytes();
        if kb.len() != 16 {
            return Err(format!("local key must be exactly 16 characters (got {})", kb.len()));
        }
        let mut k = [0u8; 16];
        k.copy_from_slice(kb);
        Ok(Device { addr: ip.to_string(), port, id: id.to_string(), key: k, version, io_timeout })
    }

    /// Read all datapoints.  `budget` bounds the TOTAL time (connect + handshake + query).
    pub fn status(&self, budget: Duration) -> Result<Dps, TuyaError> {
        let deadline = Instant::now() + budget;
        let mut s = Session::open(self, deadline)?;
        self.status_on(&mut s, false)
    }

    fn status_on(&self, s: &mut Session, device22: bool) -> Result<Dps, TuyaError> {
        let id = json_escape(&self.id);
        match (self.version, device22) {
            (Version::V33, false) => {
                let q = format!("{{\"gwId\":{id},\"devId\":{id},\"uid\":{id},\"t\":\"{}\"}}", now_secs());
                s.send(CMD_DP_QUERY, q.as_bytes())?;
            }
            (Version::V33, true) => {
                // "device22" firmware: status needs CONTROL_NEW with the DP list.
                let q = format!(
                    "{{\"devId\":{id},\"uid\":{id},\"t\":\"{}\",\"dps\":{{\"1\":null,\"17\":null,\"18\":null,\"19\":null,\"20\":null}}}}",
                    now_secs()
                );
                s.send(CMD_CONTROL_NEW, q.as_bytes())?;
            }
            _ => s.send(CMD_DP_QUERY_NEW, b"{}")?,
        }
        // Collect frames until one carries DPS (status pushes count too).
        let mut empty_replies = 0;
        loop {
            let f = s.recv_frame()?;
            if !f.auth_ok && self.version != Version::V33 {
                return Err(TuyaError::Auth("frame authentication failed".into()));
            }
            let data = s.frame_plaintext(&f)?;
            match Session::dps_from_json(&data) {
                Ok(Some(d)) => return Ok(d),
                Ok(None) => {
                    empty_replies += 1;
                    if empty_replies > 4 {
                        return Err(TuyaError::Protocol("no datapoints in reply".into()));
                    }
                }
                Err(TuyaError::Device(m)) if m == "data unvalid" && self.version == Version::V33 && !device22 => {
                    // Reconnect and retry once in device22 mode (same overall deadline).
                    let mut s2 = Session::open(self, s.deadline)?;
                    return self.status_on(&mut s2, true);
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Switch relay `dp` ON/OFF.  Returns Ok once the device acknowledges (or
    /// pushes a status showing the new value).  Callers should verify with `status()`.
    pub fn set_switch(&self, dp: &str, on: bool, budget: Duration) -> Result<(), TuyaError> {
        let deadline = Instant::now() + budget;
        let mut s = Session::open(self, deadline)?;
        let id = json_escape(&self.id);
        let val = if on { "true" } else { "false" };
        let dpk = json_escape(dp);
        let (cmd, body) = match self.version {
            Version::V33 => (
                CMD_CONTROL,
                format!("{{\"devId\":{id},\"uid\":{id},\"t\":\"{}\",\"dps\":{{{dpk}:{val}}}}}", now_secs()),
            ),
            _ => (
                CMD_CONTROL_NEW,
                format!("{{\"protocol\":5,\"t\":{},\"data\":{{\"dps\":{{{dpk}:{val}}}}}}}", now_secs()),
            ),
        };
        s.send(cmd, body.as_bytes())?;
        for _ in 0..6 {
            let f = s.recv_frame()?;
            if !f.auth_ok && self.version != Version::V33 {
                return Err(TuyaError::Auth("frame authentication failed".into()));
            }
            if f.cmd == CMD_CONTROL || f.cmd == CMD_CONTROL_NEW {
                return if f.retcode == 0 {
                    Ok(())
                } else {
                    Err(TuyaError::Device(format!("control rejected, retcode {}", f.retcode)))
                };
            }
            if f.cmd == CMD_STATUS {
                if let Ok(Some(d)) = Session::dps_from_json(&s.frame_plaintext(&f)?) {
                    if d.get_bool(dp) == Some(on) {
                        return Ok(());
                    }
                }
            }
        }
        Err(TuyaError::Protocol("no acknowledgement for control command".into()))
    }
}

/// Try 3.5, 3.4, 3.3 (in that order) and return the first version that yields
/// datapoints, together with them.
pub fn probe_version(base: &Device, per_try: Duration) -> Option<(Version, Dps)> {
    for v in [Version::V35, Version::V34, Version::V33] {
        let mut d = base.clone();
        d.version = v;
        if let Ok(dps) = d.status(per_try) {
            return Some((v, dps));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn hmac_rfc4231_case2() {
        // RFC 4231 test case 2: key "Jefe", data "what do ya want for nothing?"
        let m = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex(&m),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

    #[test]
    fn ecb_roundtrip_and_fips_vector() {
        // FIPS-197 appendix C.1: key 000102..0f, pt 00112233..ff -> 69c4e0d86a7b0430d8cdb78070b4c55a
        let key: [u8; 16] = core::array::from_fn(|i| i as u8);
        let pt: Vec<u8> = (0..16).map(|i| (i * 0x11) as u8).collect();
        let ct = ecb_encrypt(&key, &pt, false);
        assert_eq!(hex(&ct), "69c4e0d86a7b0430d8cdb78070b4c55a");
        let enc = ecb_encrypt(&key, b"hello tuya", true);
        assert_eq!(enc.len(), 16);
        assert_eq!(ecb_decrypt(&key, &enc, true).unwrap(), b"hello tuya");
        // exact block -> a whole extra padding block
        assert_eq!(ecb_encrypt(&key, &[7u8; 16], true).len(), 32);
    }

    #[test]
    fn bad_padding_is_auth_error() {
        let key = [1u8; 16];
        let ct = ecb_encrypt(&key, &[0xAAu8; 16], false);
        assert!(matches!(ecb_decrypt(&key, &ct, true), Err(TuyaError::Auth(_))));
    }

    #[test]
    fn frame_55aa_roundtrip_crc_and_hmac() {
        let k = [9u8; 16];
        let f = encode_55aa(7, CMD_DP_QUERY, b"payload!", None);
        assert_eq!(frame_total_len(&f).unwrap(), f.len());
        // device-style frames carry a 4-byte retcode; build one by hand
        let mut with_ret = Vec::new();
        with_ret.extend_from_slice(&0u32.to_be_bytes());
        with_ret.extend_from_slice(b"abcd");
        let g = encode_55aa(8, CMD_STATUS, &with_ret, None);
        let d = decode_frame(&g, None, &k).unwrap();
        assert!(d.auth_ok);
        assert_eq!((d.seq, d.cmd, d.retcode, d.payload.as_slice()), (8, CMD_STATUS, 0, &b"abcd"[..]));
        let h = encode_55aa(9, CMD_STATUS, &with_ret, Some(&k));
        let d = decode_frame(&h, Some(&k), &k).unwrap();
        assert!(d.auth_ok);
        // flip a payload byte -> checksum fails but frame still parses
        let mut bad = g.clone();
        bad[21] ^= 0xFF;
        assert!(!decode_frame(&bad, None, &k).unwrap().auth_ok);
        let mut bad = h.clone();
        bad[21] ^= 0xFF;
        assert!(!decode_frame(&bad, Some(&k), &k).unwrap().auth_ok);
    }

    #[test]
    fn frame_6699_roundtrip_and_tamper() {
        let k = [3u8; 16];
        let iv = [5u8; 12];
        let mut pt = 0u32.to_be_bytes().to_vec();
        pt.extend_from_slice(b"{\"dps\":{\"1\":true}}");
        let f = encode_6699(42, CMD_DP_QUERY_NEW, &pt, &k, &iv);
        assert_eq!(frame_total_len(&f).unwrap(), f.len());
        let d = decode_frame(&f, None, &k).unwrap();
        assert_eq!((d.seq, d.cmd, d.retcode), (42, CMD_DP_QUERY_NEW, 0));
        assert_eq!(d.payload, b"{\"dps\":{\"1\":true}}");
        let mut t = f.clone();
        t[35] ^= 1;
        assert!(matches!(decode_frame(&t, None, &k), Err(TuyaError::Auth(_))));
        // header (AAD) tamper
        let mut t = f.clone();
        t[9] ^= 1;
        assert!(decode_frame(&t, None, &k).is_err());
    }

    #[test]
    fn rejects_garbage_prefix_and_huge_len() {
        assert!(frame_total_len(&[1, 2, 3, 4]).is_err());
        let mut f = encode_55aa(1, 1, b"x", None);
        f[12..16].copy_from_slice(&0x00FF_FFFFu32.to_be_bytes());
        assert!(frame_total_len(&f).is_err());
    }

    #[test]
    fn key_length_enforced() {
        assert!(Device::new("1.2.3.4", 6668, "id", "short", Version::V33, Duration::from_secs(1)).is_err());
        assert!(Device::new("1.2.3.4", 6668, "id", "0123456789abcdef", Version::V33, Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn random_bytes_differ() {
        assert_ne!(random_bytes::<16>(), random_bytes::<16>());
    }
}

/// Hostile-input tests: everything a device (or anyone on the LAN who can reach the plug's
/// port or spoof its IP) could send must produce an `Err`, never a panic, hang or huge allocation.
/// With `panic = "unwind"` a panic would be caught upstream, but the goal is that none occurs.
#[cfg(test)]
mod fuzz {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn bytes(&mut self, n: usize) -> Vec<u8> {
            (0..n).map(|_| self.next() as u8).collect()
        }
    }

    fn session(ver: Version) -> Session {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        Session { stream: s, ver, key: *b"0123456789abcdef", seq: 1, deadline: Instant::now() + Duration::from_secs(5) }
    }

    #[test]
    fn random_garbage_never_panics_decoder() {
        let mut r = Rng(0x9E3779B97F4A7C15);
        let key = *b"0123456789abcdef";
        for i in 0..20_000 {
            let n = (r.next() % 300) as usize;
            let mut b = r.bytes(n);
            // make a third of them look like frames so the deeper paths run
            match i % 3 {
                0 if b.len() >= 4 => b[..4].copy_from_slice(&PREFIX_55AA.to_be_bytes()),
                1 if b.len() >= 4 => b[..4].copy_from_slice(&PREFIX_6699.to_be_bytes()),
                _ => {}
            }
            let _ = frame_total_len(&b);
            let _ = decode_frame(&b, None, &key);
            let _ = decode_frame(&b, Some(&key), &key);
        }
    }

    #[test]
    fn bit_flipped_valid_frames_never_panic_and_never_authenticate() {
        let mut r = Rng(42);
        let key = *b"0123456789abcdef";
        let good55 = encode_55aa(7, CMD_STATUS, &[&0u32.to_be_bytes()[..], &ecb_encrypt(&key, b"{\"dps\":{\"1\":true}}", true)].concat(), Some(&key));
        let mut pt = 0u32.to_be_bytes().to_vec();
        pt.extend_from_slice(b"{\"dps\":{\"1\":true}}");
        let good66 = encode_6699(9, CMD_STATUS, &pt, &key, &[7u8; 12]);
        for _ in 0..5_000 {
            for (good, hk) in [(&good55, Some(&key[..])), (&good66, None)] {
                let mut f = good.clone();
                let idx = (r.next() as usize) % f.len();
                f[idx] ^= 1 << (r.next() % 8);
                match decode_frame(&f, hk, &key) {
                    // Only the 4-byte prefix (needed to parse) and the trailing suffix are outside the
                    // authenticated region; flipping anything else must break authentication.
                    Ok(fr) => assert!(!fr.auth_ok || idx < 4 || idx >= f.len() - 4, "tampered frame authenticated (idx {idx} of {})", f.len()),
                    Err(_) => {}
                }
            }
        }
    }

    #[test]
    fn crypto_primitives_reject_garbage() {
        let mut r = Rng(7);
        let key = *b"0123456789abcdef";
        for _ in 0..5_000 {
            let n = (r.next() % 100) as usize;
            let b = r.bytes(n);
            let _ = ecb_decrypt(&key, &b, true);
            let _ = ecb_decrypt(&key, &b, false);
            let iv = [1u8; 12];
            let _ = gcm_decrypt(&key, &iv, &b[..b.len().min(18)], &b);
        }
    }

    #[test]
    fn plaintext_handler_survives_every_version_and_junk() {
        let mut r = Rng(99);
        for ver in [Version::V33, Version::V34, Version::V35] {
            let s = session(ver);
            for _ in 0..3_000 {
                let n = (r.next() % 200) as usize;
                let mut payload = r.bytes(n);
                if r.next() % 4 == 0 && payload.len() > 3 {
                    payload[..3].copy_from_slice(ver.header()[..3].as_ref());
                }
                let f = Frame { seq: 1, cmd: CMD_STATUS, retcode: 0, payload, auth_ok: true };
                let _ = s.frame_plaintext(&f);
            }
        }
    }

    #[test]
    fn dps_parser_handles_hostile_json() {
        let mut r = Rng(5);
        let cases: Vec<Vec<u8>> = vec![
            b"".to_vec(), b"{".to_vec(), b"null".to_vec(), b"[]".to_vec(), b"\"x\"".to_vec(),
            b"{\"dps\":null}".to_vec(), b"{\"dps\":[1,2]}".to_vec(), b"{\"dps\":{\"1\":{\"a\":[]}}}".to_vec(),
            b"{\"dps\":{\"1\":1e999,\"18\":-1e999,\"19\":99999999999999999999999999,\"20\":NaN}}".to_vec(),
            [b"{\"dps\":".as_slice(), &vec![b'['; 100_000], &vec![b']'; 100_000], b"}"].concat(), // deep nesting
            vec![0xFF; 5000], "{\"dps\":{\"1\":\"\u{0}\u{1}\n\"}}".as_bytes().to_vec(),
            format!("{{\"dps\":{{{}}}}}", (0..5000).map(|i| format!("\"{i}\":{i}")).collect::<Vec<_>>().join(",")).into_bytes(),
        ];
        for c in cases.iter().chain((0..2000).map(|_| r.bytes(60)).collect::<Vec<_>>().iter()) {
            if let Ok(Some(d)) = Session::dps_from_json(c) {
                let _ = d.get_bool("1");
                let _ = d.get_i64("18");
                let _ = d.get_i64("19");
            }
        }
        // out-of-range electrics clamp instead of overflowing
        let d = Session::dps_from_json(b"{\"dps\":{\"19\":9223372036854775807,\"20\":-5}}").unwrap().unwrap();
        assert!(crate::plug::to_deci(d.get_i64("19").unwrap_or(0), 1) == 0xFFFE);
        assert!(crate::plug::to_deci(d.get_i64("20").unwrap_or(0), 1) == 0);
    }

    #[test]
    fn absurd_lengths_are_rejected_before_allocation() {
        let mut h = Vec::new();
        h.extend_from_slice(&PREFIX_55AA.to_be_bytes());
        h.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 7]);
        h.extend_from_slice(&0xFFFF_FFF0u32.to_be_bytes());
        assert!(frame_total_len(&h).is_err());
        let mut h = Vec::new();
        h.extend_from_slice(&PREFIX_6699.to_be_bytes());
        h.extend_from_slice(&[0, 0, 0, 0, 0, 1, 0, 0, 0, 7]);
        h.extend_from_slice(&0xFFFF_FFF0u32.to_be_bytes());
        assert!(frame_total_len(&h).is_err());
    }
}
