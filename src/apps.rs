//! Machine scan for jump lists: identity hashing, AUMID enumeration,
//! file mapping and display names.
//!
//! The shell names every `.automaticDestinations-ms` file after a 64-bit CRC
//! of the app's identity string (uppercase UTF-16LE bytes, no NUL):
//! polynomial 0x92C64265D32139A4 processed LSB-first, initial value all-ones,
//! no final refinement or XOR. Identity strings are either a registered
//! AppUserModelID or, for Win32 apps without one, the known-folder form
//! `{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\` + the path relative to
//! C:\Windows\System32 (that GUID is the System32 known folder).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::ptr;

// ---------------------------------------------------------------- identity hash

/// CRC-64 of the identity string, exactly as the shell computes it for
/// `.automaticDestinations-ms` file names. Verified vectors:
///   MICROSOFT.WINDOWS.EXPLORER                 -> f01b4d95cf55d32a
///   {1AC14E77-...}\NOTEPAD.EXE                 -> 9b9cdc69c1c24e2b
pub fn crc64_hash(text: &str) -> u64 {
    const POLY: u64 = 0x92C6_4265_D321_39A4;
    let mut crc: u64 = u64::MAX;
    for unit in text.to_uppercase().encode_utf16() {
        for shift in [0u32, 8] {
            let byte = ((unit >> shift) & 0xFF) as u8;
            crc ^= byte as u64;
            for _ in 0..8 {
                let lsb = crc & 1;
                crc >>= 1;
                if lsb == 1 {
                    crc ^= POLY;
                }
            }
        }
    }
    crc
}

/// File name (hex, 16 digits, no leading-zero trimming) for an identity.
pub fn identity_to_file_name(identity: &str) -> String {
    format!("{:016x}", crc64_hash(identity))
}

/// Known-folder prefix the shell uses for Win32 apps without a registered
/// AUMID; the rest of the identity is the path relative to System32.
pub const WIN32_FALLBACK_PREFIX: &str = "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\";

// ---------------------------------------------------------------- registry

const KEY_READ: u32 = 0x20019;
const HKEY_CLASSES_ROOT: isize = 0x8000_0000;
const HKEY_CURRENT_USER: isize = 0x8000_0001;

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegOpenKeyExW(
        hkey: isize,
        sub_key: *const u16,
        options: u32,
        desired: u32,
        result: *mut isize,
    ) -> i32;
    fn RegCloseKey(hkey: isize) -> i32;
    fn RegEnumKeyExW(
        hkey: isize,
        index: u32,
        name: *mut u16,
        name_len: *mut u32,
        reserved: *mut u32,
        class: *mut u16,
        class_len: *mut u32,
        last_write: *mut i64,
    ) -> i32;
    fn RegEnumValueW(
        hkey: isize,
        index: u32,
        name: *mut u16,
        name_len: *mut u32,
        reserved: *mut u32,
        data_type: *mut u32,
        data: *mut u8,
        data_len: *mut u32,
    ) -> i32;
    fn RegQueryValueExW(
        hkey: isize,
        name: *const u16,
        reserved: *mut u32,
        data_type: *mut u32,
        data: *mut u8,
        data_len: *mut u32,
    ) -> i32;
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn reg_query_string(hroot: isize, subkey: Option<&str>, value: &str) -> Option<String> {
    unsafe {
        let mut h: isize = 0;
        let hr = match subkey {
            Some(sk) => {
                let w = to_wide(sk);
                RegOpenKeyExW(hroot, w.as_ptr(), 0, KEY_READ, &mut h)
            }
            None => RegOpenKeyExW(hroot, ptr::null(), 0, KEY_READ, &mut h),
        };
        if hr != 0 {
            return None;
        }
        let vw = to_wide(value);
        let mut dtype = 0u32;
        let mut size = 0u32;
        let hr =
            RegQueryValueExW(h, vw.as_ptr(), ptr::null_mut(), &mut dtype, ptr::null_mut(), &mut size);
        if hr != 0 || (dtype != 1 && dtype != 2) || size < 2 {
            RegCloseKey(h);
            return None;
        }
        let mut buf = vec![0u8; size as usize + 2];
        let hr = RegQueryValueExW(h, vw.as_ptr(), ptr::null_mut(), &mut dtype, buf.as_mut_ptr(), &mut size);
        RegCloseKey(h);
        if hr != 0 {
            return None;
        }
        let units: Vec<u16> = buf[..size as usize]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let s = String::from_utf16_lossy(&units);
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

/// Collect every AppUserModelID registered on this machine:
/// HKCR\<class>\Application\AppUserModelID, the value names under
/// HKCU\...\Search\JumplistData (which is where recent lists live), and the
/// subkey names under HKCR\AppUserModelId (shell components and store apps
/// register their identity there, sometimes with a DisplayName).
pub fn enumerate_aumids() -> Vec<String> {
    let mut set = std::collections::HashSet::new();
    unsafe {
        let mut h: isize = 0;
        if RegOpenKeyExW(HKEY_CLASSES_ROOT, ptr::null(), 0, KEY_READ, &mut h) == 0 {
            let mut i = 0u32;
            loop {
                let mut buf = [0u16; 260];
                let mut len = 259u32;
                if RegEnumKeyExW(
                    h,
                    i,
                    buf.as_mut_ptr(),
                    &mut len,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ) != 0
                {
                    break;
                }
                let sub = String::from_utf16_lossy(&buf[..len as usize]);
                let path = format!("{sub}\\Application");
                if let Some(aumid) = reg_query_string(h, Some(&path), "AppUserModelID") {
                    set.insert(aumid);
                }
                i += 1;
                if i > 200_000 {
                    break;
                }
            }
            RegCloseKey(h);
        }
        let mut h2: isize = 0;
        let sub = to_wide("Software\\Microsoft\\Windows\\CurrentVersion\\Search\\JumplistData");
        if RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_READ, &mut h2) == 0 {
            let mut i = 0u32;
            loop {
                let mut buf = [0u16; 260];
                let mut len = 259u32;
                let mut dtype = 0u32;
                let mut dlen = 0u32;
                if RegEnumValueW(
                    h2,
                    i,
                    buf.as_mut_ptr(),
                    &mut len,
                    ptr::null_mut(),
                    &mut dtype,
                    ptr::null_mut(),
                    &mut dlen,
                ) != 0
                {
                    break;
                }
                if len > 0 {
                    let name = String::from_utf16_lossy(&buf[..len as usize])
                        .trim_end_matches('\0')
                        .to_string();
                    if !name.is_empty() {
                        set.insert(name);
                    }
                }
                i += 1;
                if i > 200_000 {
                    break;
                }
            }
            RegCloseKey(h2);
        }
        // AUMID-keyed registrations: HKCR\AppUserModelId\<aumid> — the subkey
        // name is the identity itself.
        let mut h3: isize = 0;
        let sub3 = to_wide("AppUserModelId");
        if RegOpenKeyExW(HKEY_CLASSES_ROOT, sub3.as_ptr(), 0, KEY_READ, &mut h3) == 0 {
            let mut i = 0u32;
            loop {
                let mut buf = [0u16; 260];
                let mut len = 259u32;
                if RegEnumKeyExW(
                    h3,
                    i,
                    buf.as_mut_ptr(),
                    &mut len,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ) != 0
                {
                    break;
                }
                let name = String::from_utf16_lossy(&buf[..len as usize]);
                if !name.is_empty() {
                    set.insert(name);
                }
                i += 1;
                if i > 200_000 {
                    break;
                }
            }
            RegCloseKey(h3);
        }
    }
    let mut v: Vec<String> = set.into_iter().collect();
    v.sort();
    v
}

#[link(name = "shlwapi")]
unsafe extern "system" {
    fn SHLoadIndirectString(
        source: *const u16,
        out_buffer: *mut u16,
        out_buffer_chars: u32,
        reservation: *mut std::ffi::c_void,
    ) -> i32;
}

unsafe fn reg_value_raw(h: isize, value: Option<&str>) -> Option<String> {
    let vw;
    let name_ptr = match value {
        Some(v) => {
            vw = to_wide(v);
            vw.as_ptr()
        }
        None => ptr::null(),
    };
    let mut dtype = 0u32;
    let mut size = 0u32;
    if unsafe { RegQueryValueExW(h, name_ptr, ptr::null_mut(), &mut dtype, ptr::null_mut(), &mut size) } != 0
        || (dtype != 1 && dtype != 2)
        || size < 2
    {
        return None;
    }
    let mut buf = vec![0u8; size as usize + 2];
    if unsafe { RegQueryValueExW(h, name_ptr, ptr::null_mut(), &mut dtype, buf.as_mut_ptr(), &mut size) } != 0 {
        return None;
    }
    let units: Vec<u16> = buf[..size as usize]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(String::from_utf16_lossy(&units))
}

/// Localized display name of a CLSID (HKCR\\CLSID\\{guid}):
/// LocalizedString (typically an @dll,-resource indirect string resolved
/// via SHLoadIndirectString), falling back to the key default value.
pub fn clsid_display_name(guid: &str) -> Option<String> {
    unsafe {
        let path = to_wide(&format!("CLSID\\{{{guid}}}"));
        let mut h: isize = 0;
        if RegOpenKeyExW(HKEY_CLASSES_ROOT, path.as_ptr(), 0, KEY_READ, &mut h) != 0 {
            return None;
        }
        let localized = reg_value_raw(h, Some("LocalizedString"));
        let default_value = reg_value_raw(h, None);
        RegCloseKey(h);
        let raw = localized.or(default_value)?;
        if raw.starts_with('@') {
            let src = match raw.find('#') {
                Some(i) => &raw[..i],
                None => &raw,
            };
            let mut buf = [0u16; 1024];
            let sw = to_wide(src);
            if SHLoadIndirectString(sw.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, ptr::null_mut()) != 0 {
                return None;
            }
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16(&buf[..end]).ok()
        } else {
            Some(raw)
        }
    }
}
/// Friendly display name for an AUMID (HKCR\AppUserModelId\<aumid>\DisplayName),
/// falling back to the AUMID itself.
pub fn app_display_name(aumid: &str) -> String {
    unsafe {
        let path = format!("AppUserModelId\\{aumid}");
        if let Some(dn) = reg_query_string(HKEY_CLASSES_ROOT, Some(&path), "DisplayName") {
            return dn;
        }
    }
    // Path-like AUMIDs (an exe path the app registered for itself): show the
    // executable's file name instead of the whole path; the GUI's hover text
    // still carries the full identity.
    if aumid.contains(':') || aumid.starts_with('\\') {
        if let Some(n) = Path::new(aumid).file_name() {
            return n.to_string_lossy().to_string();
        }
    }
    aumid.to_string()
}

// ---------------------------------------------------------------- machine scan

/// One entry of the left panel: a program whose jump list file exists.
pub struct AppEntry {
    /// Identity string (registered AUMID, or `{1AC14E77-...}\...` form).
    /// Empty when the file could not be matched to a known identity.
    pub identity: String,
    pub display: String,
    pub path: PathBuf,
    /// DestList entry count; None when the file could not be parsed.
    pub count: Option<usize>,
    /// DestList version; None when the file could not be parsed.
    pub version: Option<u32>,
    pub identified: bool,
}

pub fn automatic_destinations_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default())
        .join("Microsoft")
        .join("Windows")
        .join("Recent")
        .join("AutomaticDestinations")
}

fn parse_doc(path: &Path) -> Option<(usize, u32)> {
    let data = std::fs::read(path).ok()?;
    let streams = crate::cfb::read_cfb(&data).ok()?;
    let idx = streams
        .iter()
        .position(|s| s.name.eq_ignore_ascii_case("DestList"))?;
    let dest = crate::destlist::DestList::parse(&streams[idx].data).ok()?;
    Some((dest.entries.len(), dest.version))
}

/// Collect candidate identities: every registered AUMID plus the exe/msc/cpl
/// names under System32 in the known-folder fallback form.
fn candidate_identities() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for id in enumerate_aumids() {
        out.push((id.clone(), app_display_name(&id)));
    }
    // System32-relative candidates, depth-limited, WinSxS skipped.
    fn walk(dir: &Path, rel: &str, depth: u32, out: &mut Vec<(String, String)>) {
        if depth > 2 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for ent in rd.flatten() {
            let Ok(ft) = ent.file_type() else { continue };
            let name = ent.file_name().to_string_lossy().to_string();
            let path = ent.path();
            if ft.is_dir() {
                if name.eq_ignore_ascii_case("WinSxS") {
                    continue;
                }
                let sub_rel = if rel.is_empty() {
                    name.clone()
                } else {
                    format!("{rel}\\{name}")
                };
                walk(&path, &sub_rel, depth + 1, out);
            } else {
                let lower = name.to_lowercase();
                if lower.ends_with(".exe") || lower.ends_with(".msc") || lower.ends_with(".cpl") {
                    // The prefix already ends with a separator, so only add one
                    // between the relative path and the file name; for files
                    // directly in System32 (rel == "") adding another would
                    // double the backslash and break the CRC match.
                    let identity = if rel.is_empty() {
                        format!("{WIN32_FALLBACK_PREFIX}{name}")
                    } else {
                        format!("{WIN32_FALLBACK_PREFIX}{rel}\\{name}")
                    };
                    out.push((identity, name.clone()));
                }
            }
        }
    }
    walk(Path::new(r"C:\Windows\System32"), "", 0, &mut out);
    out
}

/// Best-effort display name for an unmatched file: the first exe-like path
/// found in its DestList, else the parent of the first entry, else the
/// file's own name.
fn guess_display(path: &Path, t: &crate::i18n::Strings) -> String {
    if let Ok(data) = std::fs::read(path) {
        if let Ok(streams) = crate::cfb::read_cfb(&data) {
            if let Some(idx) = streams
                .iter()
                .position(|s| s.name.eq_ignore_ascii_case("DestList"))
            {
                if let Ok(dest) = crate::destlist::DestList::parse(&streams[idx].data) {
                    let exe = dest
                        .entries
                        .iter()
                        .find(|e| {
                            let l = e.path.to_lowercase();
                            l.ends_with(".exe") || l.ends_with(".msc") || l.ends_with(".lnk")
                        })
                        .or(dest.entries.first());
                    if let Some(e) = exe {
                        let p = Path::new(&e.path);
                        if let Some(stem) = p.file_stem() {
                            if e.path.to_lowercase().ends_with(".exe") {
                                return stem.to_string_lossy().to_string();
                            }
                        }
                        if let Some(parent) = p.parent() {
                            if let Some(n) = parent.file_name() {
                                return n.to_string_lossy().to_string();
                            }
                        }
                    }
                }
            }
        }
    }
    path.file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| t.display_unknown.to_string())
}

/// Scan this machine: map every `.automaticDestinations-ms` file to its
/// identity. Identified entries come first (sorted by display name), then
/// unmatched files (sorted the same way).
pub fn scan_machine(t: &crate::i18n::Strings) -> Vec<AppEntry> {
    let dir = automatic_destinations_dir();
    let mut by_file: HashMap<String, (String, String)> = HashMap::new();
    for (identity, display) in candidate_identities() {
        let fname = identity_to_file_name(&identity);
        by_file.entry(fname).or_insert((identity, display));
    }
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) => {
            eprintln!("无法读取目录 {}：{e}", dir.display());
            return Vec::new();
        }
    };
    let mut identified: Vec<AppEntry> = Vec::new();
    let mut unmatched: Vec<(PathBuf, String)> = Vec::new();
    let mut matched_files: HashSet<String> = HashSet::new();
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_lowercase();
        // File names end in "-ms" (hyphen), e.g. "….automaticDestinations-ms".
        if !name.ends_with("-ms") {
            continue;
        }
        // The map keys are the 16-hex-digit CRC prefix; strip the suffix.
        let stem = name
            .strip_suffix(".automaticdestinations-ms")
            .unwrap_or(name.as_str());
        let path = ent.path();
        if let Some((identity, display)) = by_file.get(stem) {
            let (count, version) = parse_doc(&path).unwrap_or((0, 0));
            identified.push(AppEntry {
                identity: identity.clone(),
                display: display.clone(),
                path: path.clone(),
                count: Some(count),
                version: Some(version),
                identified: true,
            });
            matched_files.insert(name);
        } else {
            let g = guess_display(&path, t);
            unmatched.push((path, g));
        }
    }
    identified.sort_by(|a, b| a.display.to_lowercase().cmp(&b.display.to_lowercase()));
    let mut out = identified;
    unmatched.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
    for (path, g) in unmatched {
        let (count, version) = parse_doc(&path).unwrap_or((0, 0));
        out.push(AppEntry {
            identity: String::new(),
            display: g,
            path,
            count: Some(count),
            version: Some(version),
            identified: false,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_vectors() {
        assert_eq!(
            crc64_hash("Microsoft.Windows.Explorer"),
            0xF01B4D95CF55D32A
        );
        assert_eq!(
            crc64_hash("{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\notepad.exe"),
            0x9B9CDC69C1C24E2B
        );
        assert_eq!(
            identity_to_file_name("Microsoft.Windows.Explorer"),
            "f01b4d95cf55d32a"
        );
    }

}
