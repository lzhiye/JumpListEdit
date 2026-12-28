//! Synchronize the target name inside a jump list `.lnk` stream with a
//! DestList path edit.
//!
//! When JumpListEdit renames a jump list entry's path, the numbered `.lnk` stream
//! still points at the old file name, and Explorer's jump list menu keeps
//! showing the old name. `rename_target` rewrites every place the file name
//! occurs inside the link and adjusts the size fields that depend on it:
//!
//!   * the IDList file item's short name - UTF-16 when the item class has
//!     bit 0x04 set, single-byte ANSI otherwise - and the `BEEF0004`
//!     extension's long name (UTF-16; block offset 46 for version 9, 42 for
//!     v8, 38 for v7, 20 for v3..=6),
//!   * the LinkInfo `LocalBasePath` and `CommonPathSuffix` strings
//!     (system ANSI code page, NUL-terminated) when they carry the file
//!     name; share-style links keep only the base directory in
//!     `LocalBasePath` and the rest in the share's relative path.
//!
//! Item sizes, the IDList total, the BEEF0004 block size and the LinkInfo
//! size are adjusted accordingly. Everything else - the header's target
//! metadata and the Tracker/PropertyStore blocks - is copied unchanged. A
//! move to another directory on the same volume renames the IDList's
//! directory items onto the new path's components; moves to a shallower
//! directory drop the trailing items and deeper moves synthesize the extra
//! items by cloning an existing directory item. A move to another drive
//! also rewrites the volume identity - the IDList volume item's drive
//! letter and the LinkInfo VolumeID's drive type and serial number -
//! because the shell resolves the target through them, not the strings.
//!
//! The IDList item is located by its BEEF0004 long name first, then by the
//! 8.3 short name the shell reports for the old path (some files are stored
//! under an alias, e.g. 文明等级猜想.txt appears as 文明等~1.TXT), and
//! finally as the only file item present. The replacement short name is
//! queried from the shell with GetShortPathNameW; when the new file does
//! not exist yet, the new long name is stored instead.

use crate::cfb;
use std::path::Path;

// ---------------------------------------------------------------- code page

#[link(name = "kernel32")]
unsafe extern "system" {
    fn MultiByteToWideChar(
        code_page: u32,
        flags: u32,
        lp_multi_byte_string: *const u8,
        cb_multi_byte: i32,
        lpWideCharStr: *mut u16,
        cchWideChar: u32,
    ) -> i32;
    fn WideCharToMultiByte(
        code_page: u32,
        flags: u32,
        lpWideCharStr: *const u16,
        cchWideChar: i32,
        lpMultiByteStr: *mut u8,
        cbMultiByte: u32,
        lpDefaultChar: *const u8,
        lpUsedDefaultChar: *mut i32,
    ) -> i32;
    fn GetACP() -> u32;
    fn GetShortPathNameW(
        lpsz_long_path: *const u16,
        lpsz_short_path: *mut u16,
        cch_buffer: u32,
    ) -> u32;
    fn GetVolumeInformationW(
        root_path_name: *const u16,
        volume_name_buffer: *mut u16,
        volume_name_buffer_size: u32,
        serial_number: *mut u32,
        maximum_component_length: *mut u32,
        file_system_flags: *mut u32,
        file_system_name_buffer: *mut u16,
        file_system_name_buffer_size: u32,
    ) -> i32;
    fn GetDriveTypeW(root_path_name: *const u16) -> u32;
}

/// The system ANSI code page (936/GBK on Chinese Windows).
pub fn ansi_code_page() -> u32 {
    unsafe { GetACP() }
}

/// The 8.3-style short name (file part only) of a path, as the shell
/// resolves it. Returns None when the query fails, which happens when the
/// file does not exist on disk.
pub fn short_file_name(path: &str) -> Option<String> {
    let mut units: Vec<u16> = path.encode_utf16().collect();
    units.push(0);
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetShortPathNameW(units.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if n == 0 || n as usize > buf.len() {
        return None;
    }
    let text = String::from_utf16_lossy(&buf[..n as usize]);
    Path::new(&text)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
}

pub fn mb_to_wide(code_page: u32, bytes: &[u8]) -> Result<String, String> {
    if bytes.is_empty() {
        return Ok(String::new());
    }
    let mut buf = vec![0u16; bytes.len() * 2 + 16];
    let n = unsafe {
        MultiByteToWideChar(
            code_page,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            buf.as_mut_ptr(),
            buf.len() as u32,
        )
    };
    if n <= 0 {
        return Err(format!("MultiByteToWideChar failed (code page {code_page})"));
    }
    buf.truncate(n as usize);
    Ok(String::from_utf16_lossy(&buf))
}

pub fn wide_to_mb(code_page: u32, text: &str) -> Result<Vec<u8>, String> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut buf = vec![0u8; text.len() * 2 + 16];
    let mut used_default = 0i32;
    let n = unsafe {
        WideCharToMultiByte(
            code_page,
            0,
            units.as_ptr(),
            units.len() as i32,
            buf.as_mut_ptr(),
            buf.len() as u32,
            std::ptr::null(),
            &mut used_default,
        )
    };
    if n <= 0 {
        return Err(format!("WideCharToMultiByte failed (code page {code_page})"));
    }
    if used_default != 0 {
        return Err(format!(
            "the new name contains characters that code page {code_page} cannot represent"
        ));
    }
    buf.truncate(n as usize);
    Ok(buf)
}

// ------------------------------------------------------------------ helpers

fn u16_at(b: &[u8], o: usize) -> Result<u16, String> {
    if o + 2 > b.len() {
        return Err(format!("out-of-bounds read at 0x{o:x}"));
    }
    Ok(u16::from_le_bytes([b[o], b[o + 1]]))
}

fn u32_at(b: &[u8], o: usize) -> Result<u32, String> {
    if o + 4 > b.len() {
        return Err(format!("out-of-bounds read at 0x{o:x}"));
    }
    Ok(u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]))
}

/// Position of the UTF-16 NUL terminator (first byte of the 00 00 pair).
fn utf16_nul_at(b: &[u8], start: usize, limit: usize) -> Result<usize, String> {
    let mut x = start;
    while x + 1 < limit {
        if u16_at(b, x)? == 0 {
            return Ok(x);
        }
        x += 2;
    }
    Err("UTF-16 string is not NUL-terminated".into())
}

/// Position just after the ANSI NUL terminator.
fn ansi_end(b: &[u8], start: usize, limit: usize) -> Result<usize, String> {
    let mut x = start;
    while x < limit && b[x] != 0 {
        x += 1;
    }
    if x >= limit {
        return Err("ANSI string is not NUL-terminated".into());
    }
    Ok(x + 1)
}

/// True when `text` ends with the path component `name`, i.e. the name is
/// preceded by a backslash.
fn ends_with_component(text: &str, name: &str) -> bool {
    text.len() > name.len()
        && text.as_bytes().ends_with(name.as_bytes())
        && text.as_bytes()[text.len() - name.len() - 1] == b'\\'
}

/// True when two directory paths differ only in the drive letter
/// (`G:\Docs` vs `E:\Docs`): both carry an `X:` drive and the rest
/// of the path matches case-insensitively.
fn same_dir_except_drive(a: &str, b: &str) -> bool {
    match (a.get(..2), b.get(..2)) {
        (Some(da), Some(db)) => {
            da.as_bytes()[1] == b':'
                && db.as_bytes()[1] == b':'
                && da.as_bytes()[0].is_ascii_alphabetic()
                && db.as_bytes()[0].is_ascii_alphabetic()
                && !da.eq_ignore_ascii_case(db)
                && a[2..].eq_ignore_ascii_case(&b[2..])
        }
        _ => false,
    }
}

/// The directory-name components of a directory path, outermost first:
/// `E:\Users\lzhiy` -> ["Users", "lzhiy"]. A drive root yields no
/// components.
fn dir_components(dir: &str) -> Vec<String> {
    let rest = if dir.len() > 2 && dir.as_bytes()[1] == b':' {
        &dir[2..]
    } else {
        dir
    };
    rest.split(['\\', '/'])
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

fn dir_of(path: &str) -> String {
    match Path::new(path).parent() {
        Some(p) => p.to_string_lossy().into_owned(),
        None => String::new(),
    }
}

fn file_of(path: &str) -> Result<String, String> {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_string())
        .ok_or_else(|| format!("cannot get file name from path: {path}"))
}

/// A plain file item inside the IDList with its parsed names.
struct FileItem {
    start: usize,
    size: usize,
    /// Position just after the short name's NUL terminator.
    short_end: usize,
    /// True when the item stores its short name as UTF-16 (class bit 0x04);
    /// false when it is single-byte ANSI.
    unicode_name: bool,
    short: String,
    /// BEEF0004 name spans: (absolute name start, NUL position, name offset
    /// within the block, decoded text).
    long_names: Vec<(usize, usize, usize, String)>,
    /// Item-relative offset where the extension-block chain starts.
    blocks_at: usize,
}

/// Scan the extension blocks that follow a file item's short name and
/// return every BEEF0004 name span they carry.
fn beef0004_names(
    b: &[u8],
    start: usize,
    size: usize,
    short_end: usize,
) -> (Vec<(usize, usize, usize, String)>, usize) {
    let short_start = start + 2 + 12;
    let used = short_end - short_start;
    let base = 14 + used;
    let at0 = (base + base % 2).min(size);
    let (mut res, mut chain_at) = scan_blocks(b, start, size, at0);
    if res.is_empty() {
        // Files written by earlier JumpListEdit builds could leave the chain one
        // byte off the even boundary (the pad byte between the short name
        // and the first block was not recomputed); retry the other parity.
        let alt = (base + (base + 1) % 2).min(size);
        let (res2, chain2) = scan_blocks(b, start, size, alt);
        if !res2.is_empty() {
            res = res2;
            chain_at = chain2;
        }
    }
    (res, chain_at)
}

fn scan_blocks(
    b: &[u8],
    start: usize,
    size: usize,
    mut at: usize,
) -> (Vec<(usize, usize, usize, String)>, usize) {
    let chain_at = at;
    let mut res = Vec::new();
    while at + 2 <= size {
        let bsize = match u16_at(b, start + at) {
            Ok(v) => v as usize,
            Err(_) => break,
        };
        if bsize < 8 || at + bsize > size {
            break;
        }
        if u32_at(b, start + at + 4).ok() == Some(0xBEEF_0004) {
            let version = u16_at(b, start + at + 2).unwrap_or(0);
            let name_at = match version {
                v if v >= 9 => 46usize,
                8 => 42,
                7 => 38,
                3..=6 => 20,
                _ => {
                    at += bsize;
                    continue;
                }
            };
            let name_start = start + at + name_at;
            if name_start + 2 <= start + size {
                if let Ok(nul) = utf16_nul_at(b, name_start, start + size) {
                    let text = cfb::decode_utf16(&b[name_start..nul]);
                    res.push((name_start, nul, name_at, text));
                }
            }
        }
        at += bsize;
    }
    (res, chain_at)
}

// ------------------------------------------------------------------ report

/// What the rename changed (printed by the CLI).
pub struct Report {
    pub cp: u32,
    pub idlist_total: (usize, usize),
    pub file_item_size: (usize, usize),
    pub linkinfo_size: (usize, usize),
    pub short_name: bool,
    pub long_name: bool,
    pub local_base_path: (String, String),
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "code page: {}", self.cp)?;
        writeln!(f, "IDList total: {} -> {}", self.idlist_total.0, self.idlist_total.1)?;
        writeln!(f, "file item size: {} -> {}", self.file_item_size.0, self.file_item_size.1)?;
        writeln!(f, "LinkInfo size: {} -> {}", self.linkinfo_size.0, self.linkinfo_size.1)?;
        writeln!(f, "short name patched: {}", self.short_name)?;
        writeln!(f, "BEEF0004 long name patched: {}", self.long_name)?;
        writeln!(f, "LocalBasePath: {} -> {}", self.local_base_path.0, self.local_base_path.1)
    }
}

// ------------------------------------------------------------------ surgery

pub fn rename_target(
    lnk: &[u8],
    old_path: &str,
    new_path: &str,
) -> Result<(Vec<u8>, Report), String> {
    if lnk.len() < 0x4c {
        return Err("LNK is shorter than the 0x4c header".into());
    }
    let hs = u32_at(lnk, 0)? as usize;
    if hs != 0x4c {
        return Err(format!("HeaderSize is 0x{hs:x}, expected 0x4c"));
    }
    let flags = u32_at(lnk, 0x14)?;
    if flags & 0x1 == 0 {
        return Err("LinkFlags bit 0 (HasLinkTargetIDList) is not set".into());
    }
    if flags & 0x2 == 0 {
        return Err("LinkFlags bit 1 (HasLinkInfo) is not set".into());
    }

    let old_name = file_of(old_path)?;
    let new_name = file_of(new_path)?;
    let old_dir = dir_of(old_path);
    let new_dir = dir_of(new_path);
    let same_dir = old_dir.eq_ignore_ascii_case(&new_dir);
    if old_name == new_name && same_dir {
        return Err("the new file name equals the old one".into());
    }

    let old_u = cfb::encode_utf16(&old_name);
    let new_u = cfb::encode_utf16(&new_name);

    let out = lnk.to_vec();
    let mut rep = Report {
        cp: ansi_code_page(),
        idlist_total: (0, 0),
        file_item_size: (0, 0),
        linkinfo_size: (0, 0),
        short_name: false,
        long_name: false,
        local_base_path: (String::new(), String::new()),
    };

    // ------------------------------------------------------- IDList items
    let idl_at = hs;
    let idl_total = u16_at(&out, idl_at)? as usize;
    if idl_at + 2 + idl_total > out.len() {
        return Err("IDList declared size exceeds the stream".into());
    }
    let idl_end = idl_at + 2 + idl_total;

    let mut items: Vec<(usize, usize)> = Vec::new();
    let mut p = idl_at + 2;
    let mut has_terminator = false;
    while p < idl_end {
        if idl_end - p == 2 && u16_at(&out, p)? == 0 {
            has_terminator = true;
            break; // trailing 0x0000 terminator of the IDList
        }
        let isz = u16_at(&out, p)? as usize;
        if isz < 2 || p + isz > idl_end {
            return Err(format!("malformed IDList item at 0x{p:x}"));
        }
        items.push((p, isz));
        p += isz;
    }
    if !has_terminator && p != idl_end {
        return Err("IDList items do not add up to the the declared total".into());
    }

    // All plain file items in the IDList (class 0x3N, file rather than
    // directory), with their short and BEEF0004 long names parsed.
    let mut cands: Vec<FileItem> = Vec::new();
    for &(istart, isz) in &items {
        let class = out[istart + 2];
        if class & 0x70 != 0x30 || class & 0x01 != 0 {
            continue; // not a plain file item (class 0x3N, file rather than directory)
        }
        let short_start = istart + 2 + 12;
        if short_start + 2 > istart + isz {
            continue;
        }
        // Class bit 0x04 selects the short name's encoding: UTF-16 or ANSI.
        let unicode_name = class & 0x04 != 0;
        let (short_nul, short_end) = if unicode_name {
            match utf16_nul_at(&out, short_start, istart + isz) {
                Ok(e) => (e, e + 2),
                Err(_) => continue,
            }
        } else {
            let mut x = short_start;
            while x < istart + isz && out[x] != 0 {
                x += 1;
            }
            if x >= istart + isz {
                continue;
            }
            (x, x + 1)
        };
        let short = if unicode_name {
            cfb::decode_utf16(&out[short_start..short_nul])
        } else {
            mb_to_wide(rep.cp, &out[short_start..short_nul])?
        };
        let (long_names, blocks_at) = beef0004_names(&out, istart, isz, short_end);
        cands.push(FileItem {
            start: istart,
            size: isz,
            short_end,
            unicode_name,
            short,
            long_names,
            blocks_at,
        });
    }

    // Pick the item to patch. The stored short name may be an 8.3 alias
    // that differs from the long file name (文明等级猜想.txt is stored as
    // 文明等~1.TXT), so match in priority order:
    //   1. a BEEF0004 long name equals the old file name;
    //   2. the item's short name equals the old path's 8.3 name;
    //   3. the IDList carries exactly one file item.
    let picked: &FileItem = {
        let by_long: Vec<&FileItem> = cands
            .iter()
            .filter(|c| c.long_names.iter().any(|n| n.3 == old_name))
            .collect();
        if by_long.len() > 1 {
            return Err(format!(
                "more than one file item with long name {old_name} in the IDList"
            ));
        }
        let mut t: Option<&FileItem> = by_long.first().copied();
        if t.is_none() {
            if let Some(os) = short_file_name(old_path) {
                let by_short: Vec<&FileItem> = cands
                    .iter()
                    .filter(|c| c.short.eq_ignore_ascii_case(&os))
                    .collect();
                if by_short.len() > 1 {
                    return Err(format!(
                        "more than one file item with short name {os} in the IDList"
                    ));
                }
                t = by_short.first().copied();
            }
            if t.is_none() && cands.len() == 1 {
                t = Some(&cands[0]);
            }
        }
        match t {
            Some(c) => c,
            None => {
                return Err(format!(
                    "no file item matching {old_name} was found in the IDList ({} file item(s))",
                    cands.len()
                ))
            }
        }
    };
    let istart = picked.start;
    let isz = picked.size;
    rep.short_name = true;

    // The replacement short name: the shell's 8.3 name for the new file
    // when it exists on disk, otherwise the new (long) name itself - what
    // the shell stores for files without an alias.
    let new_short = short_file_name(new_path).unwrap_or_else(|| new_name.clone());

    // The BEEF0004 span carrying the long name; patched only when its text
    // equals the old file name.
    let long_span: Option<(usize, usize, usize)> = picked
        .long_names
        .iter()
        .find(|n| n.3 == old_name)
        .map(|n| (n.0, n.1, n.2));
    let d_long = if long_span.is_some() {
        new_u.len() as i64 - old_u.len() as i64
    } else {
        0
    };

    // Rebuild the file item's data with both names replaced.
    let data0 = istart + 2;
    let mut new_data = out[data0..istart + isz].to_vec();
    if let Some((name_start, nul, name_at)) = long_span {
        let beef_start = name_start - name_at;
        let beef_rel = beef_start - data0;
        let bs = u16_at(&new_data, beef_rel)? as i64;
        let nb = bs + d_long;
        if nb < 8 || nb > u16::MAX as i64 {
            return Err("BEEF0004 block size would overflow".into());
        }
        new_data[beef_rel..beef_rel + 2].copy_from_slice(&(nb as u16).to_le_bytes());
        let mut repl = new_u.clone();
        repl.extend_from_slice(&[0, 0]);
        new_data.splice(name_start - data0..nul + 2 - data0, repl.iter().copied());
        rep.long_name = true;
    }
    let mut repl_short: Vec<u8> = if picked.unicode_name {
        let mut v = cfb::encode_utf16(&new_short);
        v.extend_from_slice(&[0, 0]);
        v
    } else {
        let mut v = wide_to_mb(rep.cp, &new_short)?;
        v.push(0);
        v
    };
    // The extension-block chain starts at picked.blocks_at, right after
    // the short name plus one pad byte when needed to reach an even item
    // offset (shell reference item.rs). A short name of different length
    // shifts the whole chain, so the splice region covers the old pad byte
    // and the new pad is recomputed from the replacement's length.
    if (12 + repl_short.len()) % 2 != 0 {
        repl_short.push(0);
    }
    // blocks_at is item-relative; new_data starts 2 bytes into the item.
    new_data.splice(12..picked.blocks_at - 2, repl_short.iter().copied());

    let new_isz = new_data.len() + 2;
    if new_isz > u16::MAX as usize {
        return Err("file item size would overflow u16".into());
    }
    rep.file_item_size = (isz, new_isz);

    // -------------------------------------------------- directory items
    // A move to another directory renames the IDList's directory items onto
    // the new path's components. The chain maps 1:1 onto the components
    // under the volume root; equal-depth moves rename in place and moves to
    // a shallower directory drop the trailing items; deeper moves
    // synthesize the extra items (see dir_synth below). The volume item
    // and the root items are never touched.
    let old_comps = dir_components(&old_dir);
    let new_comps = dir_components(&new_dir);
    let comps_differ = old_comps.len() != new_comps.len()
        || old_comps
            .iter()
            .zip(&new_comps)
            .any(|(a, b)| !a.eq_ignore_ascii_case(b));
    let mut dir_new: Vec<(usize, Vec<u8>)> = Vec::new(); // (item start, rebuilt item)
    let mut dir_drop: Vec<usize> = Vec::new();
    // Synthesized directory items for a move deeper than the link's current
    // depth, and the item they are inserted after (None: in front of the
    // file item, when the IDList carries no directory item).
    let mut dir_synth: Vec<Vec<u8>> = Vec::new();
    let mut dir_synth_at: Option<usize> = None;
    if comps_differ {
        // Parse the directory items (class 0x3N with bit 0 set) the same
        // way as the file item above.
        let mut dirs: Vec<FileItem> = Vec::new();
        for &(q, qsz) in &items {
            let class = out[q + 2];
            if class & 0x70 != 0x30 || class & 0x01 == 0 {
                continue;
            }
            let short_start = q + 2 + 12;
            if short_start + 2 > q + qsz {
                continue;
            }
            let unicode_name = class & 0x04 != 0;
            let (short_nul, short_end) = if unicode_name {
                match utf16_nul_at(&out, short_start, q + qsz) {
                    Ok(e) => (e, e + 2),
                    Err(_) => continue,
                }
            } else {
                let mut x = short_start;
                while x < q + qsz && out[x] != 0 {
                    x += 1;
                }
                if x >= q + qsz {
                    continue;
                }
                (x, x + 1)
            };
            let short = if unicode_name {
                cfb::decode_utf16(&out[short_start..short_nul])
            } else {
                mb_to_wide(rep.cp, &out[short_start..short_nul])?
            };
            let (long_names, blocks_at) = beef0004_names(&out, q, qsz, short_end);
            dirs.push(FileItem {
                start: q,
                size: qsz,
                short_end,
                unicode_name,
                short,
                long_names,
                blocks_at,
            });
        }
        if dirs.len() != old_comps.len() {
            return Err(format!(
                "the IDList carries {} directory item(s) but the old path has {} component(s)",
                dirs.len(),
                old_comps.len()
            ));
        }
        for (i, d) in dirs.iter().enumerate() {
            let new_comp = match new_comps.get(i) {
                Some(c) => c,
                None => {
                    dir_drop.push(d.start);
                    continue;
                }
            };
            if old_comps[i].eq_ignore_ascii_case(new_comp) {
                continue; // this level keeps its name
            }
            // Rebuild the item with the new component name, mirroring the
            // file item surgery above: BEEF0004 long name first (its offsets
            // are still valid in the un-short-spliced data), then the short
            // name plus the re-computed even-boundary pad.
            let d0 = d.start + 2;
            let mut ndata = out[d0..d.start + d.size].to_vec();
            let long_span = d
                .long_names
                .iter()
                .find(|n| n.3.eq_ignore_ascii_case(&old_comps[i]))
                .map(|n| (n.0, n.1, n.2));
            if let Some((name_start, nul, name_at)) = long_span {
                let new_u = cfb::encode_utf16(new_comp);
                let d_long = new_u.len() as i64 - (nul - name_start) as i64;
                let beef_rel = name_start - name_at - d0;
                let bs = u16_at(&ndata, beef_rel)? as i64;
                let nb = bs + d_long;
                if nb < 8 || nb > u16::MAX as i64 {
                    return Err("BEEF0004 block size would overflow".into());
                }
                ndata[beef_rel..beef_rel + 2].copy_from_slice(&(nb as u16).to_le_bytes());
                let mut repl = new_u.clone();
                repl.extend_from_slice(&[0, 0]);
                ndata.splice(name_start - d0..nul + 2 - d0, repl.iter().copied());
            }
            let mut repl_short: Vec<u8> = if d.unicode_name {
                let mut v = cfb::encode_utf16(new_comp);
                v.extend_from_slice(&[0, 0]);
                v
            } else {
                let mut v = wide_to_mb(rep.cp, new_comp)?;
                v.push(0);
                v
            };
            if (12 + repl_short.len()) % 2 != 0 {
                repl_short.push(0);
            }
            ndata.splice(12..d.blocks_at - 2, repl_short.iter().copied());
            let nisz = ndata.len() + 2;
            if nisz > u16::MAX as usize {
                return Err("directory item size would overflow u16".into());
            }
            let mut item = (nisz as u16).to_le_bytes().to_vec();
            item.extend_from_slice(&ndata);
            dir_new.push((d.start, item));
        }
        if new_comps.len() > old_comps.len() {
            // Deeper move: synthesize one directory item per extra path
            // component. The template is the deepest existing directory
            // item; when the old path sits at the drive root and the IDList
            // carries no directory item, the file item is converted to a
            // directory item instead (class marker bit 0 set, flag field
            // 0x20 -> 0x10). The clones keep the template's MFT reference,
            // timestamps and trailing chain-offset field - the shell
            // tolerated those stale values when same-depth surgery renamed
            // directory items in place.
            let (tstart, tisz, tunicode, tblocks_at) = match dirs.last() {
                Some(d) => (d.start, d.size, d.unicode_name, d.blocks_at),
                None => (istart, isz, picked.unicode_name, picked.blocks_at),
            };
            let tlong: Option<(usize, usize, usize)> = match dirs.last() {
                Some(d) => d.long_names.first().map(|n| (n.0, n.1, n.2)),
                None => picked.long_names.first().map(|n| (n.0, n.1, n.2)),
            };
            let tdata0 = tstart + 2;
            for comp in &new_comps[old_comps.len()..] {
                let mut ndata = out[tdata0..tstart + tisz].to_vec();
                if dirs.is_empty() {
                    // File-item template: convert to a directory item.
                    let c = ndata[0];
                    ndata[0] = (c & !0x03) | 0x01;
                    ndata[10..12].copy_from_slice(&(0x0010u16).to_le_bytes());
                }
                if let Some((name_start, nul, name_at)) = tlong {
                    let new_u = cfb::encode_utf16(comp);
                    let d_long = new_u.len() as i64 - (nul - name_start) as i64;
                    let beef_rel = name_start - name_at - tdata0;
                    let bs = u16_at(&ndata, beef_rel)? as i64;
                    let nb = bs + d_long;
                    if nb < 8 || nb > u16::MAX as i64 {
                        return Err("BEEF0004 block size would overflow".into());
                    }
                    ndata[beef_rel..beef_rel + 2].copy_from_slice(&(nb as u16).to_le_bytes());
                    let mut repl = new_u.clone();
                    repl.extend_from_slice(&[0, 0]);
                    ndata.splice(name_start - tdata0..nul + 2 - tdata0, repl.iter().copied());
                }
                let mut repl_short: Vec<u8> = if tunicode {
                    let mut v = cfb::encode_utf16(comp);
                    v.extend_from_slice(&[0, 0]);
                    v
                } else {
                    let mut v = wide_to_mb(rep.cp, comp)?;
                    v.push(0);
                    v
                };
                if (12 + repl_short.len()) % 2 != 0 {
                    repl_short.push(0);
                }
                ndata.splice(12..tblocks_at - 2, repl_short.iter().copied());
                let nisz = ndata.len() + 2;
                if nisz > u16::MAX as usize {
                    return Err("synthesized directory item size would overflow u16".into());
                }
                let mut item = (nisz as u16).to_le_bytes().to_vec();
                item.extend_from_slice(&ndata);
                dir_synth.push(item);
            }
            // Insert after the deepest directory item; with no directory
            // item the synthesized items go in front of the file item.
            dir_synth_at = dirs.last().map(|d| d.start);
        }
    }

    // Rebuild the whole IDList region.
    let mut items_new: Vec<u8> = Vec::with_capacity(idl_total + 8);
    let mut total_delta: i64 = 0;
    for &(s, z) in &items {
        // Synthesized items without a directory-item anchor land in front
        // of the file item.
        if s == istart && dir_synth_at.is_none() && !dir_synth.is_empty() {
            for it in &dir_synth {
                items_new.extend_from_slice(it);
                total_delta += it.len() as i64;
            }
        }
        if s == istart {
            items_new.extend_from_slice(&(new_isz as u16).to_le_bytes());
            items_new.extend_from_slice(&new_data);
            total_delta += new_isz as i64 - isz as i64;
        } else if let Some((_, data)) = dir_new.iter().find(|&&(st, _)| st == s) {
            items_new.extend_from_slice(data);
            total_delta += data.len() as i64 - z as i64;
        } else if dir_drop.contains(&s) {
            total_delta -= z as i64;
        } else {
            items_new.extend_from_slice(&out[s..s + z]);
        }
        if dir_synth_at == Some(s) {
            for it in &dir_synth {
                items_new.extend_from_slice(it);
                total_delta += it.len() as i64;
            }
        }
    }
    if has_terminator {
        items_new.extend_from_slice(&[0, 0]);
    }
    let new_total = idl_total as i64 + total_delta;
    if new_total < 2 || new_total > u16::MAX as i64 {
        return Err("IDList total size would overflow".into());
    }
    rep.idlist_total = (idl_total, new_total as usize);
    let mut idl_region = (new_total as u16).to_le_bytes().to_vec();
    idl_region.extend_from_slice(&items_new);

    // ------------------------------------------------------- LinkInfo
    // Layout (per the shell reference): the dword at +8 is a presence-flag
    // field (bit 0 VolumeID, bit 1 network share), then the component
    // offsets: +12 VolumeID, +16 LocalBasePath (ANSI), +20 network share
    // block, +24 CommonPathSuffix (ANSI).
    let li_at = idl_end;
    let lis = u32_at(&out, li_at)? as usize;
    if lis < 0x1c || li_at + lis > out.len() {
        return Err("LinkInfo declared size is invalid".into());
    }
    let lhs = u32_at(&out, li_at + 4)? as usize;
    if lhs != 0x1c {
        return Err(format!("LinkInfo header size 0x{lhs:x} is not supported (need 0x1c)"));
    }
    let li_flags = u32_at(&out, li_at + 8)?;
    let vol_off = u32_at(&out, li_at + 12)? as usize;
    let lbp_off = u32_at(&out, li_at + 16)? as usize;
    let share_off = u32_at(&out, li_at + 20)? as usize;
    let common_off = u32_at(&out, li_at + 24)? as usize;
    if lbp_off == 0 || lbp_off >= lis {
        return Err("LinkInfo has no LocalBasePath".into());
    }

    // LocalBasePath: simple links store the full target path here; share
    // links store only the base directory, with the remainder in the
    // CommonPathSuffix. Patch it only when it carries the old file name.
    let lbp_start = li_at + lbp_off;
    let lbp_end = ansi_end(&out, lbp_start, li_at + lis)?;
    let lbp_text = mb_to_wide(rep.cp, &out[lbp_start..lbp_end - 1])?;
    let new_lbp_text = if lbp_text == old_path {
        new_path.to_string()
    } else if ends_with_component(&lbp_text, &old_name) {
        format!("{}{new_name}", &lbp_text[..lbp_text.len() - old_name.len()])
    } else if same_dir_except_drive(&old_dir, &new_dir)
        && lbp_text
            .get(..2)
            .zip(old_dir.get(..2))
            .is_some_and(|(d, od)| d.eq_ignore_ascii_case(od))
    {
        // Share-style link: LocalBasePath starts with the old drive letter
        // (it may hold only a shallow base directory); swap the drive char.
        format!("{}{}", &new_dir[..1], &lbp_text[1..])
    } else {
        lbp_text.clone()
    };
    let lbp_changed = new_lbp_text != lbp_text;
    let mut new_lbp: Vec<u8> = Vec::new();
    if lbp_changed {
        new_lbp.extend_from_slice(&wide_to_mb(rep.cp, &new_lbp_text)?);
        new_lbp.push(0);
    }

    // Network share block (flags bit 1): small header, the UNC net name at
    // the +8 offset, then directly after the net name's NUL the relative
    // path. The CommonPathSuffix usually points at that same string.
    let mut rel_at = 0usize; // LinkInfo-relative position of the relative path
    if li_flags & 0x2 != 0 && share_off != 0 && share_off + 12 < lis {
        let name_at = u32_at(&out, li_at + share_off + 8)? as usize;
        if name_at != 0 && name_at <= 0x14 {
            let net_start = li_at + share_off + name_at;
            if net_start < li_at + lis {
                if let Ok(net_end) = ansi_end(&out, net_start, li_at + lis) {
                    if net_end < li_at + lis {
                        rel_at = net_end - li_at;
                    }
                }
            }
        }
    }
    let share_len = if share_off != 0 {
        let bs = u32_at(&out, li_at + share_off)? as usize;
        if bs >= 12 && share_off + bs <= lis {
            bs
        } else if rel_at > share_off {
            rel_at - share_off
        } else {
            return Err("network share block size is invalid".into());
        }
    } else {
        0
    };

    // The string carrying the file name outside the IDList: the
    // CommonPathSuffix, or - in share links without an explicit suffix
    // offset - the relative path right after the share block.
    let site_off = if common_off != 0 && common_off < lis {
        common_off
    } else if rel_at != 0 && rel_at < lis {
        rel_at
    } else {
        0
    };
    let mut new_site: Option<Vec<u8>> = None;
    let mut site_span = (0usize, 0usize); // (offset, length) when present
    if site_off != 0 {
        let cs = li_at + site_off;
        let ce = ansi_end(&out, cs, li_at + lis)?;
        site_span = (site_off, ce - cs);
        let text = mb_to_wide(rep.cp, &out[cs..ce - 1])?;
        let replaced = if text == old_path {
            Some(new_path.to_string())
        } else if ends_with_component(&text, &old_name) {
            Some(format!("{}{new_name}", &text[..text.len() - old_name.len()]))
        } else {
            None
        };
        if let Some(t) = replaced {
            let mut v = wide_to_mb(rep.cp, &t)?;
            v.push(0);
            new_site = Some(v);
        }
    }

    // Components in original offset order; each keeps its bytes unless
    // patched. The VolumeID spans up to the next component.
    let mut parts: Vec<(usize, usize, Vec<u8>)> = Vec::new(); // (offset, header field, bytes)
    if vol_off != 0 && vol_off < lis {
        let mut vend = lis;
        for &o in &[lbp_off, share_off, common_off, rel_at] {
            if o > vol_off && o < vend {
                vend = o;
            }
        }
        if vend > vol_off {
            parts.push((vol_off, 12, out[li_at + vol_off..li_at + vend].to_vec()));
        }
    }
    if lbp_off != 0 && lbp_off < lis {
        let bytes = if lbp_changed {
            new_lbp
        } else {
            out[lbp_start..lbp_end].to_vec()
        };
        parts.push((lbp_off, 16, bytes));
    }
    if share_off != 0 {
        let end = li_at + share_off + share_len;
        parts.push((share_off, 20, out[li_at + share_off..end].to_vec()));
    }
    if site_span.1 != 0 {
        let bytes = match new_site {
            Some(v) => v,
            None => {
                let s = li_at + site_span.0;
                out[s..s + site_span.1].to_vec()
            }
        };
        let field = if site_span.0 == common_off { 24 } else { 0 };
        parts.push((site_span.0, field, bytes));
    }
    parts.sort_by_key(|p| p.0);

    let mut new_li = out[li_at..li_at + lhs].to_vec();
    let mut pos = lhs;
    let mut new_offs: Vec<usize> = Vec::new();
    for &(_, _, ref bytes) in &parts {
        new_offs.push(pos);
        pos += bytes.len();
    }
    for (i, &(_, field, ref bytes)) in parts.iter().enumerate() {
        new_li.extend_from_slice(bytes);
        if field != 0 {
            new_li[field..field + 4].copy_from_slice(&(new_offs[i] as u32).to_le_bytes());
        }
    }
    // The LinkInfoSize field (offset 0) is carried over from the input
    // header and must be rewritten: the patched strings change the extent.
    let new_lis = new_li.len();
    new_li[0..4].copy_from_slice(&(new_lis as u32).to_le_bytes());
    rep.linkinfo_size = (lis, new_lis);
    rep.local_base_path = (lbp_text, new_lbp_text.clone());

    // ------------------------------------------------------- assemble
    let mut result = Vec::with_capacity(lnk.len() + 16);
    result.extend_from_slice(&out[..idl_at]); // header
    result.extend_from_slice(&idl_region);
    result.extend_from_slice(&new_li);
    result.extend_from_slice(&out[li_at + lis..]); // tail (tracker, property store, terminal)

    // Cross-drive move: the shell resolves the target through the link's
    // volume identity, so the IDList volume item letter and the VolumeID
    // drive type/serial must follow the new drive, or the link keeps
    // opening on the old volume.
    let drive_swapped = match (drive_root(&old_dir), drive_root(&new_dir)) {
        (Some(o), Some(n)) => !o.eq_ignore_ascii_case(n),
        _ => false,
    };
    let result = if drive_swapped {
        let volume = drive_root(&new_dir).and_then(drive_identity);
        rewrite_volume_identity(&result, new_path, volume).unwrap_or(result)
    } else {
        result
    };

    // ------------------------------------------------------- self-check
    let exp_dirs: Option<&[String]> = if comps_differ {
        Some(&new_comps)
    } else {
        None
    };
    verify(
        &result,
        hs,
        &new_name,
        &new_short,
        &new_lbp_text,
        new_li.len(),
        exp_dirs,
    )?;

    Ok((result, rep))
}

/// Re-parse the patched link and confirm every patched field reads back correctly.
fn verify(
    b: &[u8],
    hs: usize,
    new_name: &str,
    new_short: &str,
    new_lbp_text: &str,
    expected_lis: usize,
    exp_dirs: Option<&[String]>,
) -> Result<(), String> {
    let idl_total = u16_at(b, hs)? as usize;
    let idl_end = hs + 2 + idl_total;
    if idl_end > b.len() {
        return Err("self-check: IDList exceeds stream".into());
    }
    let mut p = hs + 2;
    let mut found_file = false;
    let mut got_dirs: Vec<String> = Vec::new();
    while p < idl_end {
        if idl_end - p == 2 && u16_at(b, p)? == 0 {
            break; // trailing 0x0000 terminator of the IDList
        }
        let isz = u16_at(b, p)? as usize;
        if isz < 2 || p + isz > idl_end {
            return Err("self-check: malformed item".into());
        }
        let class = b[p + 2];
        if class & 0x70 == 0x30 && class & 0x01 == 0 {
            let short_start = p + 2 + 12;
            let matched = if class & 0x04 != 0 {
                if short_start + 2 <= p + isz {
                    match utf16_nul_at(b, short_start, p + isz) {
                        Ok(nul) => {
                            let text = cfb::decode_utf16(&b[short_start..nul]);
                            text == new_name || text.eq_ignore_ascii_case(new_short)
                        }
                        Err(_) => false,
                    }
                } else {
                    false
                }
            } else {
                let mut x = short_start;
                while x < p + isz && b[x] != 0 {
                    x += 1;
                }
                if x < p + isz {
                    match mb_to_wide(ansi_code_page(), &b[short_start..x]) {
                        Ok(text) => text == new_name || text.eq_ignore_ascii_case(new_short),
                        Err(_) => false,
                    }
                } else {
                    false
                }
            };
            if matched {
                found_file = true;
            }
        } else if class & 0x70 == 0x30 && exp_dirs.is_some() {
            // Directory item: decode its short name for the chain check.
            let short_start = p + 2 + 12;
            if short_start + 2 <= p + isz {
                let text = if class & 0x04 != 0 {
                    match utf16_nul_at(b, short_start, p + isz) {
                        Ok(nul) => Some(cfb::decode_utf16(&b[short_start..nul])),
                        Err(_) => None,
                    }
                } else {
                    let mut x = short_start;
                    while x < p + isz && b[x] != 0 {
                        x += 1;
                    }
                    if x < p + isz {
                        mb_to_wide(ansi_code_page(), &b[short_start..x]).ok()
                    } else {
                        None
                    }
                };
                if let Some(t) = text {
                    got_dirs.push(t);
                }
            }
        }
        p += isz;
    }
    if p != idl_end && idl_end - p != 2 {
        return Err("self-check: items do not fill the IDList".into());
    }
    if !found_file {
        return Err(format!("self-check: no file item named {new_name} after patch"));
    }
    if let Some(exp) = exp_dirs {
        if got_dirs.len() != exp.len() {
            return Err(format!(
                "self-check: {} directory item(s) in the IDList, expected {}",
                got_dirs.len(),
                exp.len()
            ));
        }
        for (g, e) in got_dirs.iter().zip(exp.iter()) {
            if !g.eq_ignore_ascii_case(e) {
                return Err(format!(
                    "self-check: directory item reads back as {g}, expected {e}"
                ));
            }
        }
    }
    let lis = u32_at(b, idl_end)? as usize;
    if lis != expected_lis {
        return Err(format!(
            "self-check: LinkInfoSize field is {lis}, expected {expected_lis}"
        ));
    }
    if idl_end + lis > b.len() {
        return Err("self-check: LinkInfo exceeds stream".into());
    }
    let lhs = u32_at(b, idl_end + 4)? as usize;
    if lhs != 0x1c {
        return Err("self-check: unexpected LinkInfo header".into());
    }
    let lbp_off = u32_at(b, idl_end + 16)? as usize;
    if lbp_off == 0 || lbp_off >= lis {
        return Err("self-check: no LocalBasePath".into());
    }
    let lbp_end = ansi_end(b, idl_end + lbp_off, idl_end + lis)?;
    let text = mb_to_wide(ansi_code_page(), &b[idl_end + lbp_off..lbp_end - 1])?;
    if text != new_lbp_text {
        return Err(format!("self-check: LocalBasePath reads back as {text}"));
    }
    // The first data block must start exactly where LinkInfo ends, with a
    // plausible size; a stale LinkInfoSize misaligns it and the shell drops
    // the whole link.
    let tail_at = idl_end + lis;
    if tail_at + 8 > b.len() {
        return Err("self-check: no room for a data block after LinkInfo".into());
    }
    let block_size = u32_at(b, tail_at)? as usize;
    if block_size < 8 || tail_at + block_size > b.len() {
        return Err(format!(
            "self-check: block after LinkInfo has invalid size {block_size}"
        ));
    }
    Ok(())
}

// ------------------------------------------------------- JumpListEdit integration

/// The link's current target path: the LinkInfo LocalBasePath, extended by
/// the network share's relative path for share-style links (where the base
/// path holds only the directory); otherwise the IDList file item's short
/// name.
pub fn current_target(lnk: &[u8]) -> Result<String, String> {
    if lnk.len() < 0x4c {
        return Err("LNK is shorter than the 0x4c header".into());
    }
    let hs = u32_at(lnk, 0)? as usize;
    if hs != 0x4c {
        return Err(format!("HeaderSize is 0x{hs:x}, expected 0x4c"));
    }
    let flags = u32_at(lnk, 0x14)?;
    let mut short_name: Option<String> = None;
    let mut idl_total = 0usize;
    if flags & 0x1 != 0 {
        let total = u16_at(lnk, hs)? as usize;
        if hs + 2 + total > lnk.len() {
            return Err("IDList declared size exceeds the stream".into());
        }
        idl_total = total;
        let idl_end = hs + 2 + total;
        let mut p = hs + 2;
        while p < idl_end {
            if idl_end - p == 2 && u16_at(lnk, p)? == 0 {
                break; // trailing 0x0000 terminator of the IDList
            }
            let isz = u16_at(lnk, p)? as usize;
            if isz < 2 || p + isz > idl_end {
                return Err("malformed IDList item".into());
            }
            let class = lnk[p + 2];
            if class & 0x70 == 0x30 && class & 0x01 == 0 {
                let short_start = p + 2 + 12;
                if short_start + 2 <= p + isz {
                    if class & 0x04 != 0 {
                        if let Ok(nul) = utf16_nul_at(lnk, short_start, p + isz) {
                            short_name = Some(cfb::decode_utf16(&lnk[short_start..nul]));
                        }
                    } else {
                        let mut x = short_start;
                        while x < p + isz && lnk[x] != 0 {
                            x += 1;
                        }
                        if x < p + isz {
                            if let Ok(t) = mb_to_wide(ansi_code_page(), &lnk[short_start..x]) {
                                short_name = Some(t);
                            }
                        }
                    }
                }
            }
            p += isz;
        }
    }
    if flags & 0x2 != 0 {
        let li_at = hs + 2 + idl_total;
        if li_at + 0x1c <= lnk.len() {
            let lis = u32_at(lnk, li_at)? as usize;
            let lhs = u32_at(lnk, li_at + 4)? as usize;
            if lhs == 0x1c && lis >= 0x1c && li_at + lis <= lnk.len() {
                let li_flags = u32_at(lnk, li_at + 8)?;
                let lbp_off = u32_at(lnk, li_at + 16)? as usize;
                let share_off = u32_at(lnk, li_at + 20)? as usize;
                let cp = ansi_code_page();
                let mut lbp_text = String::new();
                if lbp_off != 0 && lbp_off < lis {
                    if let Ok(lbp_end) = ansi_end(lnk, li_at + lbp_off, li_at + lis) {
                        lbp_text = mb_to_wide(cp, &lnk[li_at + lbp_off..lbp_end - 1])?;
                    }
                }
                // Share-style links: the LocalBasePath holds only the base
                // directory; the file name lives in the share's relative
                // path (the CommonPathSuffix usually repeats it).
                if li_flags & 0x2 != 0 && share_off != 0 && share_off + 12 < lis {
                    let name_at = u32_at(lnk, li_at + share_off + 8)? as usize;
                    if name_at != 0 && name_at <= 0x14 {
                        let net_start = li_at + share_off + name_at;
                        if net_start < li_at + lis {
                            if let Ok(net_end) = ansi_end(lnk, net_start, li_at + lis) {
                                if net_end < li_at + lis {
                                    if let Ok(rel_end) = ansi_end(lnk, net_end, li_at + lis) {
                                        let rel = mb_to_wide(cp, &lnk[net_end..rel_end - 1])?;
                                        if !rel.is_empty() {
                                            if !lbp_text.is_empty() {
                                                let mut full = lbp_text.clone();
                                                if !full.ends_with('\\') && !full.ends_with('/') {
                                                    full.push('\\');
                                                }
                                                full.push_str(&rel);
                                                return Ok(full);
                                            }
                                            if let Ok(net) = mb_to_wide(cp, &lnk[net_start..net_end - 1]) {
                                                if net.starts_with("\\\\") {
                                                    return Ok(format!("{net}\\{rel}"));
                                                }
                                                return Ok(format!("\\\\{net}\\{rel}"));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if !lbp_text.is_empty() {
                    return Ok(lbp_text);
                }
            }
        }
    }
    short_name.ok_or_else(|| "link carries no target name".into())
}

/// The volume serial number recorded in the link's LinkInfo VolumeID
/// block: the volume the target lived on when the link was created.
/// Layout per the shell reference: the u32 at +4 is the drive type, the
/// u32 at +8 the serial number. None when the link carries no usable
/// VolumeID. The shell resolves a link through this volume identity,
/// so moving an entry's path to a different volume cannot be fixed by
/// string patching alone.
pub fn link_volume_serial(lnk: &[u8]) -> Option<u32> {
    if lnk.len() < 0x4c {
        return None;
    }
    if u32_at(lnk, 0).ok()? != 0x4c {
        return None;
    }
    let flags = u32_at(lnk, 0x14).ok()?;
    let mut idl_total = 0usize;
    if flags & 0x1 != 0 {
        let total = u16_at(lnk, 0x4c).ok()? as usize;
        if 0x4e + total > lnk.len() {
            return None;
        }
        idl_total = total;
    }
    if flags & 0x2 == 0 {
        return None;
    }
    let li_at = 0x4e + idl_total;
    if li_at + 0x1c > lnk.len() {
        return None;
    }
    let lis = u32_at(lnk, li_at).ok()? as usize;
    if u32_at(lnk, li_at + 4).ok()? != 0x1c || lis < 0x1c || li_at + lis > lnk.len() {
        return None;
    }
    if u32_at(lnk, li_at + 8).ok()? & 0x1 == 0 {
        return None; // LinkInfo carries no VolumeID block
    }
    let vol_off = u32_at(lnk, li_at + 12).ok()? as usize;
    if vol_off == 0 || vol_off + 12 > lis {
        return None;
    }
    let drive_type = u32_at(lnk, li_at + vol_off + 4).ok()?;
    if drive_type > 5 {
        return None;
    }
    Some(u32_at(lnk, li_at + vol_off + 8).ok()?)
}

/// The drive root (X:) of a path when it carries one; None for UNC paths
/// and references without a drive letter.
fn drive_root(p: &str) -> Option<&str> {
    let b = p.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        Some(&p[..2])
    } else {
        None
    }
}

/// The volume serial number and drive type of a drive root like E:,
/// queried with GetVolumeInformationW and GetDriveTypeW. None when the
/// drive does not exist or cannot be queried.
fn drive_identity(root: &str) -> Option<(u32, u32)> {
    let mut units: Vec<u16> = root.encode_utf16().collect();
    units.push(0x5c); // trailing backslash
    units.push(0);
    unsafe {
        let mut serial = 0u32;
        let ok = GetVolumeInformationW(
            units.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        );
        if ok == 0 {
            return None;
        }
        Some((serial, GetDriveTypeW(units.as_ptr())))
    }
}

/// The absolute offset of the LinkInfo VolumeID block when present. Its
/// head carries the block size, the drive type at +4 and the volume
/// serial at +8 - the identity the shell resolves the target through.
fn volume_id_at(lnk: &[u8]) -> Option<usize> {
    if lnk.len() < 0x4c {
        return None;
    }
    if u32_at(lnk, 0).ok()? != 0x4c {
        return None;
    }
    let flags = u32_at(lnk, 0x14).ok()?;
    let mut idl_total = 0usize;
    if flags & 0x1 != 0 {
        let total = u16_at(lnk, 0x4c).ok()? as usize;
        if 0x4e + total > lnk.len() {
            return None;
        }
        idl_total = total;
    }
    if flags & 0x2 == 0 {
        return None;
    }
    let li_at = 0x4e + idl_total;
    if li_at + 0x1c > lnk.len() {
        return None;
    }
    let lis = u32_at(lnk, li_at).ok()? as usize;
    if u32_at(lnk, li_at + 4).ok()? != 0x1c || lis < 0x1c || li_at + lis > lnk.len() {
        return None;
    }
    if u32_at(lnk, li_at + 8).ok()? & 0x1 == 0 {
        return None; // LinkInfo carries no VolumeID block
    }
    let vol_off = u32_at(lnk, li_at + 12).ok()? as usize;
    if vol_off == 0 || vol_off + 12 > lis {
        return None;
    }
    Some(li_at + vol_off)
}

/// Rewrite the link's volume identity onto the drive of new_path.
///
/// The shell opens the link target through the volume identity rather
/// than the path strings: the LinkInfo VolumeID's drive type and serial
/// number, and the IDList volume item's drive letter (a class 0x2N item
/// storing the X:\ root). A drive-letter edit that only rewrites the
/// strings leaves both on the old volume, so the taskbar keeps
/// resolving the target there. The volume item letter is rewritten when
/// it differs from the new drive; the VolumeID serial and type follow
/// when the new drive's queried serial differs from the recorded one.
/// Returns None when there is nothing to do.
fn rewrite_volume_identity(
    lnk: &[u8],
    new_path: &str,
    volume: Option<(u32, u32)>,
) -> Option<Vec<u8>> {
    let root = drive_root(new_path)?;
    let new_letter = root.as_bytes()[0];
    let hs = u32_at(lnk, 0).ok()? as usize;
    if hs != 0x4c {
        return None;
    }
    let flags = u32_at(lnk, 0x14).ok()?;
    let mut out = lnk.to_vec();
    let mut changed = false;

    // IDList volume item: the drive letter byte.
    if flags & 0x1 != 0 {
        if let Ok(idl_total) = u16_at(&out, hs) {
            let idl_total = idl_total as usize;
            if hs + 2 + idl_total <= out.len() {
                let idl_end = hs + 2 + idl_total;
                let mut p = hs + 2;
                while p + 2 <= idl_end {
                    if idl_end - p == 2 && u16_at(&out, p).ok()? == 0 {
                        break;
                    }
                    let isz = u16_at(&out, p).ok()? as usize;
                    if isz < 2 || p + isz > idl_end {
                        break;
                    }
                    // Volume item storing the X:\ root (shell class 0x2N).
                    if isz >= 6 {
                        let c = out[p + 2];
                        if c >= 0x20
                            && c <= 0x2f
                            && out[p + 3].is_ascii_alphabetic()
                            && out[p + 4] == b':'
                            && out[p + 5] == b'\\'
                            && out[p + 3].to_ascii_lowercase() != new_letter.to_ascii_lowercase()
                        {
                            out[p + 3] = new_letter;
                            changed = true;
                        }
                    }
                    p += isz;
                }
            }
        }
    }

    // LinkInfo VolumeID: drive type and serial number.
    if let Some((new_serial, new_dtype)) = volume {
        if new_serial != 0 {
            if let Some(old_serial) = link_volume_serial(&out) {
                if new_serial != old_serial {
                    if let Some(v) = volume_id_at(&out) {
                        out[v + 4..v + 8].copy_from_slice(&new_dtype.to_le_bytes());
                        out[v + 8..v + 12].copy_from_slice(&new_serial.to_le_bytes());
                        changed = true;
                    }
                }
            }
        }
    }

    if changed {
        Some(out)
    } else {
        None
    }
}

/// Batch-repair entry point: align a link's volume identity onto the
/// drive its path points at now. Rewrites the IDList volume item letter
/// and the LinkInfo VolumeID drive type/serial to the values queried
/// live from that drive. None when the path carries no drive root, the
/// drive cannot be queried, or the identity already matches.
pub fn align_volume_identity(lnk: &[u8], path: &str) -> Option<Vec<u8>> {
    let root = drive_root(path)?;
    let volume = drive_identity(root)?;
    rewrite_volume_identity(lnk, path, Some(volume))
}

/// Number of directory items (class 0x3N with bit 0 set) in the link's
/// IDList. None when the link carries no parseable IDList.
fn dir_item_count(lnk: &[u8]) -> Option<usize> {
    if lnk.len() < 0x4c {
        return None;
    }
    if u32_at(lnk, 0).ok()? != 0x4c {
        return None;
    }
    let flags = u32_at(lnk, 0x14).ok()?;
    if flags & 0x1 == 0 {
        return None;
    }
    let total = u16_at(lnk, 0x4c).ok()? as usize;
    if 0x4e + total > lnk.len() {
        return None;
    }
    let end = 0x4e + total;
    let mut p = 0x4e;
    let mut n = 0;
    while p < end {
        if end - p == 2 && u16_at(lnk, p).ok()? == 0 {
            break;
        }
        let isz = u16_at(lnk, p).ok()? as usize;
        if isz < 2 || p + isz > end {
            return None;
        }
        let class = lnk[p + 2];
        if class & 0x70 == 0x30 && class & 0x01 != 0 {
            n += 1;
        }
        p += isz;
    }
    Some(n)
}

/// Rename the link's target to new_path. Same-directory renames patch the
/// file item; a move to another directory additionally renames the IDList's
/// directory items and synthesizes items for extra path levels; a move to
/// another drive rewrites the volume identity (the IDList volume item's
/// drive letter and the VolumeID's drive type/serial) so the shell
/// resolves the target on the new drive. Returns the patched stream bytes,
/// or Ok(None) when nothing about the target changes.
pub fn sync_stream_target(
    lnk: &[u8],
    new_path: &str,
    t: &crate::i18n::Strings,
) -> Result<Option<Vec<u8>>, String> {
    let cur = current_target(lnk)?;
    let old_name = file_of(&cur)?;
    let new_name = file_of(new_path)?;
    let cur_dir = dir_of(&cur);
    let new_dir = dir_of(new_path);
    let same_dir = cur_dir.eq_ignore_ascii_case(&new_dir);
    if old_name == new_name && same_dir {
        return Ok(None);
    }
    if !same_dir {
        // A link whose IDList directory chain does not match its own
        // target path (e.g. UNC/share links) cannot be patched safely.
        // Deeper moves are fine: rename_target synthesizes the extra
        // directory items.
        let old_comps = dir_components(&cur_dir);
        if let Some(n) = dir_item_count(lnk) {
            if n != old_comps.len() {
                return Err(crate::tr(t.lnk_dir_chain_mismatch, &[&cur_dir, &new_dir]));
            }
        }
    }
    let (patched, _report) = rename_target(lnk, &cur, new_path)?;
    Ok(Some(patched))
}

#[cfg(test)]
fn count_occurrences(hay: &[u8], nd: &[u8]) -> usize {
    if nd.is_empty() {
        return 0;
    }
    hay.windows(nd.len()).filter(|w| *w == nd).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tstr() -> crate::i18n::Strings {
        crate::i18n::Strings::new(crate::i18n::Lang::En)
    }

    /// Rename sync against a real jump-list lnk stream extracted from the
    /// live Notepad3 list (target 遮天境界.txt). Skipped when absent.
    #[test]
    fn sync_stream_target_renames_same_dir_only() {
        let fixture = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/lnk_sync_sample.lnk"));
        let Ok(sample) = std::fs::read(fixture) else {
            eprintln!("fixture missing, skipping");
            return;
        };
        let cur = current_target(&sample).expect("current_target");
        assert!(cur.ends_with("遮天境界.txt"), "fixture target: {cur}");

        // Same name: no-op.
        assert!(sync_stream_target(&sample, &cur, &tstr()).expect("no-op").is_none());

        // A move to a shallower directory is applied: the leading directory
        // item is renamed and the trailing one dropped.
        let shallower = r"F:\其他\遮天境界.txt";
        let patched_dir = sync_stream_target(&sample, shallower, &tstr())
            .expect("shallower move")
            .expect("patched bytes");
        assert_eq!(
            current_target(&patched_dir).expect("target reads back"),
            shallower
        );
        // A deeper move is applied: the extra directory item is synthesized.
        let deeper = r"F:\工作\其他\子目录\遮天境界.txt";
        let patched_deep = sync_stream_target(&sample, deeper, &tstr())
            .expect("deeper move")
            .expect("patched bytes");
        assert_eq!(
            current_target(&patched_deep).expect("target reads back"),
            deeper
        );

        // Same-directory rename: patched and self-checked inside rename_target.
        let new_path = std::path::Path::new(&cur)
            .with_file_name("2遮天境界.txt")
            .to_string_lossy()
            .into_owned();
        let patched = sync_stream_target(&sample, &new_path, &tstr())
            .expect("rename")
            .expect("patched bytes");
        let u = cfb::encode_utf16("2遮天境界.txt");
        let count = count_occurrences(&patched, &u);
        assert!(count >= 2, "UTF-16 name occurrences: {count}");
        let gbk = wide_to_mb(ansi_code_page(), &new_path).expect("gbk");
        assert!(count_occurrences(&patched, &gbk) >= 1, "LocalBasePath not patched");
    }

    /// A drive-letter-only change (same folder, different drive) is
    /// supported: the link's path strings are patched while the IDList
    /// names stay untouched. A different folder stays rejected.
    #[test]
    fn sync_stream_target_supports_drive_letter_change() {
        let fixture = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/lnk_sync_sample.lnk"));
        let Ok(sample) = std::fs::read(fixture) else {
            eprintln!("fixture missing, skipping");
            return;
        };
        let cur = current_target(&sample).expect("current_target");
        let b = cur.as_bytes();
        if b.len() < 3 || b[1] != b':' || !b[0].is_ascii_alphabetic() {
            eprintln!("fixture target has no drive letter, skipping");
            return;
        }
        let new_drive = if b[0] == b'z' { b'a' } else { b[0] + 1 };
        let swapped = format!("{}:{}", new_drive as char, &cur[2..]);
        let patched = sync_stream_target(&sample, &swapped, &tstr())
            .expect("drive change")
            .expect("patched bytes");
        assert_eq!(current_target(&patched).expect("target reads back"), swapped);
        // Structure stays self-consistent so the shell still parses it.
        let hs = u32_at(&patched, 0).expect("hs") as usize;
        assert_eq!(hs, 0x4c);
        let idl_total = u16_at(&patched, hs).expect("idl total") as usize;
        let li_at = hs + 2 + idl_total;
        let lis = u32_at(&patched, li_at).expect("lis") as usize;
        assert!(lis >= 0x1c && li_at + lis <= patched.len(), "LinkInfoSize {lis}");
        let tail_at = li_at + lis;
        assert!(tail_at + 8 <= patched.len(), "no trailing block after LinkInfo");
        let block_size = u32_at(&patched, tail_at).expect("block size") as usize;
        assert!(
            block_size >= 8 && tail_at + block_size <= patched.len(),
            "trailing block size {block_size} invalid"
        );
        // A different folder at fewer levels is applied; a deeper one
        // synthesizes the extra directory items.
        let fname = std::path::Path::new(&cur)
            .file_name()
            .and_then(|s| s.to_str())
            .expect("file name");
        let moved = format!("{}:\\其他目录\\{fname}", b[0] as char);
        let patched_moved = sync_stream_target(&sample, &moved, &tstr())
            .expect("shallower move")
            .expect("patched bytes");
        assert_eq!(
            current_target(&patched_moved).expect("target reads back"),
            moved
        );
        let deeper = format!("{}:\\a\\b\\c\\{fname}", b[0] as char);
        let patched_deep = sync_stream_target(&sample, &deeper, &tstr())
            .expect("deeper move")
            .expect("patched bytes");
        assert_eq!(
            current_target(&patched_deep).expect("target reads back"),
            deeper
        );
    }

    /// Cross-drive move: the shell resolves the target through the link's
    /// volume identity, so the IDList volume item letter and the VolumeID
    /// drive type/serial must follow the new drive. A string-only edit
    /// leaves them on the old volume and the taskbar keeps showing the
    /// old drive letter (the E:\game -> D:\game regression of 12-28).
    #[test]
    fn cross_drive_move_rewrites_volume_identity() {
        let fixture = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/lnk_cad_sample.lnk"));
        let Ok(sample) = std::fs::read(fixture) else {
            eprintln!("fixture missing, skipping");
            return;
        };
        let cur = current_target(&sample).expect("current_target");
        assert_eq!(cur, r"E:\CAD\1.log", "fixture target: {cur}");
        let old_serial = link_volume_serial(&sample).expect("fixture volume serial");
        let swapped = r"D:\CAD\1.log";
        let patched = sync_stream_target(&sample, swapped, &tstr())
            .expect("drive change")
            .expect("patched bytes");
        assert_eq!(current_target(&patched).expect("target reads back"), swapped);
        assert_eq!(volume_letters(&patched), vec![b'D'], "IDList volume item letter");
        if let Some((d_serial, d_dtype)) = drive_identity("D:") {
            let v = volume_id_at(&patched).expect("volume id offset");
            assert_eq!(u32_at(&patched, v + 4).expect("drive type"), d_dtype);
            assert_eq!(link_volume_serial(&patched).expect("serial"), d_serial);
        } else {
            eprintln!("D: not queryable, skipping serial assertion");
        }
        // A same-drive rename must leave the volume identity untouched.
        let same_drive = sync_stream_target(&sample, r"E:\CAD\2.log", &tstr())
            .expect("same-drive rename")
            .expect("patched bytes");
        assert_eq!(link_volume_serial(&same_drive).expect("serial"), old_serial);
        assert_eq!(volume_letters(&same_drive), vec![b'E']);
        // Moving back to the old drive restores its recorded serial.
        let back = sync_stream_target(&patched, &cur, &tstr())
            .expect("move back")
            .expect("patched bytes");
        assert_eq!(current_target(&back).expect("target reads back"), cur);
        if let Some((e_serial, _)) = drive_identity("E:") {
            assert_eq!(link_volume_serial(&back).expect("serial restored"), e_serial);
        }
    }

    /// Batch repair: a stale link records a volume identity that no
    /// longer matches its path's drive (created when that letter pointed
    /// at another volume). Aligning onto the path's drive must restore
    /// the volume item letter and the VolumeID type/serial, and an
    /// already-aligned link must be a no-op.
    #[test]
    fn align_volume_identity_repairs_stale_identity() {
        let fixture = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/lnk_cad_sample.lnk"));
        let Ok(sample) = std::fs::read(fixture) else {
            eprintln!("fixture missing, skipping");
            return;
        };
        let Some((e_serial, e_dtype)) = drive_identity("E:") else {
            eprintln!("E: not queryable, skipping");
            return;
        };
        // Corrupt the identity: fake serial and a wrong volume-item letter.
        let mut stale = sample.clone();
        let v = volume_id_at(&stale).expect("volume id offset");
        stale[v + 8..v + 12].copy_from_slice(&0xDEADBEEFu32.to_le_bytes());
        let hs = u32_at(&stale, 0).expect("hs") as usize;
        let idl_total = u16_at(&stale, hs).expect("idl total") as usize;
        let idl_end = hs + 2 + idl_total;
        let mut p = hs + 2;
        let mut letter_patched = false;
        while p + 2 <= idl_end {
            if idl_end - p == 2 && u16_at(&stale, p).expect("term") == 0 {
                break;
            }
            let isz = u16_at(&stale, p).expect("isz") as usize;
            if isz < 2 || p + isz > idl_end {
                break;
            }
            if !letter_patched && stale[p + 2] >= 0x20 && stale[p + 2] <= 0x2f && isz >= 6 {
                stale[p + 3] = b'F';
                letter_patched = true;
            }
            p += isz;
        }
        assert!(letter_patched, "fixture has a volume item");
        assert_eq!(link_volume_serial(&stale).expect("serial"), 0xDEADBEEF);

        let aligned = align_volume_identity(&stale, r"E:\CAD\1.log").expect("aligned");
        assert_eq!(volume_letters(&aligned), vec![b'E'], "volume item letter restored");
        let v2 = volume_id_at(&aligned).expect("volume id offset");
        assert_eq!(u32_at(&aligned, v2 + 4).expect("drive type"), e_dtype);
        assert_eq!(link_volume_serial(&aligned).expect("serial"), e_serial);
        // Aligned onto the same identity: nothing to do.
        assert!(align_volume_identity(&aligned, r"E:\CAD\1.log").is_none());
        // UNC paths carry no drive root: nothing to do.
        assert!(align_volume_identity(&aligned, r"\\server\share\1.log").is_none());
    }

    /// The drive letters of the IDList's volume items (class 0x2N).
    fn volume_letters(lnk: &[u8]) -> Vec<u8> {
        let hs = u32_at(lnk, 0).expect("hs") as usize;
        let idl_total = u16_at(lnk, hs).expect("idl total") as usize;
        let idl_end = hs + 2 + idl_total;
        let mut out = Vec::new();
        let mut p = hs + 2;
        while p + 2 <= idl_end {
            if idl_end - p == 2 && u16_at(lnk, p).expect("term") == 0 {
                break;
            }
            let isz = u16_at(lnk, p).expect("isz") as usize;
            if isz < 2 || p + isz > idl_end {
                break;
            }
            if lnk[p + 2] >= 0x20 && lnk[p + 2] <= 0x2f && isz >= 6 {
                out.push(lnk[p + 3]);
            }
            p += isz;
        }
        out
    }

    /// Share-style link (LocalBasePath carries only the base directory):
    /// a drive-letter-only change must swap that directory even though the
    /// file name stays the same.
    #[test]
    fn sync_stream_target_drive_letter_share_style() {
        let fixture = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/lnk_share_sample.lnk"));
        let Ok(sample) = std::fs::read(fixture) else {
            eprintln!("fixture missing, skipping");
            return;
        };
        let cur = current_target(&sample).expect("current_target");
        assert_eq!(cur, r"C:\Users\lzhiy\Tools\net-tray\sp-out.txt", "fixture target: {cur}");
        let swapped = r"D:\Users\lzhiy\Tools\net-tray\sp-out.txt";
        let patched = sync_stream_target(&sample, swapped, &tstr())
            .expect("drive change")
            .expect("patched bytes");
        assert_eq!(current_target(&patched).expect("target reads back"), swapped);
        let lbp = wide_to_mb(ansi_code_page(), "D:\\Users\\").expect("gbk");
        assert!(count_occurrences(&patched, &lbp) >= 1, "LocalBasePath drive not patched");
    }

    /// Growing then shrinking the name must keep LinkInfoSize consistent
    /// with the actual LinkInfo extent, so the block after it still parses.
    #[test]
    fn shrink_then_grow_keeps_linkinfo_size_consistent() {
        let fixture = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/lnk_sync_sample.lnk"));
        let Ok(sample) = std::fs::read(fixture) else {
            eprintln!("fixture missing, skipping");
            return;
        };
        let cur = current_target(&sample).expect("current_target");
        let grown_path = std::path::Path::new(&cur)
            .with_file_name("2遮天境界.txt")
            .to_string_lossy()
            .into_owned();
        let grown = sync_stream_target(&sample, &grown_path, &tstr())
            .expect("grow")
            .expect("grown bytes");
        let shrunk = sync_stream_target(&grown, &cur, &tstr())
            .expect("shrink")
            .expect("shrunk bytes");

        let hs = u32_at(&shrunk, 0).expect("hs") as usize;
        assert_eq!(hs, 0x4c);
        let idl_total = u16_at(&shrunk, hs).expect("idl total") as usize;
        let li_at = hs + 2 + idl_total;
        let lis = u32_at(&shrunk, li_at).expect("lis") as usize;
        assert!(
            lis >= 0x1c && li_at + lis <= shrunk.len(),
            "LinkInfoSize {lis} out of range"
        );
        let tail_at = li_at + lis;
        assert!(tail_at + 8 <= shrunk.len(), "no trailing block after LinkInfo");
        let block_size = u32_at(&shrunk, tail_at).expect("block size") as usize;
        assert!(
            block_size >= 8 && tail_at + block_size <= shrunk.len(),
            "trailing block size {block_size} invalid"
        );
        assert_eq!(current_target(&shrunk).expect("target reads back"), cur);
    }

    /// A jump-list link whose file item stores an 8.3 alias as its short
    /// name (文明等~1.TXT) while BEEF0004 carries the long name
    /// (文明等级猜想.txt). The rename must still find and patch the item.
    #[test]
    fn rename_matches_item_with_8_3_short_name() {
        let fixture = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/lnk_alias_sample.lnk"));
        let Ok(sample) = std::fs::read(fixture) else {
            eprintln!("fixture missing, skipping");
            return;
        };
        let cur = current_target(&sample).expect("current_target");
        assert!(cur.ends_with("文明等级猜想.txt"), "fixture target: {cur}");
        let new_path = std::path::Path::new(&cur)
            .with_file_name("1文明等级猜想.txt")
            .to_string_lossy()
            .into_owned();
        let patched = sync_stream_target(&sample, &new_path, &tstr())
            .expect("rename")
            .expect("patched bytes");
        // Structure stays self-consistent so the shell still parses it.
        let hs = u32_at(&patched, 0).expect("hs") as usize;
        assert_eq!(hs, 0x4c);
        let idl_total = u16_at(&patched, hs).expect("idl total") as usize;
        let li_at = hs + 2 + idl_total;
        let lis = u32_at(&patched, li_at).expect("lis") as usize;
        assert!(lis >= 0x1c && li_at + lis <= patched.len(), "LinkInfoSize {lis}");
        let tail_at = li_at + lis;
        assert!(tail_at + 8 <= patched.len(), "no trailing block after LinkInfo");
        let block_size = u32_at(&patched, tail_at).expect("block size") as usize;
        assert!(
            block_size >= 8 && tail_at + block_size <= patched.len(),
            "trailing block size {block_size} invalid"
        );
        // Target reads back as the new path; names and LocalBasePath patched.
        assert_eq!(current_target(&patched).expect("target reads back"), new_path);
        let u = cfb::encode_utf16("1文明等级猜想.txt");
        assert!(count_occurrences(&patched, &u) >= 1, "long name not patched");
        let gbk = wide_to_mb(ansi_code_page(), &new_path).expect("gbk");
        assert!(count_occurrences(&patched, &gbk) >= 1, "LocalBasePath not patched");
    }

    /// A share-style link (LinkInfo flags bit 1) whose file item stores an
    /// ANSI short name (class bit 0x04 clear): the LocalBasePath carries
    /// only the base directory and the file name lives in the share's
    /// relative path / CommonPathSuffix.
    #[test]
    fn rename_share_style_link_with_ansi_short_name() {
        let fixture = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/lnk_share_sample.lnk"));
        let Ok(sample) = std::fs::read(fixture) else {
            eprintln!("fixture missing, skipping");
            return;
        };
        let cur = current_target(&sample).expect("current_target");
        assert_eq!(cur, r"C:\Users\lzhiy\Tools\net-tray\sp-out.txt", "fixture target: {cur}");
        let new_path = r"C:\Users\lzhiy\Tools\net-tray\1sp-out.txt";
        let patched = sync_stream_target(&sample, new_path, &tstr())
            .expect("rename")
            .expect("patched bytes");
        // Structure stays self-consistent so the shell still parses it.
        let hs = u32_at(&patched, 0).expect("hs") as usize;
        assert_eq!(hs, 0x4c);
        let idl_total = u16_at(&patched, hs).expect("idl total") as usize;
        let li_at = hs + 2 + idl_total;
        let lis = u32_at(&patched, li_at).expect("lis") as usize;
        assert!(lis >= 0x1c && li_at + lis <= patched.len(), "LinkInfoSize {lis}");
        let tail_at = li_at + lis;
        assert!(tail_at + 8 <= patched.len(), "no trailing block after LinkInfo");
        let block_size = u32_at(&patched, tail_at).expect("block size") as usize;
        assert!(
            block_size >= 8 && tail_at + block_size <= patched.len(),
            "trailing block size {block_size} invalid"
        );
        // Target reads back as the new path; relative path and names patched.
        assert_eq!(current_target(&patched).expect("target reads back"), new_path);
        let rel = wide_to_mb(ansi_code_page(), r"lzhiy\Tools\net-tray\1sp-out.txt").expect("gbk");
        assert!(count_occurrences(&patched, &rel) >= 1, "relative path not patched");
        let u = cfb::encode_utf16("1sp-out.txt");
        assert!(count_occurrences(&patched, &u) >= 1, "long name not patched");

        // Round-trip: renaming back must restore the BEEF0004 long name as
        // well. Regression: a short-name length change used to shift the
        // extension-block chain off its even boundary, and the parser then
        // missed the long name on the way back.
        let old_path = r"C:\Users\lzhiy\Tools\net-tray\sp-out.txt";
        let back = sync_stream_target(&patched, old_path, &tstr())
            .expect("rename back")
            .expect("patched back");
        assert_eq!(current_target(&back).expect("target reads back"), old_path);
        let u_old = cfb::encode_utf16("sp-out.txt");
        assert!(count_occurrences(&back, &u_old) >= 1, "long name not restored");
        assert_eq!(count_occurrences(&back, &u), 0, "old long name still present");
        // Structure stays self-consistent after the round trip.
        let idl_total2 = u16_at(&back, hs).expect("idl total") as usize;
        let li2 = hs + 2 + idl_total2;
        let lis2 = u32_at(&back, li2).expect("lis") as usize;
        assert!(li2 + lis2 <= back.len(), "LinkInfoSize {lis2}");
        let tail2 = li2 + lis2;
        let bs2 = u32_at(&back, tail2).expect("block size") as usize;
        assert!(bs2 >= 8 && tail2 + bs2 <= back.len(), "trailing block {bs2}");
    }

    /// A move to another directory on the same volume renames the IDList's
    /// directory items onto the new path's components: E:\CAD\1.log ->
    /// E:\game\1.log keeps the file name and swaps the directory item.
    #[test]
    fn cross_dir_move_renames_directory_items() {
        let fixture = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/lnk_cad_sample.lnk"));
        let Ok(sample) = std::fs::read(fixture) else {
            eprintln!("fixture missing, skipping");
            return;
        };
        let cur = current_target(&sample).expect("current_target");
        assert_eq!(cur, r"E:\CAD\1.log", "fixture target: {cur}");

        let new_path = r"E:\game\1.log";
        let patched = sync_stream_target(&sample, new_path, &tstr())
            .expect("cross-dir move")
            .expect("patched bytes");
        assert_eq!(current_target(&patched).expect("target reads back"), new_path);
        // The directory item carries the new name in both encodings.
        let mut ansi_game = wide_to_mb(ansi_code_page(), "game").expect("ansi");
        ansi_game.push(0);
        assert!(
            count_occurrences(&patched, &ansi_game) >= 1,
            "short name not patched"
        );
        let u_game = cfb::encode_utf16("game");
        assert!(
            count_occurrences(&patched, &u_game) >= 1,
            "long name not patched"
        );
        let u_cad = cfb::encode_utf16("CAD");
        assert_eq!(count_occurrences(&patched, &u_cad), 0, "old long name still present");
        // Structure stays self-consistent so the shell still parses it.
        let hs = u32_at(&patched, 0).expect("hs") as usize;
        assert_eq!(hs, 0x4c);
        let idl_total = u16_at(&patched, hs).expect("idl total") as usize;
        let li_at = hs + 2 + idl_total;
        let lis = u32_at(&patched, li_at).expect("lis") as usize;
        assert!(lis >= 0x1c && li_at + lis <= patched.len(), "LinkInfoSize {lis}");
        let tail_at = li_at + lis;
        assert!(tail_at + 8 <= patched.len(), "no trailing block after LinkInfo");
        let block_size = u32_at(&patched, tail_at).expect("block size") as usize;
        assert!(
            block_size >= 8 && tail_at + block_size <= patched.len(),
            "trailing block size {block_size} invalid"
        );

        // Moving to the drive root drops the directory item.
        let root = r"E:\1.log";
        let to_root = sync_stream_target(&sample, root, &tstr())
            .expect("move to root")
            .expect("patched bytes");
        assert_eq!(current_target(&to_root).expect("target reads back"), root);

        let deeper = r"E:\game\sub\1.log";
        // A deeper move is applied: the extra directory item is synthesized.
        let patched_deep = sync_stream_target(&sample, deeper, &tstr())
            .expect("deeper move")
            .expect("patched bytes");
        assert_eq!(current_target(&patched_deep).expect("target reads back"), deeper);
        let u_sub = cfb::encode_utf16("sub");
        assert!(
            count_occurrences(&patched_deep, &u_sub) >= 1,
            "synthesized long name not present"
        );

        // From the drive root the IDList carries no directory item: the
        // synthesis clones the file item, converted to a directory class.
        let from_root = sync_stream_target(&to_root, r"E:\a\b\1.log", &tstr())
            .expect("deeper from root")
            .expect("patched bytes");
        assert_eq!(
            current_target(&from_root).expect("target reads back"),
            r"E:\a\b\1.log"
        );

        // Round trip back through the deeper path drops the synthesized
        // item again.
        let back_deep = sync_stream_target(&patched_deep, r"E:\game\1.log", &tstr())
            .expect("drop synthesized item")
            .expect("patched bytes");
        assert_eq!(
            current_target(&back_deep).expect("target reads back"),
            r"E:\game\1.log"
        );

        // Round trip back to the original directory.
        let back = sync_stream_target(&patched, r"E:\CAD\1.log", &tstr())
            .expect("move back")
            .expect("patched bytes");
        assert_eq!(
            current_target(&back).expect("target reads back"),
            r"E:\CAD\1.log"
        );
    }
}
