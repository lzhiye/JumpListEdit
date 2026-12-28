//! Parsing and rebuilding of the `DestList` stream inside Windows jump list
//! files.
//!
//! Layout (verified against the sootmark shell parser and real `.ms` files):
//! header is a version u32 at offset 0 (1 = Win7/8, >= 3 = Win10+), an entry
//! count u32 at offset 4, and reserved bytes 8..32. Entries start at offset
//! 32. For version >= 3 the fixed part of an entry is 128 bytes and every
//! entry ends with a 4-byte trailer; for version 1 the fixed part is 112
//! bytes with no trailer. Inside the fixed part:
//!   8..24   volume droid, 24..40 file droid, 40..56 volume birth droid,
//!   56..72 file birth droid, 72..88 host name (ASCII, NUL padded),
//!   88..92  entry number (u32; also the hex name of the item's `.lnk`
//!           stream), 100..108 last-used time (FILETIME),
//!   108..112 pin flag (u32::MAX = not pinned), 116..120 interaction count
//!   (version >= 3 only).
//! After the fixed part: the path length in UTF-16 code units (u16), then
//! the UTF-16LE path (no NUL terminator), then the trailer.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone)]
pub struct Entry {
    pub fixed: Vec<u8>,
    pub path: String,
    pub trailer: Vec<u8>,
}

#[derive(Clone)]
pub struct DestList {
    pub version: u32,
    pub reserved: Vec<u8>,
    pub entries: Vec<Entry>,
}

fn u16_at(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

impl DestList {
    pub fn parse(data: &[u8]) -> Result<Self, String> {
        if data.len() < 32 {
            return Err("DestList stream too short".into());
        }
        let version = u32_at(data, 0);
        let count = u32_at(data, 4) as usize;
        let reserved = data[8..32].to_vec();
        // Two trailer layouts exist for version >= 3:
        //   Fixed4 — a 4-byte trailer after the path (classic Win10 v3/v4);
        //   Block  — a u32 "extra block size" after the path plus that many
        //            bytes of serialized property store (newer Win11 v6).
        // Try both; prefer the one that consumes the stream exactly.
        if version >= 3 {
            if let Some((entries, pos)) = try_parse(data, version, count, Trailer::Fixed4) {
                if pos == data.len() {
                    return Ok(DestList {
                        version,
                        reserved,
                        entries,
                    });
                }
            }
            if let Some((entries, pos)) = try_parse(data, version, count, Trailer::Block) {
                if pos == data.len() {
                    return Ok(DestList {
                        version,
                        reserved,
                        entries,
                    });
                }
            }
            // Best effort: accept the Fixed4 result even if it leaves
            // trailing bytes (better than refusing to parse at all).
            if let Some((entries, _)) = try_parse(data, version, count, Trailer::Fixed4) {
                return Ok(DestList {
                    version,
                    reserved,
                    entries,
                });
            }
            return Err("DestList parse failed (no consistent layout)".into());
        }
        match try_parse(data, version, count, Trailer::None) {
            Some((entries, _)) => Ok(DestList {
                version,
                reserved,
                entries,
            }),
            None => Err("DestList parse failed".into()),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Trailer {
    None,
    Fixed4,
    Block,
}

fn try_parse(
    data: &[u8],
    version: u32,
    count: usize,
    trailer: Trailer,
) -> Option<(Vec<Entry>, usize)> {
    let path_at = if version >= 3 { 128 } else { 112 };
    let mut pos = 32usize;
    let mut entries = Vec::with_capacity(count.min(4096));
    for i in 0..count {
        if pos + path_at + 2 > data.len() {
            return None;
        }
        let fixed = data[pos..pos + path_at].to_vec();
        let chars = u16_at(data, pos + path_at) as usize;
        let path_start = pos + path_at + 2;
        if path_start + chars * 2 > data.len() {
            return None;
        }
        let path = crate::cfb::decode_utf16(&data[path_start..path_start + chars * 2]);
        let after_path = path_start + chars * 2;
        let (trailer_bytes, next_pos) = match trailer {
            Trailer::None => (Vec::new(), after_path),
            Trailer::Fixed4 => {
                if after_path + 4 > data.len() {
                    return None;
                }
                (
                    data[after_path..after_path + 4].to_vec(),
                    after_path + 4,
                )
            }
            Trailer::Block => {
                if after_path + 4 > data.len() {
                    return None;
                }
                let block_size = u32_at(data, after_path) as usize;
                if after_path + 4 + block_size > data.len() {
                    return None;
                }
                (
                    data[after_path..after_path + 4 + block_size].to_vec(),
                    after_path + 4 + block_size,
                )
            }
        };
        entries.push(Entry {
            fixed,
            path,
            trailer: trailer_bytes,
        });
        pos = next_pos;
        let _ = i;
    }
    Some((entries, pos))
}

impl DestList {
    /// Serialize back to bytes. Entry order and all fixed-part fields are
    /// preserved; only the count and the path length fields are recomputed.
    pub fn to_bytes(&self) -> Vec<u8> {
        let path_at = if self.version >= 3 { 128 } else { 112 };
        let mut out = Vec::new();
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.reserved);
        for e in &self.entries {
            let fixed = &e.fixed[..path_at.min(e.fixed.len())];
            out.extend_from_slice(fixed);
            let pb = crate::cfb::encode_utf16(&e.path);
            out.extend_from_slice(&((pb.len() / 2) as u16).to_le_bytes());
            out.extend_from_slice(&pb);
            out.extend_from_slice(&e.trailer);
        }
        out
    }

    pub fn set_path(
        &mut self,
        idx: usize,
        new_path: &str,
        t: &crate::i18n::Strings,
    ) -> Result<(), String> {
        let e = self.entries.get_mut(idx).ok_or(t.set_path_index_oob)?;
        if crate::cfb::encode_utf16(new_path).len() / 2 > u16::MAX as usize {
            return Err(t.set_path_too_long.into());
        }
        e.path = new_path.to_string();
        Ok(())
    }

    /// Remove an entry and return its entry number (the hex name of its
    /// `.lnk` stream, useful for deleting the matching stream).
    pub fn remove(&mut self, idx: usize) -> u32 {
        let num = self
            .entries
            .get(idx)
            .map(|e| entry_number(&e.fixed))
            .unwrap_or(0);
        if idx < self.entries.len() {
            self.entries.remove(idx);
        }
        num
    }

}

pub fn entry_number(fixed: &[u8]) -> u32 {
    if fixed.len() >= 92 {
        u32_at(fixed, 88)
    } else {
        0
    }
}

pub fn last_used(fixed: &[u8]) -> u64 {
    if fixed.len() >= 108 {
        u64_at(fixed, 100)
    } else {
        0
    }
}

pub fn is_pinned(fixed: &[u8]) -> bool {
    fixed.len() >= 112 && u32_at(fixed, 108) != u32::MAX
}

pub fn interaction_count(fixed: &[u8]) -> u32 {
    if fixed.len() >= 120 {
        u32_at(fixed, 116)
    } else {
        0
    }
}

/// FILETIME (100ns ticks since 1601-01-01) to SystemTime.
pub fn filetime_to_system_time(ft: i64) -> Option<SystemTime> {
    const EPOCH_DIFF: i64 = 116_444_736_000_000_000;
    let unix = ft.checked_sub(EPOCH_DIFF)?;
    if unix < 0 {
        return None;
    }
    let secs = (unix / 10_000_000) as u64;
    let nanos = ((unix % 10_000_000) * 100) as u32;
    Some(UNIX_EPOCH + Duration::new(secs, nanos))
}

pub fn format_system_time(st: &SystemTime) -> String {
    use chrono::{Local, LocalResult, TimeZone};
    let d = st.duration_since(UNIX_EPOCH).unwrap_or_default();
    match Local.timestamp_opt(d.as_secs() as i64, d.subsec_nanos()) {
        LocalResult::Single(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        _ => String::new(),
    }
}

pub fn format_filetime(ft: u64) -> String {
    match filetime_to_system_time(ft as i64) {
        Some(st) => format_system_time(&st),
        None => String::new(),
    }
}
