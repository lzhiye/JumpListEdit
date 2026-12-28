//! Minimal Compound File Binary (CFB / OLE1) reader and writer.
//!
//! Just enough to read the streams inside Windows jump list files
//! (`.automaticDestinations-ms` and friends) and to rewrite the whole file
//! with one stream modified. Version 3 (512-byte sectors) and version 4
//! (4096-byte sectors) files can be read; writing always produces a
//! version-3 file. Mini stream support is included on both sides.

#[derive(Clone)]
pub struct Stream {
    pub name: String,
    pub data: Vec<u8>,
}

const FREE_SECT: u32 = 0xFFFF_FFFF;
/// End of a chain. MS-CFB reserves 0xFFFFFFFE for this; 0xFFFFFFFF is
/// FREESECT (an unused sector) and must NOT be used to terminate chains.
const ENDOFCHAIN: u32 = 0xFFFF_FFFE;
const FATSECT: u32 = 0xFFFF_FFFD;
const DIFSECT: u32 = 0xFFFF_FFFC;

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

pub fn decode_utf16(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

pub fn encode_utf16(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 2 + 2);
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// Read every byte stream (directory entry type 2) out of a CFB file.
pub fn read_cfb(data: &[u8]) -> Result<Vec<Stream>, String> {
    if data.len() < 512 {
        return Err("file too small to be a CFB file".into());
    }
    if u16_at(data, 0) != 0xCFD0
        || u16_at(data, 2) != 0xE011
        || u16_at(data, 4) != 0xB1A1
        || u16_at(data, 6) != 0xE11A
    {
        return Err("not a Compound File Binary file (bad magic)".into());
    }
    let sector_shift = u16_at(data, 30) as u32;
    let mini_sector_shift = u16_at(data, 32) as u32;
    let dir_start = u32_at(data, 48);
    let mini_cutoff = u32_at(data, 56) as usize;
    let mini_fat_start = u32_at(data, 60);
    let difat_start = u32_at(data, 68);
    let num_difat = u32_at(data, 72);

    if !(3..=16).contains(&sector_shift) || !(3..=16).contains(&mini_sector_shift) {
        return Err("unsupported sector size".into());
    }
    let sector_size: usize = 1 << sector_shift;
    let mini_sector_size: usize = 1 << mini_sector_shift;

    // DIFAT: the first 109 entries live in the header, the rest is chained
    // through DIFAT sectors.
    let mut fat_sect_ids: Vec<u32> = Vec::new();
    for i in 0..109usize {
        let v = u32_at(data, 76 + i * 4);
        if v == FREE_SECT || v >= DIFSECT {
            break;
        }
        fat_sect_ids.push(v);
    }
    if num_difat > 0 && difat_start != ENDOFCHAIN {
        let mut sect = difat_start;
        let mut guard = 0;
        while sect != ENDOFCHAIN && sect != DIFSECT && guard < 100_000 {
            let base = 512 + sect as usize * sector_size;
            if base + sector_size > data.len() {
                return Err("DIFAT sector out of range".into());
            }
            let per_sect = (sector_size / 4) - 1; // last u32 is the next-DIFAT pointer
            for i in 0..per_sect {
                let v = u32_at(data, base + i * 4);
                if v == FREE_SECT || v >= DIFSECT {
                    continue;
                }
                fat_sect_ids.push(v);
            }
            sect = u32_at(data, base + sector_size - 4);
            guard += 1;
        }
    }

    // FAT: the p-th FAT sector (in DIFAT order) describes the sector ids
    // [p * per_sect, (p+1) * per_sect). `fat` is indexed by sector id.
    let mut fat: Vec<u32> = Vec::new();
    let per_sect = sector_size / 4;
    for (p, &sid) in fat_sect_ids.iter().enumerate() {
        let base = 512 + sid as usize * sector_size;
        if base + sector_size > data.len() {
            return Err("FAT sector out of range".into());
        }
        let start = p * per_sect;
        fat.resize(start + per_sect, FREE_SECT);
        for i in 0..per_sect {
            fat[start + i] = u32_at(data, base + i * 4);
        }
    }

    fn chain(fat: &[u32], mut sect: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut guard = 0;
        while sect != ENDOFCHAIN && sect != FREE_SECT && guard < 2_000_000 {
            let idx = sect as usize;
            if idx >= fat.len() {
                break;
            }
            out.push(sect);
            sect = fat[idx];
            guard += 1;
        }
        out
    }

    struct DirEntry {
        name: String,
        entry_type: u8,
        start: u32,
        size: u64,
    }

    let mut entries: Vec<DirEntry> = Vec::new();
    for &sid in &chain(&fat, dir_start) {
        let base = 512 + sid as usize * sector_size;
        if base >= data.len() {
            break;
        }
        // The file's last sector may be partial (the shell does not always
        // pad it): read the bytes that are actually present.
        let end = (base + sector_size).min(data.len());
        for i in 0..((end - base) / 128) {
            let e = base + i * 128;
            let name_len = u16_at(data, e + 64) as usize;
            if name_len < 2 || name_len > 64 {
                continue;
            }
            let name = decode_utf16(&data[e..e + name_len]);
            let entry_type = data[e + 66];
            let start = u32_at(data, e + 116);
            let size = u64_at(data, e + 120);
            if entry_type == 1 || entry_type == 2 || entry_type == 5 {
                entries.push(DirEntry {
                    name: name.trim_end_matches('\0').to_string(),
                    entry_type,
                    start,
                    size,
                });
            }
        }
    }

    // Mini FAT.
    let mut mini_fat: Vec<u32> = Vec::new();
    for &sid in &chain(&fat, mini_fat_start) {
        let base = 512 + sid as usize * sector_size;
        if base + sector_size > data.len() {
            break;
        }
        for i in 0..(sector_size / 4) {
            mini_fat.push(u32_at(data, base + i * 4));
        }
    }

    // The root entry's stream is the mini stream container.
    let mut mini_stream: Vec<u8> = Vec::new();
    if let Some(root) = entries.iter().find(|e| e.entry_type == 5) {
        for &sid in &chain(&fat, root.start) {
            let base = 512 + sid as usize * sector_size;
            if base >= data.len() {
                break;
            }
            let end = (base + sector_size).min(data.len());
            mini_stream.extend_from_slice(&data[base..end]);
        }
    }

    fn mini_chain(mini_fat: &[u32], mut sect: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut guard = 0;
        while sect != ENDOFCHAIN && sect != FREE_SECT && guard < 2_000_000 {
            let idx = sect as usize;
            if idx >= mini_fat.len() {
                break;
            }
            out.push(sect);
            sect = mini_fat[idx];
            guard += 1;
        }
        out
    }

    let mut streams: Vec<Stream> = Vec::new();
    for e in &entries {
        if e.entry_type != 2 {
            continue;
        }
        let size = e.size as usize;
        let stream_data = if size < mini_cutoff {
            let mut buf = Vec::with_capacity(size);
            for &sid in &mini_chain(&mini_fat, e.start) {
                let base = sid as usize * mini_sector_size;
                if base + mini_sector_size > mini_stream.len() {
                    break;
                }
                buf.extend_from_slice(&mini_stream[base..base + mini_sector_size]);
            }
            buf.truncate(size);
            buf
        } else {
            let mut buf = Vec::with_capacity(size);
            for &sid in &chain(&fat, e.start) {
                let base = 512 + sid as usize * sector_size;
                if base >= data.len() {
                    break;
                }
                // Partial last sector: the shell sometimes leaves the tail
                // sector of a rewritten file short of a full sector; drop
                // nothing, read what is there.
                let end = (base + sector_size).min(data.len());
                buf.extend_from_slice(&data[base..end]);
            }
            buf.truncate(size);
            buf
        };
        streams.push(Stream {
            name: e.name.clone(),
            data: stream_data,
        });
    }
    Ok(streams)
}

/// Rewrite all streams into a fresh version-3 CFB file. `root_name` is the
/// name of the root directory entry (usually "Root Entry").
/// MS-CFB directory name comparison (Red-Black Tree ordering rules):
/// 1. a shorter name sorts before a longer one (Directory Entry Name Length).
/// 2. equal length: fold each UTF-16 code point to upper (simple case fold)
///    and compare the underlying binary values.
fn cfb_name_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    if ac.len() != bc.len() {
        return if ac.len() < bc.len() {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    for (x, y) in ac.iter().zip(bc.iter()) {
        let ux = x.to_uppercase().next().unwrap_or(*x);
        let uy = y.to_uppercase().next().unwrap_or(*y);
        if ux != uy {
            return if ux < uy { Ordering::Less } else { Ordering::Greater };
        }
    }
    Ordering::Equal
}

/// Build a balanced binary search tree over `order[lo..=hi]` (indices into the
/// sorted stream list). Fills `left_of`/`right_of` (indexed by stream index)
/// with DIR entry ids (`stream_index + 1`), or -1 for no child. Returns the
/// root stream index, or None when the range is empty.
fn build_bst(
    order: &[usize],
    lo: isize,
    hi: isize,
    left_of: &mut [i32],
    right_of: &mut [i32],
) -> Option<usize> {
    if lo > hi {
        return None;
    }
    let mid = (lo + hi) / 2;
    let root = order[mid as usize];
    let l = build_bst(order, lo, mid - 1, left_of, right_of);
    let r = build_bst(order, mid + 1, hi, left_of, right_of);
    left_of[root] = l.map(|x| x as i32 + 1).unwrap_or(-1);
    right_of[root] = r.map(|x| x as i32 + 1).unwrap_or(-1);
    Some(root)
}

pub fn write_cfb(streams: &[Stream], root_name: &str) -> Result<Vec<u8>, String> {
    const SECTOR: usize = 512;
    const MINI: usize = 64;
    const MINI_CUTOFF: usize = 4096;

    let sectors_for = |n: usize| (n + SECTOR - 1) / SECTOR;

    // --- classify streams and lay out the mini stream
    let mut mini_buf: Vec<u8> = Vec::new();
    let mut is_mini: Vec<bool> = Vec::with_capacity(streams.len());
    let mut start: Vec<u32> = vec![ENDOFCHAIN; streams.len()];
    // (start mini-sector, sector count) per mini stream — each stream gets its
    // own independent chain in the mini FAT, not one global chain.
    let mut mini_range: Vec<Option<(usize, usize)>> = vec![None; streams.len()];
    for (i, s) in streams.iter().enumerate() {
        if s.data.len() < MINI_CUTOFF {
            is_mini.push(true);
            if !s.data.is_empty() {
                let s0 = mini_buf.len() / MINI;
                start[i] = s0 as u32;
                mini_buf.extend_from_slice(&s.data);
                while mini_buf.len() % MINI != 0 {
                    mini_buf.push(0);
                }
                let s1 = mini_buf.len() / MINI;
                mini_range[i] = Some((s0, s1 - s0));
            }
        } else {
            is_mini.push(false);
        }
    }
    // Mini stream DATA size (sum of 64-byte-padded streams, before this
    // sector-padding). The Root Entry size field must hold this value —
    // Windows writes the mini-stream data size, not the padded container.
    let mini_data_len = mini_buf.len();
    while mini_buf.len() % SECTOR != 0 {
        mini_buf.push(0);
    }
    let mini_sects = mini_buf.len() / SECTOR;

    let big_total: usize = streams
        .iter()
        .zip(is_mini.iter())
        .filter(|(_, m)| !**m)
        .map(|(s, _)| sectors_for(s.data.len()))
        .sum();
    let dir_entries = streams.len() + 1;
    let dir_sects = (dir_entries + 3) / 4;
    let data_total = mini_sects + big_total + dir_sects;
    // The mini-FAT holds one u32 entry per 64-byte mini sector (not per
    // 512-byte sector), so size it from mini_buf.len()/MINI.
    let mini_sector_count = mini_buf.len() / MINI;
    let mini_fat_sects = if mini_sector_count > 0 {
        (mini_sector_count + 127) / 128
    } else {
        0
    };

    // --- FAT / DIFAT sector count fixpoint
    let mut fat_count = 1usize;
    let difat_count;
    loop {
        let d = if fat_count > 109 {
            (fat_count - 109 + 126) / 127
        } else {
            0
        };
        let total = data_total + fat_count + mini_fat_sects + d;
        let needed = (total + 127) / 128;
        if needed == fat_count {
            difat_count = d;
            break;
        }
        fat_count = needed;
    }
    let total_sects = data_total + fat_count + mini_fat_sects + difat_count;

    // --- sector layout
    // [0 .. fat_count)                FAT sectors
    // [fat_count .. +mini_fat_sects)  mini FAT sectors
    // [.. +difat_count)               DIFAT sectors
    // then mini stream sectors, big stream sectors, directory sectors
    let mini_base = fat_count + mini_fat_sects + difat_count;
    let mut next_id = mini_base + mini_sects;
    for (i, s) in streams.iter().enumerate() {
        if is_mini[i] || s.data.is_empty() {
            continue;
        }
        let n = sectors_for(s.data.len());
        start[i] = next_id as u32;
        next_id += n;
    }
    let dir_base = next_id;

    // --- FAT
    let mut fat = vec![FREE_SECT; total_sects];
    for p in 0..fat_count {
        fat[p] = FATSECT;
    }
    for p in 0..mini_fat_sects {
        let id = (fat_count + p) as u32;
        fat[id as usize] = if p + 1 < mini_fat_sects {
            id + 1
        } else {
            ENDOFCHAIN
        };
    }
    for p in 0..difat_count {
        let id = (fat_count + mini_fat_sects + p) as u32;
        fat[id as usize] = if p + 1 < difat_count {
            id + 1
        } else {
            ENDOFCHAIN
        };
    }
    if mini_sects > 0 {
        let base = mini_base as u32;
        for i in 0..mini_sects as u32 {
            fat[(base + i) as usize] = if i + 1 < mini_sects as u32 {
                base + i + 1
            } else {
                ENDOFCHAIN
            };
        }
    }
    for (i, s) in streams.iter().enumerate() {
        if is_mini[i] || s.data.is_empty() {
            continue;
        }
        let base = start[i];
        let n = sectors_for(s.data.len()) as u32;
        for k in 0..n {
            fat[(base + k) as usize] = if k + 1 < n {
                base + k + 1
            } else {
                ENDOFCHAIN
            };
        }
    }
    for k in 0..dir_sects {
        fat[dir_base + k] = if k + 1 < dir_sects {
            (dir_base + k + 1) as u32
        } else {
            ENDOFCHAIN
        };
    }

    // --- mini FAT: each mini stream gets its OWN independent chain.
    // (Previously this built one global chain 0->1->...->end, so every stream's
    // mini_chain ran past its own sectors into the next stream's — corrupt for
    // readers that don't truncate.)
    let mut mini_fat = vec![FREE_SECT; mini_fat_sects * 128];
    for (s0, n) in mini_range.iter().copied().flatten() {
        for k in 0..n {
            let idx = s0 + k;
            mini_fat[idx] = if k + 1 < n {
                (idx + 1) as u32
            } else {
                ENDOFCHAIN
            };
        }
    }

    let mut out: Vec<u8> = Vec::with_capacity(512 + total_sects * SECTOR);

    // --- header
    let mut header = [0u8; 512];
    header[0..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
    header[24..26].copy_from_slice(&0x003Eu16.to_le_bytes());
    header[26..28].copy_from_slice(&3u16.to_le_bytes());
    header[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes());
    header[30..32].copy_from_slice(&9u16.to_le_bytes());
    header[32..34].copy_from_slice(&6u16.to_le_bytes());
    header[44..48].copy_from_slice(&(fat_count as u32).to_le_bytes());
    header[48..52].copy_from_slice(&(dir_base as u32).to_le_bytes());
    header[56..60].copy_from_slice(&(MINI_CUTOFF as u32).to_le_bytes());
    header[60..64].copy_from_slice(
        &if mini_fat_sects > 0 {
            fat_count as u32
        } else {
            ENDOFCHAIN
        }
        .to_le_bytes(),
    );
    header[64..68].copy_from_slice(&(mini_fat_sects as u32).to_le_bytes());
    header[68..72].copy_from_slice(
        &if difat_count > 0 {
            (fat_count + mini_fat_sects) as u32
        } else {
            ENDOFCHAIN
        }
        .to_le_bytes(),
    );
    header[72..76].copy_from_slice(&(difat_count as u32).to_le_bytes());
    for i in 0..109usize {
        let v = if i < fat_count { i as u32 } else { FREE_SECT };
        header[76 + i * 4..76 + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&header);

    // --- FAT sectors
    for p in 0..fat_count {
        let mut buf = [0u8; SECTOR];
        for i in 0..128usize {
            let v = fat.get(p * 128 + i).copied().unwrap_or(FREE_SECT);
            buf[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&buf);
    }
    // --- mini FAT sectors
    for p in 0..mini_fat_sects {
        let mut buf = [0u8; SECTOR];
        for i in 0..128usize {
            let v = mini_fat.get(p * 128 + i).copied().unwrap_or(FREE_SECT);
            buf[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&buf);
    }
    // --- DIFAT sectors
    for d in 0..difat_count {
        let mut buf = [0u8; SECTOR];
        let id_start = 109 + d * 127;
        let id_end = (id_start + 127).min(fat_count);
        for i in 0..127usize {
            let v = if id_start + i < id_end {
                (id_start + i) as u32
            } else {
                FREE_SECT
            };
            buf[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        let next = if d + 1 < difat_count {
            (fat_count + mini_fat_sects + d + 1) as u32
        } else {
            ENDOFCHAIN
        };
        buf[127 * 4..128 * 4].copy_from_slice(&next.to_le_bytes());
        out.extend_from_slice(&buf);
    }
    // --- mini stream
    out.extend_from_slice(&mini_buf);
    // --- big streams
    for (i, s) in streams.iter().enumerate() {
        if is_mini[i] || s.data.is_empty() {
            continue;
        }
        let n = sectors_for(s.data.len());
        let mut buf = vec![0u8; n * SECTOR];
        buf[..s.data.len()].copy_from_slice(&s.data);
        out.extend_from_slice(&buf);
    }
    // --- directory
    // Build a VALID red-black sibling tree per MS-CFB. The old code linked the
    // streams into a right-only chain in insertion order and colored every node
    // 0 (red). That tree is not sorted, so ole32's BST name lookup walks left
    // for a smaller name and hits NOSTREAM — it never finds the .lnk streams
    // and the jump list shows up empty. Per spec we now: sort the streams by
    // the spec name comparison, build a balanced BST, and color every node
    // BLACK (0x01). "All black" is the spec's simplest valid coloring (it does
    // not require balance) and satisfies all three red-black rules.
    let mut dir = vec![0u8; dir_sects * SECTOR];
    let n_streams = streams.len();
    let mut order: Vec<usize> = (0..n_streams).collect();
    order.sort_by(|&a, &b| cfb_name_cmp(&streams[a].name, &streams[b].name));
    let mut left_of = vec![-1i32; n_streams];
    let mut right_of = vec![-1i32; n_streams];
    let tree_root =
        build_bst(&order, 0, n_streams as isize - 1, &mut left_of, &mut right_of);
    let root_child = tree_root.map(|x| x as i32 + 1).unwrap_or(-1);
    write_dir_entry(
        &mut dir,
        0,
        root_name,
        5,
        if mini_sects > 0 {
            mini_base as u32
        } else {
            ENDOFCHAIN
        },
        mini_data_len as u64,
        -1,
        -1,
        root_child,
        0, // root directory color is irrelevant per spec; Windows writes 0
    );
    for (i, s) in streams.iter().enumerate() {
        write_dir_entry(
            &mut dir,
            i + 1,
            &s.name,
            2,
            start[i],
            s.data.len() as u64,
            left_of[i],
            right_of[i],
            -1,
            1, // black
        );
    }
    out.extend_from_slice(&dir);

    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn write_dir_entry(
    buf: &mut [u8],
    idx: usize,
    name: &str,
    entry_type: u8,
    start: u32,
    size: u64,
    left: i32,
    right: i32,
    child: i32,
    color: u8,
) {
    let e = idx * 128;
    let mut nb = encode_utf16(name);
    nb.push(0);
    nb.push(0);
    nb.truncate(64);
    let name_len = nb.len();
    buf[e..e + name_len].copy_from_slice(&nb);
    buf[e + 64..e + 66].copy_from_slice(&(name_len as u16).to_le_bytes());
    buf[e + 66] = entry_type;
    buf[e + 67] = color; // MS-CFB Color Flag: 0x00 = red, 0x01 = black
    buf[e + 68..e + 72].copy_from_slice(&left.to_le_bytes());
    buf[e + 72..e + 76].copy_from_slice(&right.to_le_bytes());
    buf[e + 76..e + 80].copy_from_slice(&child.to_le_bytes());
    buf[e + 116..e + 120].copy_from_slice(&start.to_le_bytes());
    buf[e + 120..e + 128].copy_from_slice(&size.to_le_bytes());
}
#[cfg(test)]
mod tests {
    use super::*;
    /// Fill one 128-byte directory entry the way write_dir_entry does.
    fn dir_entry(buf: &mut [u8], idx: usize, name: &str, etype: u8, start: u32, size: u64) {
        let e = idx * 128;
        let mut nb = encode_utf16(name);
        nb.push(0);
        nb.push(0);
        nb.truncate(64);
        let name_len = nb.len();
        buf[e..e + name_len].copy_from_slice(&nb);
        buf[e + 64..e + 66].copy_from_slice(&(name_len as u16).to_le_bytes());
        buf[e + 66] = etype;
        buf[e + 67] = 1;
        buf[e + 68..e + 72].copy_from_slice(&(-1i32).to_le_bytes());
        buf[e + 72..e + 76].copy_from_slice(&(-1i32).to_le_bytes());
        buf[e + 76..e + 80].copy_from_slice(&(-1i32).to_le_bytes());
        buf[e + 116..e + 120].copy_from_slice(&start.to_le_bytes());
        buf[e + 120..e + 128].copy_from_slice(&size.to_le_bytes());
    }
    /// The shell sometimes rewrites a jump list file leaving its last sector
    /// short of a full sector. The reader must append those partial bytes
    /// instead of dropping them, or a stream whose chain ends in that sector
    /// comes back truncated and its DestList fails to parse. Hand-built
    /// image: header, FAT sector 0, directory sector 1, one big stream over
    /// sectors 2..=10 whose final sector holds 104 bytes.
    #[test]
    fn read_cfb_partial_last_sector() {
        const SECTOR: usize = 512;
        let data: Vec<u8> = (0..4200u32).map(|i| (i % 251) as u8).collect();
        let mut img = vec![0u8; 3 * SECTOR + data.len()];
        img[0..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        img[24..26].copy_from_slice(&0x003Eu16.to_le_bytes());
        img[26..28].copy_from_slice(&0x0003u16.to_le_bytes());
        img[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes());
        img[30..32].copy_from_slice(&9u16.to_le_bytes());
        img[32..34].copy_from_slice(&6u16.to_le_bytes());
        img[44..48].copy_from_slice(&1u32.to_le_bytes());
        img[48..52].copy_from_slice(&1u32.to_le_bytes());
        img[56..60].copy_from_slice(&4096u32.to_le_bytes());
        img[60..64].copy_from_slice(&0xFFFFFFFEu32.to_le_bytes());
        img[68..72].copy_from_slice(&0xFFFFFFFEu32.to_le_bytes());
        img[76..80].copy_from_slice(&0u32.to_le_bytes());
        let fat = &mut img[SECTOR..2 * SECTOR];
        for b in fat.chunks_mut(4) {
            b.copy_from_slice(&0xFFFFFFFFu32.to_le_bytes());
        }
        fat[0..4].copy_from_slice(&0xFFFFFFFDu32.to_le_bytes());
        fat[4..8].copy_from_slice(&0xFFFFFFFEu32.to_le_bytes());
        for sid in 2..=9u32 {
            let off = (sid as usize) * 4;
            let nxt = (sid + 1).to_le_bytes();
            fat[off..off + 4].copy_from_slice(&nxt);
        }
        fat[40..44].copy_from_slice(&0xFFFFFFFEu32.to_le_bytes());
        let dir = &mut img[2 * SECTOR..3 * SECTOR];
        dir_entry(dir, 0, "Root Entry", 5, 0xFFFFFFFE, 0);
        dir_entry(dir, 1, "Big", 2, 2, data.len() as u64);
        img[3 * SECTOR..].copy_from_slice(&data);
        let streams = read_cfb(&img).unwrap();
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].name, "Big");
        assert_eq!(streams[0].data, data);
    }
    /// write_cfb pads every sector, so cutting bytes off the end leaves the
    /// directory's last sector partial; the reader must still find every
    /// entry and return all streams intact.
    #[test]
    fn read_cfb_partial_directory_tail() {
        let big: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        let small: Vec<u8> = (0..900u32).map(|i| (i % 7) as u8).collect();
        let streams = vec![
            Stream { name: "1".to_string(), data: big.clone() },
            Stream { name: "2".to_string(), data: small.clone() },
        ];
        let mut bytes = write_cfb(&streams, "Root Entry").unwrap();
        assert_eq!(bytes.len() % 512, 0);
        bytes.truncate(bytes.len() - 64);
        let out = read_cfb(&bytes).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].name, "1");
        assert_eq!(out[0].data, big);
        assert_eq!(out[1].name, "2");
        assert_eq!(out[1].data, small);
    }
}
